mod rate;

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::json;

use super::locate::functions_referencing;
use super::media_playback_speed::SPEEDS;
use crate::components::gpui::{self, Gpui};
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Operand, Reg, Target};

const EVENT: &str = "equicord:voice-playback";
const TRANSCRIBE: &str = "equicord:transcribe-voice";

struct Layout {
    site: usize,
    render: usize,
    message: usize,
    playing: usize,
    position: usize,
    rate: Option<(usize, usize)>,
    controls: Option<(usize, usize)>,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();
static LAST: Mutex<Option<(u64, f64)>> = Mutex::new(None);
static RESTORE: Mutex<Option<Restore>> = Mutex::new(None);

struct Restore {
    channel: u64,
    message: u64,
    position: f64,
    rate: Option<f32>,
    playing: bool,
    requested: Instant,
}

impl Restore {
    fn parse(request: &serde_json::Value) -> Option<Self> {
        let id = |key: &str| {
            request[key]
                .as_str()?
                .parse()
                .ok()
                .filter(|&n| crate::plugin_api::extensions::is_snowflake(n))
        };
        let position = request["position"].as_f64()?;
        if !position.is_finite() || position < 0.0 {
            return None;
        }
        Some(Self {
            channel: id("channelId")?,
            message: id("messageId")?,
            position,
            rate: request["rate"]
                .as_f64()
                .and_then(|rate| SPEEDS.iter().copied().find(|&speed| f64::from(speed) == rate)),
            playing: request["playing"].as_bool()?,
            requested: Instant::now(),
        })
    }

    unsafe fn apply(self, player: *mut u8, cx: usize, playing: bool, (toggle, seek): (usize, usize)) {
        if playing {
            return;
        }
        // SAFETY: the player's event handler passes this same view and context to seek and toggle.
        unsafe {
            let seek: extern "C-unwind" fn(*mut u8, f64, usize) = std::mem::transmute(seek);
            let toggle: extern "C-unwind" fn(*mut u8, usize) = std::mem::transmute(toggle);
            if let (Some(rate), Some(button)) = (self.rate, rate::RATE.get()) {
                button.apply(player, cx, rate);
            }
            seek(player, self.position, cx);
            if self.playing {
                toggle(player, cx);
            }
        }
    }

