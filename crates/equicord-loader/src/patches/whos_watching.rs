use std::ops::ControlFlow;
use std::sync::OnceLock;

use super::locate::functions_referencing;
use crate::plugin_api::extensions;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::intern::Interner;
use crate::utils::ops::{Op, Target};

struct Label {
    site: usize,
    original: usize,
    constructor: usize,
}

static LABEL: OnceLock<Label> = OnceLock::new();
static TEXT: Interner = Interner::new("spectator labels", 2048, 512 << 10);

fn locate(image: &Image) -> Option<Label> {
    let stop = functions_referencing(image, b"STOP_STREAMING");
    let share = functions_referencing(image, b"SHARE_YOUR_SCREEN");
    let mut sites = Vec::new();
    for builder in functions_referencing(image, b"rtc-stream") {
        let (_, end) = image.function_bounds(builder)?;
        let mut label = None;
        flow::walk::<()>(image, builder, end, |ins, state| {
            if let Op::Call(Target::Direct(target)) = ins.op {
                if stop.contains(&target)
                    && share.contains(&target)
                    && matches!(state.argument(0), Value::Stack(_))
                    && matches!(
                        state.argument(1),
                        Value::Loaded {
                            from: Holder::Argument(1),
                            size: 1,
                            ..
                        }
                    )
                {
                    label = Some((ins.at, target));
                }
                if let Some((site, original)) = label
                    && let Value::Address(key) = state.argument(1)
                    && image.read(key, 20) == Some(b"GO_LIVE_SHARE_SCREEN")
                    && state.argument(2) == Value::Constant(20)
                    && image.callees(original, Callees::CALLS).contains(&target)
                {
                    sites.push(Label {
                        site,
                        original,
                        constructor: target,
                    });
                }
            }
            ControlFlow::Continue(())
        });
    }
    let [label] = <[_; 1]>::try_from(sites).ok()?;
    crate::utils::arguments::forwards(image, label.original, 2).ok()?;
    Some(label)
}

extern "C-unwind" fn stream_label(out: *mut u8, state: u8) -> *mut u8 {
    let label = LABEL.get().unwrap();
    if let Some(entry) = extensions::visible_for_slot("user_area")
        .into_iter()
        .find(|e| e.owner == "WhosWatching")
        && let Some(text) = entry.meta["tooltip"].as_str()
        && let Ok(text) = TEXT.get(text)
    {
        let id = "EQUICORD_STREAM_SPECTATORS";
        let fallback = [text.as_ptr() as usize, text.len(), 1, 0];
        // SAFETY: both stream labels use the sidebar label constructor with a static fallback.
        let ctor: extern "C-unwind" fn(*mut u8, *const u8, usize, u64, &[usize; 4]) =
            unsafe { std::mem::transmute(label.constructor) };
        ctor(out, id.as_ptr(), id.len(), 0x4551535045435401, &fallback);
        return out;
    }
    // SAFETY: the screen control passes the label output and one byte of stream state.
    let original: extern "C-unwind" fn(*mut u8, u8) -> *mut u8 = unsafe { std::mem::transmute(label.original) };
    original(out, state)
}

pub fn install(image: &Image) -> String {
    let Some(label) = locate(image) else {
        return "WhosWatching: stream label unavailable".into();
    };
    match crate::utils::hook::replace_direct_call(
        image,
        label.site,
        label.original,
        stream_label as *const () as usize,
        || LABEL.set(label).map_err(|_| "stream label already installed"),
    ) {
        Ok(()) => "WhosWatching: ready".into(),
        Err(e) => format!("WhosWatching: {e}"),
    }
}

#[test]
fn whos_watching_locates_stream_label() {
    let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
    };
    let label = locate(&image).unwrap();
    let mut pins = crate::utils::pins::Pins::open(&image, "whos_watching");
    pins.address("site", label.site);
    pins.address("original", label.original);
    pins.address("constructor", label.constructor);
}
