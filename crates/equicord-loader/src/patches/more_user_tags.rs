use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::locate::{follow_tail_branches, functions_referencing};
use crate::api::{SharedString, settings_model};
use crate::utils::flow::{self, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Target};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

struct Labels {
    format: usize,
    calls: Vec<(usize, usize)>,
}

fn locate(image: &Image) -> Result<Labels, String> {
    let key = b"APP_TAG";
    let first = usize::from(!image.arm64);
    let mut calls = Vec::new();
    for start in functions_referencing(image, key) {
        let Some((_, end)) = image.function_bounds(start) else {
            continue;
        };
        flow::walk::<()>(image, start, end, |ins, state| {
            if let Op::Call(target) = ins.op
                && state.argument(first + 1) == Value::Constant(key.len() as u64)
                && let Value::Address(at) = state.argument(first)
                && image.read(at, key.len()) == Some(key)
                && let Value::Constant(_) = state.argument(first + 2)
                && let Value::Stack(args) = state.argument(first + 3)
                && let Value::Address(default) = state.pointee(Value::Stack(args))
                && state.pointee(Value::Stack(args + 8)) == Value::Constant(3)
                && image.read(default, 3) == Some(b"APP")
                && let Some(target) = match target {
                    Target::Direct(at) => Some(at),
                    Target::Slot(slot) => image.slot(slot, Slots::InCode),
                    _ => None,
                }
            {
                calls.push((ins.at, target));
            }
            ControlFlow::Continue(())
        });
    }
    let [(_, first), _, ..] = calls[..] else {
        return Err("APP labels not found".into());
    };
    let format = follow_tail_branches(image, first);
    if !calls
        .iter()
        .all(|&(_, target)| follow_tail_branches(image, target) == format)
    {
        return Err("APP label formatters differ".into());
    }
    Ok(Labels { format, calls })
}

fn replacement() -> Option<&'static str> {
    settings_model::with_read(|settings| {
        let enabled = |key: &str| settings.get(key).is_some_and(|v| v == true);
        if !enabled("plugins.MoreUserTags.enabled") {
            return None;
        }
        if enabled("plugins.MoreUserTags.dontShowBotTag") {
            return Some("");
        }
        enabled("plugins.MoreUserTags.noAppsAllowed").then_some("BOT")
    })
}

extern "C-unwind" fn app_tag(key: usize, len: usize, hash: u64, args: usize) -> SharedString {
    if let Some(text) = replacement() {
        return SharedString::new(text);
    }
    // SAFETY: each site formats APP_TAG into a SharedString from the key, hash and borrowed fallback.
    let format: extern "C-unwind" fn(usize, usize, u64, usize) -> SharedString =
        unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    format(key, len, hash, args)
}

pub fn install(image: &Image) -> String {
    let labels = match locate(image) {
        Ok(labels) => labels,
        Err(err) => return format!("MoreUserTags: {err}"),
    };
    ORIGINAL.store(labels.format, Ordering::Release);
    for &(site, target) in &labels.calls {
        if let Err(err) = replace_direct_call(image, site, target, app_tag as *const () as usize, || Ok(())) {
            return format!("MoreUserTags: {err}");
        }
    }
    format!("MoreUserTags: hooked {} APP labels", labels.calls.len())
}

#[test]
fn more_user_tags_only_matches_the_app_label() {
    use crate::utils::pins::Pins;
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let labels = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
        let mut pins = Pins::open(&image, "more_user_tags");
        pins.address("formatter", labels.format);
        pins.addresses("labels", labels.calls.into_iter().map(|(site, _)| site));
    }
}

#[test]
fn more_user_tags_hiding_wins_over_renaming() {
    let _home = settings_model::tests::Home::new("app-tag");
    let mut previous = Default::default();
    settings_model::tests::swap_store(&mut previous);
    settings_model::set("plugins.MoreUserTags.noAppsAllowed", true);
    assert_eq!(replacement(), None);
    settings_model::set("plugins.MoreUserTags.enabled", true);
    assert_eq!(replacement(), Some("BOT"));
    settings_model::set("plugins.MoreUserTags.dontShowBotTag", true);
    assert_eq!(replacement(), Some(""));
    settings_model::set("plugins.MoreUserTags.enabled", false);
    assert_eq!(replacement(), None);
    settings_model::tests::swap_store(&mut previous);
}