    fn take(pending: &mut Option<Self>, channel: u64, message: u64) -> Option<Self> {
        let request = pending.as_ref()?;
        if request.requested.elapsed() >= Duration::from_secs(2) {
            *pending = None;
            return None;
        }
        if request.channel != channel || request.message != message {
            return None;
        }
        pending.take()
    }
}

fn callee(image: &Image, op: Op) -> Option<usize> {
    match op {
        Op::Call(Target::Direct(target)) => Some(target),
        Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
        _ => None,
    }
}

fn is_seek(image: &Image, seek: usize, playing: i64, position: i64, context: usize) -> bool {
    let Some((_, end)) = image.function_bounds(seek) else {
        return false;
    };
    let mut writes_position = false;
    let mut marks_seek = false;
    let notifies = flow::walk(image, seek, end, |ins, state| {
        if let Op::Store { mem, src, size, .. } = ins.op
            && let Value::Offset {
                from: Holder::Argument(0),
                offset,
            } = state.address(mem, 0)
        {
            writes_position |= offset == position && size == 8 && src == Operand::Reg(Reg(32));
            marks_seek |= offset == playing + 1 && size == 1 && state.operand(src) == Value::Constant(1);
        }
        if let Op::Jump(_) = ins.op
            && state.argument(0)
                == (Value::Loaded {
                    from: Holder::Argument(context as u8),
                    offset: 0,
                    size: 8,
                })
        {
            return ControlFlow::Break(writes_position && marks_seek);
        }
        ControlFlow::Continue(())
    });
    notifies == Some(true) && arguments::forwards(image, seek, 3).is_ok()
}

fn controls(image: &Image, pause: usize, playing: i64, position: i64) -> Option<(usize, usize)> {
    let context = if arguments::abi(image).ok()? == Abi::Win64 {
        2
    } else {
        1
    };
    let mut found = BTreeSet::new();
    for site in image.callers(pause) {
        let Some((toggle, end)) = image.function_bounds(site) else {
            continue;
        };
        let mut tests_playing = false;
        let pauses = flow::walk(image, toggle, end, |ins, state| {
            if let Some(test) = state.test(ins)
                && test.lhs
                    == (Value::Loaded {
                        from: Holder::Argument(0),
                        offset: playing,
                        size: 1,
                    })
            {
                tests_playing = true;
            }
            if ins.at == site {
                return ControlFlow::Break(
                    tests_playing
                        && matches!(ins.op, Op::Jump(_))
                        && state.argument(0) == Value::Argument(0)
                        && state.argument(1) == Value::Argument(1),
                );
            }
            ControlFlow::Continue(())
        });
        if pauses != Some(true) || arguments::forwards(image, toggle, 2).is_err() {
            continue;
        }
        for caller in image.callers(toggle) {
            let Some((start, stop)) = image.function_bounds(caller) else {
                continue;
            };
            let mut calls = Vec::new();
            let mut cx = None;
            flow::walk::<()>(image, start, stop, |ins, state| {
                if state.argument(0) != Value::Argument(1) {
                    return ControlFlow::Continue(());
                }
                if ins.at == caller && matches!(state.argument(1), Value::Stack(_)) {
                    cx = Some(state.argument(1));
                } else if let Some(target) = callee(image, ins.op) {
                    calls.push((target, state.argument(context)));
                }
                ControlFlow::Continue(())
            });
            for (target, slot) in calls {
                if cx != Some(slot) {
                    continue;
                }
                if is_seek(image, target, playing, position, context) {
                    found.insert((toggle, target));
                }
            }
        }
    }
    let only = found.pop_first()?;
    found.is_empty().then_some(only)
}

fn locate(image: &Image) -> Option<Layout> {
    let abi = arguments::abi(image).ok()?;
    let first = usize::from(abi != Abi::Arm64);
    let output = flow::output_register(abi);
    let players = image.functions_in_file(b"discord-desktop-chat/src/voice_messages/player.rs");
    let mut matches = Vec::new();
    for view in functions_referencing(image, b"voice-message-rate") {
        for call in image.callers(view) {
            let Some((render, end)) = image.function_bounds(call) else {
                continue;
            };
            if !players.contains(&(render, end)) {
                continue;
            }
            let mut pauses = BTreeSet::new();
            let mut fields = BTreeSet::new();
            flow::walk_with_output::<()>(image, render, end, |ins, state| {
                if let Some(target) = callee(image, ins.op)
                    && state.argument(0) == Value::Argument(0)
                    && state.argument(1) == Value::Argument(2)
                {
                    pauses.insert(target);
                }
                if let Op::Load { mem, size, pair, .. } = ins.op
                    && let Value::Offset {
                        from: Holder::Argument(0),
                        offset,
                    } = state.address(mem, 0)
                {
                    fields.insert((offset, size));
                    if pair.is_some() {
                        fields.insert((offset + i64::from(size), size));
                    }
                }
                ControlFlow::Continue(())
            });
            for pause in pauses {
                let Some((_, limit)) = image.function_bounds(pause) else {
                    continue;
                };
                let mut playing = None;
                flow::walk::<()>(image, pause, limit, |ins, state| {
                    if let Op::Store { src, mem, size: 1, .. } = ins.op
                        && state.operand(src) == Value::Constant(0)
                        && let Value::Offset {
                            from: Holder::Argument(0),
                            offset,
                        } = state.address(mem, 0)
                        && fields.contains(&(offset, 1))
                    {
                        playing = Some(offset);
                    }
                    if let Some(report) = callee(image, ins.op)
                        && let Some(playing) = playing
                        && let Value::Loaded {
                            from: Holder::Argument(0),
                            offset: message,
                            size: 8,
                        } = state.argument(1)
                        && let Value::Loaded {
                            from: Holder::Argument(0),
                            offset: position,
                            size: 8,
                        } = (if abi == Abi::Win64 {
                            state.argument(5)
                        } else {
                            state.value(Reg(33))
                        })
                        && [playing, message, position].into_iter().all(|n| n >= 0)
                        && fields.contains(&(position, 8))
                        && let Some((_, stop)) = image.function_bounds(report)
                    {
                        let found = flow::addresses(image, report, stop).into_iter().any(|(_, target)| {
                            let Some(serialize) = image.slot(target + 24, Slots::InImage) else {
                                return false;
                            };
                            let Some((start, finish)) =
                                image.function_bounds(serialize).filter(|&(s, _)| s == serialize)
                            else {
                                return false;
                            };
                            let names = flow::addresses(image, start, finish);
                            let [(_, message), (_, total), (_, end), ..] = names[..] else {
                                return false;
                            };
                            image.read(message, 10) == Some(b"message_id")
                                && image.read(total, 19) == Some(b"total_duration_secs")
                                && image.read(end, 17) == Some(b"end_duration_secs")
                        });
                        if found {
                            matches.push((render, message, playing, position, pause));
                        }
                    }
                    ControlFlow::Continue(())
                });
            }
        }
    }
    let [(render, message, playing, position, pause)] = <[_; 1]>::try_from(matches).ok()?;
    let [site] = <[_; 1]>::try_from(image.callers(render)).ok()?;
    arguments::forwards(image, render, first + 3).ok()?;
    let (_, end) = image.function_bounds(render)?;
    let key = b"libdiscord.voice_message_playback_rate";
    let mut readers = functions_referencing(image, key);
    readers.extend(
        image
            .literal_slice_refs(key)
            .into_iter()
            .flat_map(|slot| image.lea_refs(slot))
            .filter_map(|site| image.function_start(site)),
    );
    let mut rates = Vec::new();
    let mut accessor = None;
    let copy = flow::walk_with_output(image, render, end, |ins, state| {
        let Some(target) = callee(image, ins.op) else {
            return ControlFlow::Continue(());
        };
        let arg = state.argument(0);
        if readers.contains(&target) {
            let source = match arg {
                Value::Returned(Some(field)) if accessor == Some(field) => {
                    flow::walk(image, field, field + 16, |ins, state| match ins.op {
                        Op::Add { .. } => ControlFlow::Continue(()),
                        Op::Return => ControlFlow::Break(state.value(Reg(0))),
                        _ => ControlFlow::Break(Value::Unknown),
                    })
                    .unwrap_or(Value::Unknown)
                }
                value => value,
            };
            if let Value::Offset {
                from: Holder::Argument(0),
                offset,
            } = source
                && let Ok(offset) = usize::try_from(offset)
            {
                rates.push((target, offset));
            }
        }
        accessor = (arg == Value::Argument(0)).then_some(target);
        if state.value(output) == Value::Output && matches!(state.argument(first), Value::Stack(_)) {
            return ControlFlow::Break(target);
        }
        ControlFlow::Continue(())
    });
    let copy = copy?;
    let mut stored = [false; 2];
    let copied = flow::walk_with_output(image, copy, copy + 64, |ins, state| {
        match ins.op {
            Op::Store {
                src: Operand::Reg(reg),
                pair,
                mem,
                size: 16,
            } => {
                for (index, reg) in [Some(reg), pair].into_iter().flatten().enumerate() {
                    let offset = match state.address(mem, index as i64 * 16) {
                        Value::Output => 0,
                        Value::Offset {
                            from: Holder::Output,
                            offset: 16,
                        } => 16,
                        _ => return ControlFlow::Break(false),
                    };
                    stored[offset as usize / 16] = state.value(reg)
                        == Value::Loaded {
                            from: Holder::Argument(0),
                            offset,
                            size: 16,
                        };
                }
            }
            Op::Load { size: 16, .. } | Op::Move { .. } => {}
            Op::Return => return ControlFlow::Break(stored == [true, true]),
            _ => return ControlFlow::Break(false),
        }
        ControlFlow::Continue(())
    });
    if !copied? {
        return None;
    }
    let (start, end) = image.function_bounds(site)?;
    let mut slot = None;
    let consumes_copy = flow::walk(image, start, end, |ins, state| {
        if ins.at == site && matches!(state.value(output), Value::Stack(_)) {
            slot = Some(state.value(output));
        } else if let Some(slot) = slot
            && matches!(ins.op, Op::Call(_))
        {
            return ControlFlow::Break(callee(image, ins.op) == Some(copy) && state.argument(first) == slot);
        }
        ControlFlow::Continue(())
    })?;
    consumes_copy.then_some(Layout {
        site,
        render,
        message: message as usize,
        playing: playing as usize,
        position: position as usize,
        controls: controls(image, pause, playing, position),
        rate: match rates[..] {
            [a, b] if a == b && arguments::forwards(image, a.0, 1).is_ok() => Some(a),
            _ => None,
        },
    })
}

#[repr(C)]
struct Element([u64; 4]);

extern "C-unwind" fn render(player: *mut u8, window: usize, cx: usize) -> Element {
    let layout = LAYOUT.get().unwrap();
    type Render = extern "C-unwind" fn(*const u8, usize, usize) -> Element;
    // SAFETY: the renderer and caller both move a four-word AnyElement through the hidden output pointer.
    let original: Render = unsafe { std::mem::transmute(layout.render) };
    let mut result = original(player, window, cx);
    let track = crate::api::gateway::has_after(EVENT);
    let button = crate::api::gateway::has_after(TRANSCRIBE) && gpui::is_ready();
    if !track && !button {
        return result;
    }
    // SAFETY: the view and its pause handler read these fields on the same borrowed player.
    let (id, mut playing, mut position) = unsafe {
        (
            player.add(layout.message).cast::<u64>().read_unaligned(),
            player.add(layout.playing).read() == 1,
            player.add(layout.position).cast::<f64>().read_unaligned(),
        )
    };
    if id == 0 {
        return result;
    }
    let channel = crate::plugin_api::extensions::live_context().channel_id;
    if button && channel != 0 {
        let g = Gpui;
        let (color, hover, _) = Gpui::slot_icon_colors(&serde_json::Value::Null);
        let glyph = g.hover_icon("icons/ChannelList.svg", 16.0, color, hover);
        let action = g.slot_glyph_button_owned(
            "voice-transcribe",
            &format!("{channel}:{id}"),
            "Transcribe Voice Message",
            glyph,
            24.0,
            6.0,
            None,
            |key| {
                if let Some((channel, message)) = key.split_once(':') {
                    crate::bridge::dispatch_event(TRANSCRIBE, json!({"channelId":channel,"messageId":message}));
                }
            },
        );
        let row = g.style(g.flex(g.div()), |style| {
            style.put(style.layout.align_items, 4u8);
            style.px::<2>(style.layout.gap, 4.0);
        });
        let row = g.push_any(row, result.0);
        g.into_any(g.child(row, action), result.0.as_mut_ptr().cast());
    }
    if !track || !position.is_finite() || position < 0.0 {
        return result;
    }
    let request = Restore::take(&mut RESTORE.lock().unwrap_or_else(|e| e.into_inner()), channel, id);
    let restored = request.is_some();
    if let (Some(request), Some(controls)) = (request, layout.controls) {
        // SAFETY: the render borrow still owns this player and its context across both calls.
        unsafe {
            request.apply(player, cx, playing, controls);
            playing = player.add(layout.playing).read() == 1;
            position = player.add(layout.position).cast::<f64>().read_unaligned();
        }
    }
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if playing {
        if !restored && last.is_some_and(|(message, time)| message == id && (time - position).abs() < 0.1) {
            return result;
        }
        *last = Some((id, position));
    } else if restored || last.is_some_and(|(message, _)| message == id) {
        *last = None;
    } else {
        return result;
    }
    drop(last);
    let rate = layout.rate.map(|(read, offset)| {
        // SAFETY: both rate reads borrow the same settings handle from the player and return an f32.
        unsafe {
            let read: extern "C-unwind" fn(*const u8) -> f32 = std::mem::transmute(read);
            read(player.add(offset))
        }
    });
    crate::bridge::dispatch_event(
        EVENT,
        json!({"messageId":id.to_string(),"channelId":channel.to_string(),"playing":playing,"position":position,"rate":rate,"restored":restored}),
    );
    result
}

pub fn install(image: &Image) -> String {
    let Some(layout) = locate(image) else {
        return "voice playback: player not found".into();
    };
    let site = layout.site;
    let speed = layout
        .rate
        .zip(layout.controls)
        .and_then(|((read, _), (toggle, _))| rate::Rate::locate(image, read, toggle));
    match crate::utils::hook::replace_direct_call(image, site, layout.render, render as *const () as usize, || {
        LAYOUT.set(layout).map_err(|_| "voice player already installed")
    }) {
        Ok(()) => {
            crate::plugins::natives::register("hasVoicePlayerButton", |_| {
                Ok(serde_json::Value::Bool(gpui::is_ready()))
            });
            if LAYOUT.get().is_some_and(|layout| layout.controls.is_some()) {
                crate::plugins::natives::register("restoreVoicePlayback", |args| {
                    let request = Restore::parse(&args[0]);
                    let queued = request.is_some();
                    *RESTORE.lock().unwrap_or_else(|e| e.into_inner()) = request;
                    if queued {
                        let _ = crate::plugin_api::notifications::on_app(Gpui::notify_current_view);
                    }
                    Ok(json!(queued))
                });
            }
            if let Some(speed) = speed
                && let Err(e) = crate::utils::hook::replace_direct_call(
                    image,
                    speed.site,
                    speed.next,
                    rate::next as *const () as usize,
                    || rate::RATE.set(speed).map_err(|_| "voice speed already installed"),
                )
            {
                return format!("voice playback at {site:#x}, speed unavailable: {e}");
            }
            format!("voice playback at {site:#x}")
        }
        Err(e) => format!("voice playback: {e}"),
    }
}

#[test]
fn voice_restore_seeks_before_starting_a_paused_player() {
    static CALLS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    extern "C-unwind" fn seek(player: *mut u8, position: f64, cx: usize) {
        assert_eq!((player.addr(), position, cx), (19, 5.5, 73));
        CALLS.lock().unwrap().push("seek");
    }
    extern "C-unwind" fn toggle(player: *mut u8, cx: usize) {
        assert_eq!((player.addr(), cx), (19, 73));
        CALLS.lock().unwrap().push("play");
    }
    let controls = (toggle as *const () as usize, seek as *const () as usize);
    for (playing, resume, calls) in [
        (false, true, &["seek", "play"][..]),
        (false, false, &["seek"][..]),
        (true, true, &[][..]),
        (true, false, &[][..]),
    ] {
        let request = Restore {
            channel: 1,
            message: 2,
            position: 5.5,
            playing: resume,
            rate: None,
            requested: Instant::now(),
        };
        // SAFETY: these test controls check the opaque player address without dereferencing it.
        unsafe { request.apply(std::ptr::without_provenance_mut(19), 73, playing, controls) };
        assert_eq!(std::mem::take(&mut *CALLS.lock().unwrap()), calls);
    }
}

#[test]
fn voice_restore_only_reaches_the_requested_row_once() {
    let channel = 234567890123456789;
    let message = 123456789012345678;
    let mut data =
        json!({"channelId":"234567890123456789", "messageId":"123456789012345678", "position":5.5,"playing":true});
    let mut pending = Restore::parse(&data);
    assert!(Restore::take(&mut pending, channel + 1, message).is_none());
    assert!(Restore::take(&mut pending, channel, message + 1).is_none());
    let request = Restore::take(&mut pending, channel, message).unwrap();
    assert_eq!(request.position, 5.5);
    assert!(request.playing);
    assert_eq!(request.rate, None);
    for (rate, expected) in [
        (0.25, Some(0.25)),
        (0.5, Some(0.5)),
        (3.5, Some(3.5)),
        (1.25, Some(1.25)),
        (1.33, None),
        (0., None),
        (30., None),
    ] {
        data["rate"] = json!(rate);
        assert_eq!(Restore::parse(&data).unwrap().rate, expected);
    }
    assert!(Restore::take(&mut pending, channel, message).is_none());
    pending = Restore::parse(&data);
    pending.as_mut().unwrap().requested -= Duration::from_secs(3);
    assert!(Restore::take(&mut pending, channel, message).is_none());
    assert!(pending.is_none());
    for (field, value) in [
        ("position", json!(-1)),
        ("playing", json!(1)),
        ("messageId", json!("0")),
        ("channelId", json!("")),
    ] {
        let saved = data[field].take();
        data[field] = value;
        assert!(Restore::parse(&data).is_none());
        data[field] = saved;
    }
}

#[test]
fn locates_background_voice_player() {
    use crate::utils::pins::{Offset, Pins};
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let layout = locate(&image).unwrap_or_else(|| panic!("{variable}: missing voice player"));
        let mut pins = Pins::open(&image, "voice_playback");
        pins.address("site", layout.site);
        pins.address("render", layout.render);
        pins.pin("message_offset", Some(Offset(layout.message)));
        pins.pin("playing_offset", Some(Offset(layout.playing)));
        pins.pin("position_offset", Some(Offset(layout.position)));
        let (rate, settings) = layout.rate.unwrap_or_else(|| panic!("{variable}: missing voice rate"));
        pins.address("rate", rate);
        pins.pin("settings_offset", Some(Offset(settings)));
        let (toggle, seek) = layout
            .controls
            .unwrap_or_else(|| panic!("{variable}: missing voice controls"));
        pins.address("toggle", toggle);
        pins.address("seek", seek);
        let speed =
            rate::Rate::locate(&image, rate, toggle).unwrap_or_else(|| panic!("{variable}: missing rate button"));
        pins.address("change_rate", speed.change);
        pins.address("next_site", speed.site);
        pins.address("next", speed.next);
        assert!(rate::Rate::locate(&image, seek, toggle).is_none());
        let playing = layout.playing as i64;
        let position = layout.position as i64;
        let context = if arguments::abi(&image).unwrap() == Abi::Win64 {
            2
        } else {
            1
        };
        assert!(!is_seek(&image, seek, playing + 1, position, context));
        assert!(!is_seek(&image, seek, playing, position + 8, context));
        assert!(!is_seek(&image, toggle, playing, position, context));
        assert!(controls(&image, toggle, playing, position).is_none());
    }
}
