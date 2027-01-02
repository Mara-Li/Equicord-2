use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{BASICS, CONTROLS, Gpui, IMAGE_APP, RasterArg, SharedString, Style};
use crate::components::plugin_modal::parse_color;
use crate::utils::hook::Hook;
use crate::utils::intern::Interner;

static LABELS: Interner = Interner::new("menu labels", 4096, 1 << 20);
static DECORATIONS: Mutex<BTreeMap<usize, Decoration>> = Mutex::new(BTreeMap::new());
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Decoration {
    Color([f32; 4]),
    Image(&'static str, &'static str),
}

fn decoration(bytes: &[u8]) -> Option<Decoration> {
    DECORATIONS.lock().ok()?.get(&(bytes.as_ptr() as usize)).copied()
}

fn colored(text: &str, meta: &serde_json::Value) -> Option<SharedString> {
    let name = meta["color"].as_str()?;
    if matches!(name, "" | "default" | "danger") || meta["danger"] == true {
        return None;
    }
    let color = parse_color(Some(name), [f32::NAN; 4]);
    if !color[0].is_finite() {
        return None;
    }
    let key = LABELS.get(&format!("{name}:{text}")).ok()?;
    let label = &key[name.len() + 1..];
    DECORATIONS
        .lock()
        .ok()?
        .insert(label.as_ptr() as usize, Decoration::Color(color));
    Some(SharedString::new(label))
}

pub(crate) fn decorated(text: &str, meta: &serde_json::Value) -> Option<SharedString> {
    let (url, skip) = if let Some(id) = meta["emojiId"]
        .as_str()
        .and_then(|id| id.parse::<std::num::NonZeroU64>().ok())
        && let Some((name, _)) = text.strip_prefix(':').and_then(|s| s.split_once(':'))
        && !name.is_empty()
    {
        (
            format!("https://cdn.discordapp.com/emojis/{id}.webp?size=64"),
            name.len() + 2,
        )
    } else if let Some(url) = meta["icon"].as_str()
        && let Some(host) = url
            .strip_prefix("https://icons.duckduckgo.com/ip3/")
            .and_then(|s| s.strip_suffix(".ico"))
        && matches!(
            host,
            "lens.google.com"
                | "yandex.com"
                | "saucenao.com"
                | "iqdb.org"
                | "www.bing.com"
                | "www.tineye.com"
                | "imgops.com"
        )
    {
        (url.to_owned(), 0)
    } else {
        return colored(text, meta);
    };
    let key = LABELS.get(&format!("{url}:{text}")).ok()?;
    let label = &key[url.len() + 1..];
    let suffix = if skip == 0 { label } else { label[skip..].trim_start() };
    DECORATIONS
        .lock()
        .ok()?
        .insert(label.as_ptr() as usize, Decoration::Image(&key[..url.len()], suffix));
    Some(SharedString::new(label))
}

pub(crate) fn label(text: &str, meta: &serde_json::Value) -> SharedString {
    decorated(text, meta).unwrap_or_else(|| SharedString::owned(text))
}

