use std::sync::atomic::{AtomicUsize, Ordering};

use crate::api::settings_model;
use crate::utils::hook::Hook;
use crate::utils::image::{Callees, Image};

const SHORTCODES: &[u8] = b"expressions/src/composer_shortcodes.rs";
const AUTOCOMPLETE: &[u8] = b"expressions/src/autocomplete.rs";
const GATE: &[u8] = b"ROLE_SUBSCRIPTIONS_ENABLED";

const NEEDS_NITRO: u8 = 2;
const USABLE: usize = 0xff;

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

type Check = unsafe extern "C-unwind" fn(usize, usize, usize, usize, usize) -> usize;

unsafe extern "C-unwind" fn check(a0: usize, a1: usize, a2: usize, a3: usize, a4: usize) -> usize {
    // SAFETY: the trampoline is published before the detour runs, arguments pass through unchanged.
    let result = unsafe {
        let original: Check = std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire));
        original(a0, a1, a2, a3, a4)
    };
    std::panic::catch_unwind(|| availability(result)).unwrap_or(result)
}

fn availability(result: usize) -> usize {
    if result as u8 != NEEDS_NITRO
        || !settings_model::get_or("plugins.FakeNitro.enabled", false)
        || !settings_model::get_or("plugins.FakeNitro.enableEmojiBypass", true)
    {
        return result;
    }
    (result & !0xff) | USABLE
}

fn called_from(image: &Image, file: &[u8]) -> Vec<usize> {
    let mut called: Vec<usize> = image
        .functions_in_file(file)
        .into_iter()
        .flat_map(|(start, _)| image.callees(start, Callees::DIRECT))
        .collect();
    called.sort_unstable();
    called.dedup();
    called
}

pub fn locate(image: &Image) -> Result<usize, String> {
    let gates: Vec<usize> = image
        .find(GATE)
        .into_iter()
        .flat_map(|text| image.lea_refs(text))
        .filter_map(|site| image.function_start(site))
        .collect();
    let autocomplete = called_from(image, AUTOCOMPLETE);
    let found: Vec<usize> = called_from(image, SHORTCODES)
        .into_iter()
        .filter(|at| autocomplete.binary_search(at).is_ok())
        .filter(|&at| {
            image
                .callees(at, Callees::DIRECT)
                .iter()
                .any(|callee| gates.contains(callee))
        })
        .collect();
    let [check] = found[..] else {
        return Err(format!("emoji availability check: {} candidates", found.len()));
    };
    crate::utils::arguments::forwards(image, check, 5).map_err(|e| e.describe("emoji availability check"))?;
    Ok(check)
}

pub fn install(image: &Image) -> String {
    let target = match locate(image) {
        Ok(target) => target,
        Err(error) => return format!("FakeNitroEmoji: {error}"),
    };
    // SAFETY: locate checked the five arguments forwarded by the detour.
    match unsafe { Hook::install(target, check as *const () as usize, &TRAMPOLINE) } {
        Ok(hook) => {
            std::mem::forget(hook);
            format!(
                "FakeNitroEmoji: hooked the availability check at {:#x}",
                target - image.base
            )
        }
        Err(error) => format!("FakeNitroEmoji: hook failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_nitro_requirement_changes_while_emoji_links_are_enabled() {
        use crate::api::settings_model::tests::{LOCK, swap_store};
        use serde_json::Value;

        let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut previous = Default::default();
        swap_store(&mut previous);
        assert_eq!(availability(2), 2);
        let enabled = ("plugins.FakeNitro.enabled".to_owned(), Value::Bool(true));
        swap_store(&mut [enabled.clone()].into());
        assert_eq!(availability(0x102), 0x1ff);
        for status in [0, 1, 3, 4, 5, 0xff] {
            assert_eq!(availability(status), status);
        }
        let disabled = ("plugins.FakeNitro.enableEmojiBypass".to_owned(), Value::Bool(false));
        swap_store(&mut [enabled, disabled].into());
        assert_eq!(availability(2), 2);
        swap_store(&mut previous);
    }

    #[test]
    fn locates_the_check() {
        use crate::utils::pins::{Address, Pins};
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            return;
        };
        let found = locate(&image).unwrap();
        let mut pins = Pins::open(&image, "fake_nitro_emoji");
        pins.pin("check", Address(found - image.base));
    }
}
