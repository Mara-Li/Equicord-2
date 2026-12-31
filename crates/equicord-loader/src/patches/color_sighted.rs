use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use super::locate::functions_referencing;
use crate::api::settings_model;
use crate::utils::flow;
use crate::utils::hook::Hook;
use crate::utils::image::{Image, Slots};

static COLOR_SIGHTED_TRAMP: AtomicUsize = AtomicUsize::new(0);

#[cfg_attr(target_arch = "aarch64", allow(dead_code))]
fn hookable(image: &Image, target: usize) -> Result<(), String> {
    if image.arm64 {
        return Ok(());
    }
    crate::utils::arguments::forwards(image, target, 5).map_err(|refusal| refusal.describe("ColorSighted: hook target"))
}

pub fn locate_color_sighted(image: &Image) -> Result<usize, String> {
    const FILE_SUFFIX: &[u8] = b"mana-gpui/src/components/avatar_status.rs";
    let avatars = functions_referencing(image, b"{}-status-morph");
    if avatars.len() != 1 {
        return Err(format!("mana-avatar renderer not unique ({} matches)", avatars.len()));
    }
    let avatar_fn = *avatars.iter().next().unwrap();
    let Some((as_, ae)) = image.function_bounds(avatar_fn) else {
        return Err("mana-avatar renderer missing bounds".to_owned());
    };
    let mut call_counts: HashMap<usize, usize> = HashMap::new();
    for (_, callee) in image.calls_in(as_, ae) {
        if callee >= as_ && callee < ae {
            continue;
        }
        *call_counts.entry(callee).or_insert(0) += 1;
    }
    let mut hits = Vec::new();
    for (callee, count) in call_counts {
        if count != 2 {
            continue;
        }
        let Some((cs, ce)) = image.function_bounds(callee) else {
            continue;
        };
        let has_avatar_status_loc = flow::addresses(image, cs, ce).into_iter().any(|(_, loc)| {
            let Some(ptr) = image.slot(loc, Slots::InImage) else {
                return false;
            };
            let Some(len_bytes) = image.read(loc + 8, 8) else {
                return false;
            };
            let len = usize::from_le_bytes(len_bytes.try_into().unwrap());
            (FILE_SUFFIX.len()..=256).contains(&len)
                && image.read(ptr, len).is_some_and(|s| {
                    s.iter()
                        .map(|&c| if c == b'\\' { b'/' } else { c })
                        .collect::<Vec<u8>>()
                        .ends_with(FILE_SUFFIX)
                })
        });
        if has_avatar_status_loc {
            hits.push(callee);
        }
    }
    hits.sort_unstable();
    match hits[..] {
        [target] => Ok(target),
        _ => Err(format!("status_morph_geometry not unique ({} matches)", hits.len())),
    }
}

fn status_shape(status: u8, mobile: u8, typing: u8, settings: &BTreeMap<String, Value>) -> (u8, u8) {
    if status != 0 && settings.get("plugins.ColorSighted.enabled") == Some(&Value::Bool(true)) {
        return (0, 0);
    }
    if status != u8::MAX
        && mobile == 1
        && typing == 0
        && settings.get("plugins.PlatformIndicators.enabled") == Some(&Value::Bool(true))
        && settings.get("plugins.PlatformIndicators.colorMobileIndicator") != Some(&Value::Bool(false))
    {
        return (0, mobile);
    }
    (status, mobile)
}

extern "C" fn color_sighted_detour(out: *mut f32, avatar_size: usize, status: u8, is_mobile: u8, is_typing: u8) {
    let (eff_status, eff_mobile) = if status == 0 {
        (status, is_mobile)
    } else {
        settings_model::with_read(|settings| status_shape(status, is_mobile, is_typing, settings))
    };
    let orig = COLOR_SIGHTED_TRAMP.load(Ordering::Acquire);
    let f: extern "C" fn(*mut f32, usize, u8, u8, u8) = unsafe { std::mem::transmute(orig) };
    f(out, avatar_size, eff_status, eff_mobile, is_typing);
}

#[cfg(target_arch = "aarch64")]
pub fn install(image: &Image) -> String {
    match locate_color_sighted(image) {
        Ok(target) => {
            match unsafe { Hook::install(target, color_sighted_detour as *const () as usize, &COLOR_SIGHTED_TRAMP) } {
                Ok(h) => {
                    std::mem::forget(h);
                    format!(
                        "ColorSighted: hooked status_morph_geometry at {:#x} (+ artwork.rs SVG remap)",
                        target - image.base
                    )
                }
                Err(e) => format!("ColorSighted: hook failed: {e}"),
            }
        }
        Err(e) => format!("ColorSighted: {e}"),
    }
}

#[cfg(target_arch = "x86_64")]
pub fn install(image: &Image) -> String {
    match locate_color_sighted(image) {
        Ok(target) => match hookable(image, target) {
            Ok(()) => {
                // SAFETY: found from the status-morph avatar and its Location, the detour forwards all five arguments.
                match unsafe { Hook::install(target, color_sighted_detour as *const () as usize, &COLOR_SIGHTED_TRAMP) }
                {
                    Ok(h) => {
                        std::mem::forget(h);
                        format!(
                            "ColorSighted: hooked status_morph_geometry at {:#x}",
                            target - image.base
                        )
                    }
                    Err(e) => format!("ColorSighted: hook failed: {e}"),
                }
            }
            Err(refusal) => refusal,
        },
        Err(e) => format!("ColorSighted: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mobile_shape_preserves_typing_and_respects_color_sighted() {
        let mut settings = BTreeMap::new();
        assert_eq!(status_shape(1, 1, 0, &settings), (1, 1));
        settings.insert("plugins.PlatformIndicators.enabled".into(), Value::Bool(true));
        for status in [1, 2, 3, 4] {
            assert_eq!(status_shape(status, 1, 0, &settings), (0, 1));
            assert_eq!(status_shape(status, 0, 0, &settings), (status, 0));
            assert_eq!(status_shape(status, 1, 1, &settings), (status, 1));
        }
        assert_eq!(status_shape(255, 1, 0, &settings), (255, 1));
        settings.insert(
            "plugins.PlatformIndicators.colorMobileIndicator".into(),
            Value::Bool(false),
        );
        assert_eq!(status_shape(2, 1, 0, &settings), (2, 1));
        settings.insert(
            "plugins.PlatformIndicators.colorMobileIndicator".into(),
            Value::Bool(true),
        );
        settings.insert("plugins.ColorSighted.enabled".into(), Value::Bool(true));
        assert_eq!(status_shape(2, 1, 0, &settings), (0, 0));
        assert_eq!(status_shape(0, 1, 0, &settings), (0, 1));
    }

    #[test]
    fn locates_the_x86_sites() {
        use crate::utils::pins::{Address, Pins};
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            if image.arm64 {
                continue;
            }
            let at = |address: usize| Address(address - image.base);
            let mut pins = Pins::open(&image, "color_sighted");
            pins.pin("status_morph_geometry", locate_color_sighted(&image).ok().map(at));
        }
    }

    #[test]
    fn locates_the_arm64_hooks() {
        let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_MACHO") else {
            return;
        };
        let color_sighted = locate_color_sighted(&image).expect("ColorSighted");
        assert!(color_sighted > image.base);
    }
}
