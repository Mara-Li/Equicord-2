use std::cell::RefCell;
use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use super::locate::functions_referencing;
use crate::components::gpui::{self, Div, Gpui};
use crate::plugin_api::message_decorations;
use crate::plugins::natives;
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::fnv::{FNV1A_64_OFFSET, fnv1a_64};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{Cond, Condition, Op, Target};

struct Sites {
    prepare: (usize, usize),
    measure: (usize, usize),
    modal: (usize, usize),
    inline_footer: (usize, usize),
    modal_footer: (usize, usize),
    file_offset: usize,
}

fn locate(image: &Image) -> Result<Sites, String> {
    let owners = functions_referencing(image, b"PREVIEW_CONTROLS_LABEL");
    let renderer = |label: &[u8]| {
        let matches = functions_referencing(image, label);
        let candidates = owners.intersection(&matches).copied().collect::<Vec<_>>();
        let [start] = candidates[..] else {
            return Err("file preview footer is not unique");
        };
        image.function_bounds(start).ok_or("missing file preview bounds")
    };
    let inline = renderer(b"text-footer")?;
    let modal = renderer(b"text-whole-footer")?;
    let bytes = functions_referencing(image, b"PREVIEW_BYTES_LEFT");
    let lines = functions_referencing(image, b"PREVIEW_LINES_LEFT");
    let abi = arguments::abi(image).map_err(|e| e.describe("file preview"))?;
    let first = usize::from(abi != Abi::Arm64);
    type Call = (usize, usize, Value, Value, Value, [Value; 2]);
    let fields = |(start, end)| {
        let mut calls = Vec::new();
        flow::walk::<()>(image, start, end, |ins, state| {
            let target = match ins.op {
                Op::Call(Target::Direct(to)) => to,
                Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode).unwrap_or_default(),
                Op::Call(_) => 0,
                _ => return ControlFlow::Continue(()),
            };
            let out = state.value(flow::output_register(abi));
            calls.push((
                ins.at,
                target,
                out,
                state.argument(first),
                state.argument(first + 1),
                [state.argument(0), state.argument(1)],
            ));
            ControlFlow::Continue(())
        });
        calls
    };
    let card = fields(inline);
    let whole = fields(modal);
    let footer = |calls: &[Call]| {
        let mut sites = calls.windows(2).filter_map(|pair| {
            let [
                (_, _, Value::Stack(out), Value::Address(key), Value::Constant(22), _),
                (at, target, _, _, _, [Value::Returned(Some(_)), Value::Stack(label)]),
            ] = pair
            else {
                return None;
            };
            (*target != 0 && out == label && image.read(*key, 22) == Some(b"PREVIEW_CONTROLS_LABEL"))
                .then_some((*at, *target))
        });
        sites
            .next()
            .filter(|_| sites.next().is_none())
            .ok_or("missing file preview label setter")
    };
    let inline_footer = footer(&card)?;
    let modal_footer = footer(&whole)?;
    let inline_calls = image.callees(inline_footer.1, Callees::DIRECT_AND_SLOT_CALLS);
    let modal_calls = image.callees(modal_footer.1, Callees::DIRECT_AND_SLOT_CALLS);
    if inline_footer.1 != modal_footer.1 && (inline_calls.is_empty() || inline_calls.first() != modal_calls.first()) {
        return Err("file preview label setters disagree".into());
    }
    let count = whole
        .iter()
        .filter_map(|&(_, target, _, value, ..)| {
            let Value::Loaded {
                from:
                    Holder::Loaded {
                        from: Root::Argument(0),
                        offset,
                    },
                offset: 40,
                size: 8,
            } = value
            else {
                return None;
            };
            (bytes.contains(&target) && (0..4096).contains(&offset)).then_some((offset, target))
        })
        .collect::<Vec<_>>();
    let [(file_offset, format_bytes)] = count[..] else {
        return Err("missing whole file byte count".into());
    };
    let file = Holder::Loaded {
        from: Root::Argument(0),
        offset: file_offset,
    };
    if !whole.iter().any(|&(_, target, _, source, ..)| {
        source == Value::Offset { from: file, offset: 16 }
            && card.iter().any(|&(_, copy, _, text, ..)| {
                copy != 0
                    && copy == target
                    && text
                        == Value::Offset {
                            from: Holder::Argument(4),
                            offset: 16,
                        }
            })
    }) {
        return Err("file preview text fields disagree".into());
    }
    let preview = Holder::Argument(4);
    if !card.iter().any(|&(_, target, _, kind, left, _)| {
        kind == Value::Loaded {
            from: preview,
            offset: 0,
            size: 8,
        } && left
            == Value::Loaded {
                from: preview,
                offset: 8,
                size: 8,
            }
            && lines.contains(&target)
            && image.callees(target, Callees::CALLS).contains(&format_bytes)
    }) {
        return Err("missing inline preview byte count".into());
    }
    let Some(&(site, measure, ..)) = card.first() else {
        return Err("missing preview measurement".into());
    };
    let selected = flow::walk(image, inline.0, site, |ins, state| {
        if let Op::Select { dst, yes, no } = ins.op
            && dst == flow::argument_registers(abi)[0]
        {
            return ControlFlow::Break((ins.condition, state.operand(yes), state.operand(no)));
        }
        ControlFlow::Continue(())
    });
    if measure == 0
        || !matches!(
            selected,
            Some((
                Some(Condition::Flags(Cond::NotEqual)),
                Value::Argument(4),
                Value::Constant(0)
            )) | Some((
                Some(Condition::Flags(Cond::Equal)),
                Value::Constant(0),
                Value::Argument(4)
            ))
        )
    {
        return Err("unexpected preview argument".into());
    }
    let [inner] = image.callers(inline.0)[..] else {
        return Err("inline file preview caller is not unique".into());
    };
    let parent = image.function_start(inner).ok_or("missing inline preview caller")?;
    let [outer] = image.callers(parent)[..] else {
        return Err("inline file source is not unique".into());
    };
    let source = fields(image.function_bounds(outer).ok_or("missing file source bounds")?);
    let mut builders = source.windows(2).filter_map(|pair| {
        let [
            (
                at,
                target,
                Value::Stack(_),
                Value::Offset {
                    from: Holder::SecondReturned(_),
                    offset: 16,
                },
                _,
                _,
            ),
            (next, size, ..),
        ] = pair
        else {
            return None;
        };
        (*size == measure && *next < outer).then_some((*at, *target))
    });
    let (prepare, builder) = builders
        .next()
        .filter(|_| builders.next().is_none())
        .ok_or("missing file preview builder")?;
    let (start, end) = image.function_bounds(builder).ok_or("missing preview builder bounds")?;
    let mut reads = Vec::new();
    let mut writes = Vec::new();
    flow::walk_with_output::<()>(image, start, end, |ins, state| {
        match ins.op {
            Op::Load { mem, size: 8, pair, .. } => {
                if let Value::Offset {
                    from: Holder::Argument(0),
                    offset,
                } = state.address(mem, 0)
                {
                    reads.push(offset);
                    if pair.is_some() {
                        reads.push(offset + 8);
                    }
                }
            }
            Op::Store { mem, size, pair, .. } => {
                let offset = match state.address(mem, 0) {
                    Value::Output => 0,
                    Value::Offset {
                        from: Holder::Output,
                        offset,
                    } => offset,
                    _ => return ControlFlow::Continue(()),
                };
                writes.extend(offset..offset + i64::from(size) * if pair.is_some() { 2 } else { 1 });
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    if ![8, 16, 24].iter().all(|offset| reads.contains(offset))
        || !(0..48).chain([49]).all(|offset| writes.contains(&offset))
        || writes
            .iter()
            .any(|&offset| !(0..size_of::<Summary>() as i64).contains(&offset))
    {
        return Err("unexpected file preview fields".into());
    }
    let [caller] = image.callers(modal.0)[..] else {
        return Err("whole file preview caller is not unique".into());
    };
    for (target, count) in [
        (builder, first + 2),
        (measure, 1),
        (modal.0, 2),
        (inline_footer.1, 2),
        (modal_footer.1, 2),
    ] {
        if target == measure && image.arm64 {
            let (_, end) = image
                .function_bounds(measure)
                .ok_or("missing preview measurement bounds")?;
            let mut text = false;
            let mut stack_arg = false;
            flow::walk::<()>(image, measure, end, |ins, state| {
                if let Op::Load {
                    mem,
                    size: 8,
                    pair: Some(_),
                    ..
                } = ins.op
                    && state.address(mem, 0)
                        == (Value::Offset {
                            from: Holder::Argument(0),
                            offset: 24,
                        })
                {
                    text = true;
                }
                if let Some(mem) = ins.mem
                    && matches!(state.address(mem, 0), Value::Stack(n) if n >= 0)
                {
                    stack_arg = true;
                }
                ControlFlow::Continue(())
            });
            if !text || stack_arg {
                return Err("unexpected preview measurement input".into());
            }
        } else {
            arguments::forwards(image, target, count).map_err(|e| e.describe("file preview"))?;
        }
    }
    Ok(Sites {
        prepare: (prepare, builder),
        measure: (site, measure),
        modal: (caller, modal.0),
        inline_footer,
        modal_footer,
        file_offset: file_offset as usize,
    })
}

static SITES: OnceLock<Sites> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
const CONFIRMATION: Duration = Duration::from_secs(2);

thread_local! {
    static PENDING: RefCell<Option<(usize, Preview)>> = const { RefCell::new(None) };
    static INLINE: RefCell<Option<Preview>> = const { RefCell::new(None) };
    static MODAL: RefCell<Option<(Preview, u64)>> = const { RefCell::new(None) };
    static COPIED: RefCell<Vec<(u64, Instant)>> = const { RefCell::new(Vec::new()) };
}

pub(crate) struct Preview(Option<String>);

impl Preview {
    unsafe fn for_card(file: *const usize) -> Option<Self> {
        let (ptr, full) = PENDING.take()?;
        // SAFETY: measurement gets the optional summary, whose String survives the move into the card.
        (!file.is_null() && unsafe { *file.add(3) } == ptr).then_some(full)
    }

    unsafe fn read(file: *const usize) -> Option<Self> {
        if !crate::utils::sys::is_plausible_ptr(file as usize) {
            return None;
        }
        // SAFETY: both renderers borrow the loaded String followed by the remaining byte count.
        let [cap, ptr, len, left] = unsafe { file.cast::<[usize; 4]>().read() };
        if left != 0 {
            return Some(Self(None));
        }
        if len == 0 {
            return Some(Self(Some(String::new())));
        }
        if len > cap || cap > isize::MAX as usize || len > 5 * 1024 * 1024 || !crate::utils::sys::is_plausible_ptr(ptr)
        {
            return None;
        }
        // SAFETY: copy the borrowed bytes while the renderer still owns the file.
        let text = std::str::from_utf8(unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }).ok()?;
        Some(Self(Some(text.to_owned())))
    }

    fn contents(&self, scope: u64) -> Option<(u64, &str)> {
        let text = self.0.as_deref()?;
        Some((fnv1a_64(FNV1A_64_OFFSET ^ scope, text.as_bytes()), text))
    }

    pub(crate) fn render(&self, g: &Gpui, scope: u64) -> Div {
        if !enabled() {
            return g.div();
        }
        let (color, hover, _) = Gpui::slot_icon_colors(&serde_json::Value::Null);
        let Some((key, text)) = self.contents(scope) else {
            return g.slot_icon_button(
                "eq-file-too-large",
                "File too large to copy",
                "icons/Deny.svg",
                24.,
                18.,
                4.,
                color,
                hover,
                None,
                |_| {},
            );
        };
        if copied(key) {
            return g.slot_icon_button(
                "eq-file-copied",
                "Copied!",
                "icons/CheckmarkSmall.svg",
                24.,
                18.,
                4.,
                color,
                hover,
                None,
                |_| {},
            );
        }
        let glyph = g.hover_icon("icons/Copy.svg", 18., color, hover);
        g.slot_glyph_button_owned(
            "eq-copy-file",
            &format!("{key}:{text}"),
            "Copy File Contents",
            glyph,
            24.,
            4.,
            None,
            copy,
        )
    }
}

fn copied(key: u64) -> bool {
    COPIED.with_borrow_mut(|entries| {
        entries.retain(|(_, time)| time.elapsed() < CONFIRMATION);
        entries.iter().any(|&(id, _)| id == key)
    })
}

fn copy(arg: &str) {
    let Some((id, text)) = arg.split_once(':') else { return };
    let Ok(key) = id.parse() else { return };
    let app = gpui::click_app();
    if !enabled() || app.is_null() || copied(key) {
        return;
    }
    // SAFETY: this callback runs synchronously with the button's live App.
    if !unsafe { gpui::platform::write_to_clipboard(app, text) } {
        let _ = natives::call("showToast", &json!(["Could not copy file contents.", "critical"]));
        return;
    }
    COPIED.with_borrow_mut(|entries| entries.push((key, Instant::now())));
    let _ = natives::call("showToast", &json!(["Copied to clipboard!", "success"]));
    message_decorations::request_redraw();
    let _ = std::thread::Builder::new().spawn(|| {
        std::thread::sleep(CONFIRMATION);
        if enabled() {
            message_decorations::request_redraw();
        }
    });
}

pub(crate) fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

#[repr(C)]
struct Summary {
    kind: usize,
    remaining: usize,
    text: [usize; 3],
    lines: usize,
    flags: std::mem::MaybeUninit<usize>,
}

unsafe extern "C-unwind" fn prepare(file: *const usize, expanded: u32) -> Summary {
    // SAFETY: the checked builder returns the summary through the platform's hidden output pointer.
    let original: extern "C-unwind" fn(*const usize, u32) -> Summary =
        unsafe { std::mem::transmute(SITES.get().unwrap().prepare.1) };
    let result = original(file, expanded);
    let pending = if enabled() && result.kind != usize::MAX {
        // SAFETY: the builder borrows the full file for this render.
        unsafe { Preview::read(file) }.map(|full| (result.text[1], full))
    } else {
        None
    };
    PENDING.set(pending);
    result
}

unsafe extern "C-unwind" fn measure(file: *const usize) -> f32 {
    // SAFETY: the validated measurement site selects this card's optional preview.
    INLINE.set(unsafe { Preview::for_card(file) });
    // SAFETY: forward the validated measurement call with its original argument.
    let original: extern "C-unwind" fn(*const usize) -> f32 =
        unsafe { std::mem::transmute(SITES.get().unwrap().measure.1) };
    original(file)
}

unsafe extern "C-unwind" fn modal(view: *const u8, cx: usize) -> usize {
    let sites = SITES.get().unwrap();
    // SAFETY: the modal reads its file through this field before formatting the byte count.
    let preview = if enabled() && !view.is_null() {
        unsafe {
            let file = view.add(sites.file_offset).cast::<*const usize>().read();
            Preview::read(file.wrapping_add(2)).map(|preview| (preview, file as u64))
        }
    } else {
        None
    };
    let previous = MODAL.replace(preview);
    // SAFETY: the sole render call takes the view and context and returns the owned node.
    let original: extern "C-unwind" fn(*const u8, usize) -> usize = unsafe { std::mem::transmute(sites.modal.1) };
    let node = original(view, cx);
    MODAL.set(previous);
    node
}

extern "C-unwind" fn footer<const WHOLE: bool>(node: usize, label: usize) -> usize {
    let sites = SITES.get().unwrap();
    let setter = if WHOLE {
        sites.modal_footer.1
    } else {
        sites.inline_footer.1
    };
    // SAFETY: both footers pass the owned box and localized label to this setter.
    let original: extern "C-unwind" fn(usize, usize) -> usize = unsafe { std::mem::transmute(setter) };
    let preview = if WHOLE {
        MODAL.take()
    } else {
        INLINE.take().map(|file| (file, message_decorations::next_file_scope()))
    };
    let node = original(node, label);
    let Some((file, scope)) = preview.filter(|_| enabled()) else {
        return node;
    };
    message_decorations::append_file_copy(node, file, scope)
}

pub fn install(image: &Image) -> String {
    if !message_decorations::hosts_views() {
        return "CopyFileContents: hosted views unavailable".into();
    }
    let sites = match locate(image) {
        Ok(sites) => sites,
        Err(err) => return format!("CopyFileContents: {err}"),
    };
    let calls = [
        (sites.prepare, prepare as *const () as usize),
        (sites.measure, measure as *const () as usize),
        (sites.modal, modal as *const () as usize),
        (sites.inline_footer, footer::<false> as *const () as usize),
        (sites.modal_footer, footer::<true> as *const () as usize),
    ];
    if SITES.set(sites).is_err() {
        return "CopyFileContents: already installed".into();
    }
    for ((site, target), detour) in calls {
        if let Err(err) = replace_direct_call(image, site, target, detour, || Ok(())) {
            return format!("CopyFileContents: {err}");
        }
    }
    natives::register("setCopyFileContents", |args| {
        ENABLED.store(args[0].as_bool().unwrap_or(false), Ordering::Release);
        message_decorations::request_redraw();
        Ok(json!(true))
    });
    "CopyFileContents: native file previews".into()
}

#[test]
fn copy_file_contents_keeps_the_unabridged_text_only_for_its_card() {
    assert_eq!(size_of::<Summary>(), 56);
    assert_eq!(std::mem::offset_of!(Summary, text), 16);
    let full = "line\r\n".repeat(105) + "最後";
    let short = "line\n".repeat(6);
    let file = [full.capacity(), full.as_ptr() as usize, full.len(), 0];
    let summary = [0, 100, short.capacity(), short.as_ptr() as usize, short.len()];
    // SAFETY: both strings and their descriptor arrays outlive all reads.
    unsafe {
        PENDING.set(Some((summary[3], Preview::read(file.as_ptr()).unwrap())));
        assert_eq!(Preview::for_card(summary.as_ptr()).unwrap().0, Some(full));
        assert!(Preview::for_card(summary.as_ptr()).is_none());
        PENDING.set(Some((summary[3], Preview(None))));
        assert!(Preview::for_card(std::ptr::null()).is_none());
        assert!(PENDING.take().is_none());
        PENDING.set(Some((summary[3] + 1, Preview(None))));
        assert!(Preview::for_card(summary.as_ptr()).is_none());
    }
}

#[test]
fn copy_file_contents_rejects_partial_or_invalid_buffers() {
    let bad = [u64::MAX];
    // SAFETY: only the invalid UTF-8 case reaches a byte read and its allocation is live.
    unsafe {
        assert!(Preview::read([0, 0, 10, 1].as_ptr()).unwrap().0.is_none());
        assert!(Preview::read([0, 0, 10, 0].as_ptr()).is_none());
        assert!(Preview::read([8, bad.as_ptr() as usize, 8, 0].as_ptr()).is_none());
        assert_eq!(Preview::read([0, 1, 0, 0].as_ptr()).unwrap().0.as_deref(), Some(""));
    }
}

#[test]
fn copy_file_contents_confirms_only_the_clicked_preview() {
    let preview = Preview(Some("same contents".into()));
    let (first, _) = preview.contents(1).unwrap();
    let (second, _) = preview.contents(2).unwrap();
    assert!(Preview(None).contents(1).is_none());
    COPIED.set(vec![(first, Instant::now() - CONFIRMATION), (second, Instant::now())]);
    assert!(!copied(first));
    assert!(copied(second));
    assert!(!copied(Preview(Some("changed".into())).contents(2).unwrap().0));
    COPIED.take();
}

#[test]
fn locates_copy_file_contents() {
    use crate::utils::pins::{Offset, Pins};
    for var in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(var) else {
            continue;
        };
        let sites = locate(&image).unwrap_or_else(|e| panic!("{var}: {e}"));
        let mut pins = Pins::open(&image, "copy_file_contents");
        pins.address("prepare", sites.prepare.1);
        pins.address("prepare_call", sites.prepare.0);
        pins.address("measure", sites.measure.1);
        pins.address("measure_call", sites.measure.0);
        pins.address("modal", sites.modal.1);
        pins.address("modal_call", sites.modal.0);
        pins.address("setter", sites.inline_footer.1);
        if sites.modal_footer.1 != sites.inline_footer.1 {
            pins.address("modal_setter", sites.modal_footer.1);
        }
        pins.address("inline_footer", sites.inline_footer.0);
        pins.address("modal_footer", sites.modal_footer.0);
        pins.pin("file_offset", Offset(sites.file_offset));
    }
}
