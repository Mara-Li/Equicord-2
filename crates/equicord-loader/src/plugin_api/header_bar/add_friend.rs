use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use serde_json::json;

use crate::components::gpui::{self, Div, Gpui};
use crate::plugin_api::extensions;
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Target};

fn locate(image: &Image) -> Result<(usize, usize), String> {
    let into_any = gpui::locate::basics(image)?.into_any;
    let output = flow::output_register(arguments::abi(image).map_err(|e| e.describe("Add Friend"))?);
    let status = image.find(b"add-friend-status");
    let mut sites = BTreeSet::new();
    for form in super::functions_referencing(image, b"friends-add-form") {
        let Some((start, end)) = image.function_bounds(form) else {
            continue;
        };
        let Some((label, _)) = flow::addresses(image, start, end)
            .into_iter()
            .find(|(_, addr)| status.contains(addr))
        else {
            continue;
        };
        flow::walk_with_output::<()>(image, start, end, |ins, state| {
            if ins.at <= label
                || state.value(output) != Value::Output
                || !matches!(state.argument(usize::from(!image.arm64)), Value::Stack(_))
            {
                return ControlFlow::Continue(());
            }
            let target = match ins.op {
                Op::Call(Target::Direct(target)) => Some(target),
                Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
                _ => None,
            };
            if let Some(target) = target
                && crate::patches::locate::forwards_to(image, target, into_any)
            {
                sites.insert((ins.at, target));
            }
            ControlFlow::Continue(())
        });
    }
    if sites.len() != 1 {
        return Err(format!(
            "expected one Add Friend form conversion, found {}",
            sites.len()
        ));
    }
    Ok(sites.pop_first().unwrap())
}

#[repr(C)]
struct Element([std::mem::MaybeUninit<usize>; 4]);

type IntoAny = unsafe extern "C-unwind" fn(*mut Div) -> Element;
static ORIGINAL: OnceLock<IntoAny> = OnceLock::new();

unsafe extern "C-unwind" fn render(form: *mut Div) -> Element {
    let g = Gpui;
    if extensions::has_visible_slot("add_friend") && gpui::is_ready() {
        for entry in extensions::visible_by_priority("add_friend") {
            if entry.meta["visible"] == false {
                continue;
            }
            if !entry.meta["node"].is_object() {
                crate::bridge::dispatch_event(
                    "equicord:extension-action",
                    json!({"slot":"add_friend","owner":entry.owner,"id":entry.id,"action":"mount"}),
                );
                continue;
            }
            let panel = crate::components::settings::tabs::plugins::render_extension_node(
                &g,
                "add_friend",
                &entry.owner,
                &entry.id,
                &entry.meta["node"],
            );
            // SAFETY: The form owns this stack Div until the final into_any call consumes it.
            unsafe { form.write(g.child(form.read(), panel)) };
        }
    }
    // SAFETY: The original call consumes the form once and returns its 32-byte AnyElement.
    unsafe { ORIGINAL.get().unwrap()(form) }
}

pub(super) fn install(image: &Image) -> Result<(), String> {
    let (site, convert) = locate(image)?;
    crate::utils::hook::replace_direct_call(image, site, convert, render as *const () as usize, || {
        // SAFETY: locate follows the call to GPUI's Div::into_any and checks the output pointer.
        let original = unsafe { std::mem::transmute::<usize, IntoAny>(convert) };
        ORIGINAL.set(original).map_err(|_| "Add Friend form already installed")
    })
}

#[test]
fn locates_add_friend_form() {
    use crate::utils::image::testing::load;
    use crate::utils::pins::Pins;

    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = load(variable) else {
            continue;
        };
        let (site, convert) = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
        let mut pins = Pins::open(&image, "add_friend");
        pins.address("form", site);
        pins.address("into_any", convert);
    }
}