pub(super) fn install(target: usize) -> Result<(), String> {
    if ORIGINAL.load(Ordering::Acquire) != 0 {
        return Ok(());
    }
    let hook = unsafe { Hook::install(target, entry as *const () as usize, &ORIGINAL) }?;
    std::mem::forget(hook);
    Ok(())
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn entry() {
    core::arch::naked_asm!("mov x2, x8", "b {}", sym add);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe extern "C-unwind" fn entry(out: usize, div: usize, text: usize) -> usize {
    unsafe { add(div, text, out) }
}

#[cfg(target_arch = "aarch64")]
type ResultWords = crate::utils::arm64::Pair;
#[cfg(not(target_arch = "aarch64"))]
type ResultWords = usize;

unsafe extern "C-unwind" fn add(div: usize, text: usize, out: usize) -> ResultWords {
    let mut original = ORIGINAL.load(Ordering::Acquire);
    let mut row = None;
    if unsafe { (text as *const u8).read() } == crate::api::STATIC_TAG
        && let Some(controls) = CONTROLS.get()
        && let Some(basics) = BASICS.get()
        && let Ok(bytes) = unsafe { SharedString::bytes_at(text as *const u8, 4096) }
        && let Some(item) = decoration(bytes)
    {
        match item {
            Decoration::Color(color) => {
                let style_mut: extern "C" fn(usize) -> *mut u8 = unsafe { std::mem::transmute(basics.style_mut) };
                let style = Style {
                    ptr: style_mut(div),
                    layout: &controls.builders.layout,
                };
                style.put(style.layout.text_color, 1u32);
                style.put(style.layout.text_color + 4, color);
            }
            Decoration::Image(url, suffix) => {
                if let Ok(raster) = &controls.builders.raster
                    && (raster.last != RasterArg::App || IMAGE_APP.get() != 0)
                    && let Some((asset, _)) = crate::plugin_api::notifications::loaded_image(url)
                {
                    let image = Gpui.image(asset, 16.0);
                    row = Some(if suffix.is_empty() {
                        image
                    } else {
                        let line = Gpui.gap(Gpui.flex(Gpui.div()), 6.0);
                        Gpui.text_child(Gpui.child(line, image), SharedString::new(suffix))
                    });
                    original = basics.div_child;
                }
            }
        }
    }
    let replacement;
    let child = if let Some(child) = row.as_mut() {
        std::ptr::from_mut(child) as usize
    } else {
        replacement = unsafe { crate::plugins::more_commands::label(text as *const u8) };
        replacement
            .as_ref()
            .map_or(text, |label| std::ptr::from_ref(label) as usize)
    };
    // SAFETY: both builders move the Div and their matching child into the same return buffer.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        crate::utils::arm64::call_sret(original, out as *mut u8, [div, child, 0, 0, 0, 0, 0, 0])
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let call: extern "C-unwind" fn(usize, usize, usize) -> usize = unsafe { std::mem::transmute(original) };
        call(out, div, child)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label_bytes(value: &SharedString) -> &[u8] {
        // SAFETY: the returned slice borrows the live label, including its inline storage.
        unsafe { SharedString::bytes_at(std::ptr::from_ref(value).cast(), 256) }.unwrap()
    }

    #[test]
    fn emoji_labels_keep_their_fallback_and_separate_identical_names() {
        let mut keys = Vec::new();
        for (id, text) in [("42", ":wave: Lunch"), ("43", ":wave: Lunch"), ("42", ":wave:")] {
            let value = label(text, &serde_json::json!({"emojiId":id}));
            let bytes = label_bytes(&value);
            assert_eq!(bytes, text.as_bytes());
            let suffix = text.trim_start_matches(":wave:").trim_start();
            let Some(Decoration::Image(url, label)) = decoration(bytes) else {
                panic!()
            };
            assert_eq!(url, format!("https://cdn.discordapp.com/emojis/{id}.webp?size=64"));
            assert_eq!(label, suffix);
            keys.push(bytes.as_ptr());
        }
        assert_ne!(keys[0], keys[1]);
        for id in ["0", "url", "42/../other", "18446744073709551616"] {
            let value = label(":wave:", &serde_json::json!({"emojiId":id}));
            let bytes = label_bytes(&value);
            assert_eq!(decoration(bytes), None);
        }
    }

    #[test]
    fn engine_icons_only_use_known_favicons_and_keep_plain_labels() {
        let url = "https://icons.duckduckgo.com/ip3/iqdb.org.ico";
        let title = label("IQDB", &serde_json::json!({"icon": url}));
        let bytes = label_bytes(&title);
        assert_eq!(bytes, b"IQDB");
        assert_eq!(decoration(bytes), Some(Decoration::Image(url, "IQDB")));
        for icon in [
            "icons/GoogleNeutral.svg",
            "https://example.org/ip3/iqdb.org.ico",
            "https://icons.duckduckgo.com/ip3/other.test.ico",
            "https://icons.duckduckgo.com/ip3/iqdb.org.ico?image=other",
        ] {
            let title = label("IQDB", &serde_json::json!({"icon": icon}));
            assert_eq!(decoration(label_bytes(&title)), None);
        }
    }

    #[test]
    fn same_text_keeps_independent_menu_colors() {
        let mut keys = Vec::new();
        for name in ["brand", "#00ff00", "default"] {
            let value = label("Open", &serde_json::json!({"color": name}));
            let bytes = label_bytes(&value);
            assert_eq!(bytes, b"Open");
            keys.push(decoration(bytes));
        }
        assert!(keys[0].is_some() && keys[1].is_some());
        assert_ne!(keys[0], keys[1]);
        assert_eq!(keys[2], None);
    }
}
