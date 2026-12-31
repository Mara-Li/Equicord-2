use std::ffi::c_void;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::locate::{caller_functions, functions_referencing};
use crate::api::{settings_model, state};
use crate::components::gpui::{Div, Gpui};
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Target};

fn locate(image: &Image) -> Result<usize, String> {
    let output = functions_referencing(image, b"output volume");
    let sliders = functions_referencing(image, b"voice_output_volume_setting");
    let mut targets = Vec::new();
    for target in functions_referencing(image, b"voice_input_volume_setting")
        .intersection(&functions_referencing(image, b"microphone setting"))
        .copied()
    {
        let Some((_, end)) = image.function_bounds(target) else {
            continue;
        };
        let mut loads = [false; 2];
        let mut tables = Vec::new();
        let mut microphone = None;
        let mut speakers = None;
        flow::walk::<()>(image, target, end, |ins, state| {
            match ins.op {
                Op::Load { mem, size, .. } => {
                    let address = state.address(mem, 0);
                    loads[0] |= size == 4
                        && matches!(
                            address,
                            Value::Argument(1)
                                | Value::Offset {
                                    from: Holder::Argument(1),
                                    offset: 0
                                }
                        );
                    loads[1] |= size == 1
                        && matches!(
                            address,
                            Value::Offset {
                                from: Holder::Argument(1),
                                offset: 8
                            }
                        );
                }
                Op::Address { target: table, .. } => {
                    let branch = |offset| {
                        let delta = image.read_uint(table + offset, 4)? as i32;
                        table
                            .checked_add_signed(delta as isize)
                            .filter(|at| (ins.at..end).contains(at))
                    };
                    if let (Some(input), Some(output)) = (branch(0), branch(4))
                        && branch(8) == Some(input)
                        && branch(16) == Some(input)
                    {
                        tables.push((input, output));
                    }
                }
                Op::Call(_) => {
                    if state.argument(0) == Value::Argument(2)
                        && let Value::Address(label) = state.argument(1)
                        && image.read(label, 18) == Some(b"microphone setting")
                    {
                        microphone = Some(ins.at);
                    }
                    if state.argument(5) == Value::Argument(2)
                        && image
                            .branches(ins.at, ins.next(), Callees::CALLS)
                            .iter()
                            .any(|(_, callee)| {
                                output.contains(callee) && !caller_functions(image, *callee).is_disjoint(&sliders)
                            })
                    {
                        speakers = Some(ins.at);
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        if loads == [true, true]
            && let [(input, output)] = tables[..]
            && let (Some(mic), Some(out)) = (microphone, speakers)
            && input < mic
            && mic < output
            && output < out
        {
            targets.push(target);
        }
    }
    let [target] = targets[..] else {
        return Err("voice slider dispatch not unique".into());
    };
    arguments::forwards(image, target, 3).map_err(|e| e.describe("voice sliders"))?;
    Ok(target)
}

struct Levels {
    input: usize,
    output: usize,
    input_percent: usize,
    output_percent: usize,
}

fn locate_levels(image: &Image) -> Option<Levels> {
    let getter = |key: &[u8]| {
        let mut found = Vec::new();
        for descriptor in image.find(key).into_iter().flat_map(|at| image.pointer_refs(at)) {
            for site in image.lea_refs(descriptor) {
                let Some((start, end)) = image.function_bounds(site) else {
                    continue;
                };
                let read = flow::walk(image, start, end, |ins, state| {
                    if let Op::Call(Target::Direct(read)) = ins.op
                        && matches!(state.argument(0), Value::Stack(_))
                        && state.argument(1) == Value::Address(descriptor)
                        && state.argument(2) == Value::Argument(0)
                    {
                        return ControlFlow::Break(read);
                    }
                    ControlFlow::Continue(())
                });
                if let Some(read) = read {
                    found.push((start, read));
                }
            }
        }
        let [pair] = found[..] else { return None };
        Some(pair)
    };
    let (input, read) = getter(b"libdiscord.voice.input_volume")?;
    let (output, other) = getter(b"libdiscord.voice.output_volume")?;
    if read != other || input == output {
        return None;
    }
    let mut pairs = Vec::new();
    for &render in functions_referencing(image, b"voice_input_volume_setting")
        .intersection(&functions_referencing(image, b"voice_output_volume_setting"))
    {
        for calls in image.branches_of(render, Callees::CALLS).windows(3) {
            if calls[0].1 != input {
                continue;
            }
            let (_, first) = calls[1];
            let (_, second) = calls[2];
            let math = image.branches_of(first, Callees::CALLS);
            let other = image.branches_of(second, Callees::CALLS);
            if first != second
                && math.len() == 2
                && math.iter().map(|c| c.1).eq(other.iter().map(|c| c.1))
                && super::locate::x86_code(image, calls[1].0, calls[2].0)
                    .iter()
                    .any(|ins| {
                        ins.is_ip_rel_memory_operand()
                            && ins.op0_register() == iced_x86::Register::XMM1
                            && image.read_uint(ins.ip_rel_memory_address() as usize, 4)
                                == Some(200.0f32.to_bits() as usize)
                    })
            {
                pairs.push((first, second));
            }
        }
    }
    let [(input_percent, output_percent)] = pairs[..] else {
        return None;
    };
    Some(Levels {
        input,
        output,
        input_percent,
        output_percent,
    })
}

static LEVELS: OnceLock<Levels> = OnceLock::new();
static TARGET: AtomicUsize = AtomicUsize::new(0);
static PANEL: Mutex<Panel> = Mutex::new(Panel {
    expanded: None,
    levels: [None; 2],
    drag: None,
    sampled: None,
});

#[derive(Default)]
struct Panel {
    expanded: Option<bool>,
    levels: [Option<f32>; 2],
    drag: Option<(usize, f32)>,
    sampled: Option<Instant>,
}

#[repr(C)]
struct Change {
    value: f32,
    previous: f32,
    committed: u8,
    padding: [u8; 3],
}

const INPUT: &str = "vc-panel-input";
const OUTPUT: &str = "vc-panel-output";

impl Panel {
    fn sync(&mut self, [input, output]: [f32; 2]) -> bool {
        if self.expanded != Some(true) || self.drag.is_some() || !input.is_finite() || !output.is_finite() {
            return false;
        }
        let next = [Some(input.clamp(0.0, 100.0)), Some(output.clamp(0.0, 200.0))];
        if self.levels == next {
            return false;
        }
        self.levels = next;
        true
    }

    fn slide(&mut self, arg: &str, fraction: f32) -> Option<(u8, Change)> {
        let (index, max) = match arg {
            INPUT => (0, 100.0),
            OUTPUT => (1, 200.0),
            _ => return None,
        };
        let value = fraction.clamp(0.0, 1.0) * max;
        if !fraction.is_finite() || self.drag == Some((index, value)) {
            return None;
        }
        self.drag = Some((index, value));
        let previous = *self.levels[index].get_or_insert(value);
        Some((
            index as u8,
            Change {
                value,
                previous,
                committed: 0,
                padding: [0; 3],
            },
        ))
    }

    fn release(&mut self) -> Option<(u8, Change)> {
        let (index, value) = self.drag.take()?;
        let previous = self.levels[index].replace(value).unwrap_or(value);
        self.sampled = Some(Instant::now());
        Some((
            index as u8,
            Change {
                value,
                previous,
                committed: 1,
                padding: [0; 3],
            },
        ))
    }
}

pub fn install(image: &Image) -> String {
    match locate(image) {
        Ok(target) => {
            TARGET.store(target, Ordering::Release);
            let Some(levels) = locate_levels(image) else {
                return "VCPanelSettings: volume controls ready without level sync".into();
            };
            let _ = LEVELS.set(levels);
            "VCPanelSettings: volume controls ready".into()
        }
        Err(error) => format!("VCPanelSettings: {error}"),
    }
}

pub fn visible() -> bool {
    if TARGET.load(Ordering::Acquire) == 0
        || !settings_model::get_or("plugins.VCPanelSettings.enabled", false)
        || !state::in_voice()
    {
        if let Ok(mut panel) = PANEL.lock() {
            *panel = Panel::default();
        }
        return false;
    }
    settings_model::get_or("plugins.VCPanelSettings.inputVolume", true)
        || settings_model::get_or("plugins.VCPanelSettings.outputVolume", true)
}

pub(crate) fn sync_levels(client: *const c_void, app: *mut c_void) {
    let Some(levels) = LEVELS.get() else { return };
    {
        let Ok(mut panel) = PANEL.try_lock() else { return };
        if panel.expanded != Some(true)
            || panel.drag.is_some()
            || panel
                .sampled
                .is_some_and(|time| time.elapsed() < Duration::from_millis(250))
        {
            return;
        }
        panel.sampled = Some(Instant::now());
    }
    // SAFETY: the voice watcher borrows the client slot used by both settings getters for this tick.
    let values = unsafe {
        let input: extern "C-unwind" fn(*const c_void) -> f32 = std::mem::transmute(levels.input);
        let output: extern "C-unwind" fn(*const c_void) -> f32 = std::mem::transmute(levels.output);
        let input_percent: extern "C-unwind" fn(f32) -> f32 = std::mem::transmute(levels.input_percent);
        let output_percent: extern "C-unwind" fn(f32, f32) -> f32 = std::mem::transmute(levels.output_percent);
        [input_percent(input(client)), output_percent(output(client), 200.0)]
    };
    if PANEL.try_lock().is_ok_and(|mut panel| panel.sync(values)) {
        Gpui::notify_current_view(app);
    }
}

fn slide(arg: &str, fraction: f32, app: *mut c_void) {
    update(app, |panel| panel.slide(arg, fraction));
}

pub fn finish(handler: usize, app: *mut c_void) {
    if handler == slide as *const () as usize {
        update(app, Panel::release);
    }
}

fn update(app: *mut c_void, change: impl FnOnce(&mut Panel) -> Option<(u8, Change)>) {
    if app.is_null() || !visible() {
        return;
    }
    let Some((kind, change)) = PANEL.lock().ok().and_then(|mut panel| change(&mut panel)) else {
        return;
    };
    let target = TARGET.load(Ordering::Acquire);
    // SAFETY: both native slider listeners pass the selector, a borrowed change and the live GPUI app.
    let apply: extern "C-unwind" fn(u8, &Change, *mut c_void) = unsafe { std::mem::transmute(target) };
    apply(kind, &change, app);
}

pub fn render(g: &Gpui) -> Div {
    let mut card = g.card(6.0, 10.0, [0.64, 0.07, 0.15, 1.0], true);
    let Ok(mut panel) = PANEL.lock() else { return card };
    let expanded = *panel
        .expanded
        .get_or_insert_with(|| settings_model::get_or("plugins.VCPanelSettings.uncollapseSettingsByDefault", false));
    let text = [0.0, 0.0, 0.94, 1.0];
    let title = g.text(
        if expanded {
            "▾  Voice Settings"
        } else {
            "▸  Voice Settings"
        },
        14.0,
        600.0,
        text,
    );
    let header = g.style(g.child(g.div(), title), |style| {
        style.put(style.layout.mouse_cursor, 5u8)
    });
    card = g.child(
        card,
        g.attach_left_click(header, "voice-settings", |_, app| {
            if let Ok(mut panel) = PANEL.lock() {
                panel.expanded = Some(!panel.expanded.unwrap_or_default());
            }
            Gpui::notify_current_view(app);
        }),
    );
    if !expanded {
        return card;
    }
    for (index, arg, title, max) in [(1, OUTPUT, "Output", 200.0), (0, INPUT, "Input", 100.0)] {
        let prefix = if index == 0 { "input" } else { "output" };
        if !settings_model::get_or(&format!("plugins.VCPanelSettings.{prefix}Volume"), true) {
            continue;
        }
        let value = panel
            .drag
            .filter(|(i, _)| *i == index)
            .map(|(_, v)| v)
            .or(panel.levels[index]);
        let shown = value.map(|v| format!("{v:.0}%")).unwrap_or_default();
        let header = settings_model::get_or(&format!("plugins.VCPanelSettings.show{title}VolumeHeader"), true);
        if header {
            card = g.child(card, g.text(&format!("{title} volume  {shown}"), 13.0, 500.0, text));
        }
        let marks = [
            (0.0, "0%"),
            (
                max / 2.0,
                if header {
                    if index == 0 { "50%" } else { "100%" }
                } else {
                    title
                },
            ),
            (max, if index == 0 { "100%" } else { "200%" }),
        ];
        card = g.child(card, g.slider(value, &marks, false, &shown, arg, slide));
    }
    card
}

#[test]
fn vc_panel_settings_only_follows_our_voice_channel() {
    let _lock = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    state::reset();
    state::ingest("READY", r#"{"user":{"id":"848339671629299742","username":"thororen"}}"#);
    state::ingest("VOICE_STATE_UPDATE", r#"{"user_id":"1","channel_id":"2"}"#);
    assert!(!state::in_voice());
    state::ingest(
        "VOICE_STATE_UPDATE",
        r#"{"user_id":"848339671629299742","channel_id":"2"}"#,
    );
    assert!(state::in_voice());
    state::ingest(
        "VOICE_STATE_UPDATE",
        r#"{"user_id":"848339671629299742","channel_id":null}"#,
    );
    assert!(!state::in_voice());
    state::reset();
}

#[test]
fn vc_panel_settings_clamps_each_range_and_commits_once_per_drag() {
    let mut panel = Panel::default();
    assert!(panel.release().is_none());
    panel.slide(INPUT, 1.1);
    panel.slide(OUTPUT, f32::NAN);
    let (kind, change) = panel.release().unwrap();
    assert_eq!((kind, change.value, change.committed), (0, 100.0, 1));
    assert!(panel.release().is_none());
    panel.slide(OUTPUT, 0.8);
    assert_eq!(panel.release().unwrap().1.value, 160.0);
    panel.slide(INPUT, -0.4);
    panel.slide(INPUT, 0.25);
    let (kind, change) = panel.release().unwrap();
    assert_eq!((kind, change.previous, change.value), (0, 100.0, 25.0));
    assert_eq!(panel.levels, [Some(25.0), Some(160.0)]);
}

#[test]
fn vc_panel_settings_previews_from_the_last_native_level_until_release() {
    let mut panel = Panel::default();
    assert!(!panel.sync([20.0, 160.0]));
    panel.expanded = Some(true);
    assert!(panel.sync([20.0, 160.0]));
    assert!(!panel.sync([20.0, 160.0]));
    assert!(panel.slide("other", 0.25).is_none());
    let (kind, first) = panel.slide(OUTPUT, 0.25).unwrap();
    assert_eq!(
        (kind, first.value, first.previous, first.committed),
        (1, 50.0, 160.0, 0)
    );
    assert!(!panel.sync([75.0, 50.0]));
    assert!(panel.slide(OUTPUT, 0.25).is_none());
    let (_, next) = panel.slide(OUTPUT, 0.0625).unwrap();
    assert_eq!((next.value, next.previous, next.committed), (12.5, 160.0, 0));
    let (_, last) = panel.release().unwrap();
    assert_eq!((last.value, last.previous, last.committed), (12.5, 160.0, 1));
    assert!(panel.release().is_none());
    assert!(!panel.sync([f32::NAN, 1.0]));
    assert!(panel.sync([75.0, 220.0]));
    assert_eq!(panel.levels, [Some(75.0), Some(200.0)]);
    let (kind, input) = panel.slide(INPUT, 0.5).unwrap();
    assert_eq!((kind, input.value, input.previous, input.committed), (0, 50.0, 75.0, 0));
}

#[test]
fn vc_panel_settings_locates_both_volume_actions() {
    use crate::utils::pins::{Address, Pins};
    let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
    };
    let target = locate(&image).unwrap();
    let mut pins = Pins::open(&image, "vc_panel_settings");
    pins.pin("volume", Some(Address(target - image.base)));
    let levels = locate_levels(&image).unwrap();
    pins.address("input", levels.input);
    pins.address("output", levels.output);
    pins.address("input_percent", levels.input_percent);
    pins.address("output_percent", levels.output_percent);
}
