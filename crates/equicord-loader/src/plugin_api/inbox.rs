use std::ops::ControlFlow;
use std::sync::{Mutex, OnceLock};

use super::extensions::{self, ExtensionEntry};

use crate::patches::{leyline, locate::functions_referencing};
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::Op;

fn locate(image: &Image) -> Result<(usize, usize, usize), String> {
    let frames = functions_referencing(image, b"inbox-popout-frame");
    let headers = functions_referencing(image, b"inbox-tab-bar");
    let mut sites = Vec::new();
    for frame in frames {
        let Some((_, end)) = image.function_bounds(frame) else {
            continue;
        };
        let mut children = Vec::new();
        flow::walk::<()>(image, frame, end, |ins, state| {
            if matches!(ins.op, Op::Call(_))
                && let Value::Argument(index @ (0 | 1)) = state.argument(1)
                && matches!(state.argument(0), Value::Returned(_))
                && let [(_, append)] = image.branches(ins.at, ins.next(), Callees::CALLS)[..]
            {
                children.push((index, append));
            }
            ControlFlow::Continue(())
        });
        let [(0, first), (1, second)] = children[..] else {
            continue;
        };
        if first != second {
            continue;
        }
        for call in image.callers(frame) {
            let Some((render, end)) = image.function_bounds(call) else {
                continue;
            };
            flow::walk::<()>(image, render, end, |ins, state| {
                if ins.at == call
                    && let Value::Returned(Some(header)) = state.argument(0)
                    && headers.contains(&header)
                    && matches!(state.argument(1), Value::Returned(_))
                    && matches!(state.argument(2), Value::Returned(_))
                    && image
                        .branches(ins.at, ins.next(), Callees::CALLS)
                        .contains(&(ins.at, frame))
                {
                    sites.push((ins.at, frame, first));
                }
                ControlFlow::Continue(())
            });
        }
    }
    let [(site, frame, append)] = sites[..] else {
        return Err(format!("Inbox frame not unique ({} matches)", sites.len()));
    };
    arguments::forwards(image, frame, 3).map_err(|e| e.describe("Inbox frame"))?;
    let make_mut = leyline::verify_append(image, append)?;
    Ok((site, frame, leyline::locate_drop_slow(image, make_mut)?))
}

type Frame = extern "C-unwind" fn(usize, usize, usize) -> usize;
pub(crate) static ORIGINAL: OnceLock<(Frame, usize)> = OnceLock::new();
static SELECTED: Mutex<Option<(String, String)>> = Mutex::new(None);

pub(crate) fn tabs() -> (Vec<ExtensionEntry>, Option<usize>) {
    let mut tabs = extensions::visible_by_priority("inbox_tab");
    tabs.retain(|tab| tab.meta["node"].is_object() && tab.meta["visible"] != false);
    let mut selection = SELECTED.lock().unwrap_or_else(|e| e.into_inner());
    let active = selection
        .as_ref()
        .and_then(|(owner, id)| tabs.iter().position(|tab| &tab.owner == owner && &tab.id == id));
    if active.is_none() {
        *selection = None;
    }
    (tabs, active)
}

pub(crate) fn select(tab: Option<(String, String)>) {
    *SELECTED.lock().unwrap_or_else(|e| e.into_inner()) = tab;
    crate::components::gpui::redraw_workspace();
}

pub(super) fn removed(owner: &str, id: Option<&str>) {
    let mut selection = SELECTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((plugin, tab)) = selection.as_ref()
        && plugin == owner
        && id.is_none_or(|id| id == tab)
    {
        *selection = None;
    }
}

pub(crate) fn install(image: &Image) -> String {
    let result = locate(image).and_then(|(site, frame, release)| {
        let detour = super::message_decorations::inbox_frame as *const () as usize;
        crate::utils::hook::replace_direct_call(image, site, frame, detour, || {
            // SAFETY: the verified frame consumes the header and page boxes followed by the theme pointer.
            let original = unsafe { std::mem::transmute::<usize, Frame>(frame) };
            ORIGINAL
                .set((original, release))
                .map_err(|_| "Inbox frame already installed")
        })
    });
    match result {
        Ok(()) => "inbox: hooked tabs".into(),
        Err(error) => format!("inbox: {error}"),
    }
}

#[test]
fn inbox_tabs_follow_the_owner_through_updates_and_removal() {
    use serde_json::json;
    let _home = crate::api::settings_model::tests::Home::new("inbox");
    for owner in ["FirstInbox", "SecondInbox"] {
        extensions::register(
            owner,
            "inbox_tab",
            "",
            "log",
            json!({"node":{"type":"text","text":owner}}),
        )
        .unwrap();
    }
    select(Some(("SecondInbox".into(), "log".into())));
    assert_eq!(tabs().1, Some(1));
    extensions::clear_owner("FirstInbox");
    assert!(extensions::update(
        "SecondInbox",
        "inbox_tab",
        "",
        "log",
        json!({"node":{"type":"text","text":"Updated"}})
    ));
    let (items, selected) = tabs();
    assert_eq!(items[selected.unwrap()].meta["node"]["text"], "Updated");
    assert!(extensions::unregister("SecondInbox", "inbox_tab", "", "log"));
    extensions::register("SecondInbox", "inbox_tab", "", "log", items[0].meta.clone()).unwrap();
    assert_eq!(tabs().1, None);
    select(Some(("SecondInbox".into(), "log".into())));
    extensions::clear_owner("SecondInbox");
    assert!(SELECTED.lock().unwrap().is_none());
}

#[test]
fn locates_the_inbox_frame_and_its_owned_children() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, frame, release) = locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "inbox");
        pins.address("build", site);
        pins.address("frame", frame);
        pins.address("drop_slow", release);
    }
}
