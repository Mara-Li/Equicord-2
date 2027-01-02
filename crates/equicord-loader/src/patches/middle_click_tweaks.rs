use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::time::Instant;

use super::locate::functions_referencing;
#[cfg(any(test, target_arch = "x86_64"))]
use super::locate::x86_entry;
use crate::api::settings_model;
use crate::utils::hook::Hook;
use crate::utils::image::Image;

#[cfg(target_arch = "aarch64")]
static MAC_OPEN_URL_TRAMP: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "aarch64")]
static PLATFORM_OPEN_URL_TRAMP: AtomicUsize = AtomicUsize::new(0);
static DISPATCH_EVENT_TRAMP: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_arch = "x86_64")]
static OPEN_URL_TRAMP: AtomicUsize = AtomicUsize::new(0);
static HELD_BUTTONS: AtomicU8 = AtomicU8::new(0);

const MOUSE_DOWN: u32 = 10;
const MOUSE_UP: u32 = 11;
const MOUSE_MOVE: u32 = 13;
#[cfg(target_arch = "x86_64")]
const SCROLL_WHEEL: u32 = 15;
const BUTTON: usize = 0x18;
const RIGHT: u8 = 3;
#[cfg(target_arch = "x86_64")]
const MIDDLE: u8 = 4;
#[cfg(all(windows, target_arch = "x86_64"))]
const LEFT: u8 = 2;
const KEY_DOWN: u32 = 7;
const KEY_UP: u32 = 8;
const MODIFIERS_CHANGED: u32 = 9;

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenUrl {
    Target(usize),
    Platform(usize),
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub struct MiddleClickTweaksTargets {
    pub mac_open_url: usize,
    pub platform_open_url: usize,
}

#[cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]
pub fn locate_middle_click_tweaks(image: &Image) -> Result<MiddleClickTweaksTargets, String> {
    let shims = functions_referencing(image, b"openURL:\0");
    if shims.len() != 1 {
        return Err(format!(
            "NSWorkspace::openURL: shim not unique ({} matches)",
            shims.len()
        ));
    }
    let shim = *shims.iter().next().unwrap();
    let mut callers: Vec<usize> = image
        .call_refs(shim)
        .into_iter()
        .filter_map(|site| image.function_start(site))
        .collect();
    callers.sort_unstable();
    callers.dedup();
    // 2.0.101700 renamed the crate to gpui_platform_macos.
    let mut gpui_refs = functions_referencing(image, b"gpui_macos::platform");
    gpui_refs.extend(functions_referencing(image, b"gpui_platform_macos::platform"));
    let plat_refs = functions_referencing(image, b"NSWorkspace found no application to open it");
    let mut mac_hits: Vec<usize> = callers.iter().copied().filter(|f| gpui_refs.contains(f)).collect();
    // 2.0.101828 added a second gpui caller of openURL:, only open_url builds its NSURL with URLWithString:.
    if mac_hits.len() > 1 {
        let parse = functions_referencing(image, b"URLWithString:\0");
        mac_hits.retain(|&function| {
            image
                .function_bounds(function)
                .is_some_and(|(start, end)| image.calls_in(start, end).iter().any(|(_, to)| parse.contains(to)))
        });
    }
    let plat_hits: Vec<usize> = callers.iter().copied().filter(|f| plat_refs.contains(f)).collect();
    let [mac_open_url] = mac_hits[..] else {
        return Err(format!("MacPlatform::open_url not unique ({} matches)", mac_hits.len()));
    };
    let [platform_open_url] = plat_hits[..] else {
        return Err(format!(
            "discord_desktop_platform::open_url not unique ({} matches)",
            plat_hits.len()
        ));
    };
    Ok(MiddleClickTweaksTargets {
        mac_open_url,
        platform_open_url,
    })
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) fn locate_dispatch_event(image: &Image) -> Result<usize, String> {
    let names = |table: usize, relative: bool| {
        [(1, &b"key_up"[..]), (2, &b"modifiers_changed"[..])]
            .into_iter()
            .all(|(at, name)| {
                let entry = if relative {
                    image
                        .try_read_i32(table + at * size_of::<i32>())
                        .map(|offset| table.wrapping_add_signed(offset as isize))
                } else {
                    image.read_uint(table + at * size_of::<usize>(), size_of::<usize>())
                };
                entry.and_then(|entry| image.read(entry, name.len())) == Some(name)
            })
    };
    let key_down = image.find(b"key_down");
    let mut tables: Vec<usize> = key_down
        .iter()
        .flat_map(|&name| image.pointer_refs(name))
        .filter(|&table| names(table, false))
        .collect();
    if tables.is_empty() {
        tables = key_down
            .iter()
            .flat_map(|&name| image.relative_refs(name))
            .filter(|&table| names(table, true))
            .collect();
    }
    let mut found: Vec<usize> = tables
        .into_iter()
        .flat_map(|table| image.lea_refs(table))
        .filter_map(|site| image.function_start(site))
        .collect();
    found.sort_unstable();
    found.dedup();
    let [dispatch_event] = found[..] else {
        return Err(format!("Window::dispatch_event not unique ({} matches)", found.len()));
    };
    Ok(dispatch_event)
}

#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
pub(crate) fn locate_open_url(image: &Image) -> Result<OpenUrl, String> {
    if image.read(image.base, 2) == Some(&b"MZ"[..]) {
        let reveal = functions_referencing(image, b"Opening target parent folder");
        let mut found: Vec<usize> = image
            .find(b"Unable to open target: ")
            .into_iter()
            .flat_map(|at| [at, at - 1])
            .flat_map(|at| image.lea_refs(at))
            .filter_map(|site| image.function_start(site))
            .filter(|function| !reveal.contains(function))
            .collect();
        found.sort_unstable();
        found.dedup();
        // 2.0.101700 split the url opener from the file opener, both log the same failure.
        if found.len() > 1 {
            let urls: Vec<usize> = image
                .find(b"Opening url: ")
                .into_iter()
                .flat_map(|at| image.lea_refs(at - 1))
                .filter_map(|site| image.function_start(site))
                .collect();
            found.retain(|function| urls.contains(function));
        }
        let [open_target] = found[..] else {
            return Err(format!("open_target not unique ({} matches)", found.len()));
        };
        return Ok(OpenUrl::Target(open_target));
    }
    let open_uri: Vec<usize> = image
        .functions_at_column(b"linux/platform.rs", 47)
        .into_iter()
        .map(|(start, _)| start)
        .collect();
    let wayland = image.functions_at_column(b"wayland/client.rs", 41);
    let found: Vec<usize> = image
        .functions_at_column(b"x11/client.rs", 23)
        .into_iter()
        .filter(|function| wayland.contains(function))
        .filter(|&(start, end)| image.calls_in(start, end).iter().any(|(_, to)| open_uri.contains(to)))
        .map(|(start, _)| start)
        .collect();
    let [open_url] = found[..] else {
        return Err(format!("LinuxPlatform::open_url not unique ({} matches)", found.len()));
    };
    Ok(OpenUrl::Platform(open_url))
}

#[cfg(target_arch = "x86_64")]
fn entries(image: &Image) -> Result<(usize, OpenUrl), String> {
    let mut dispatch_event = locate_dispatch_event(image)?;
    // The toolbox checked the entry before it hooked it, now it starts with our own jump.
    if DISPATCH_EVENT_TRAMP.load(Ordering::Acquire) == 0 {
        dispatch_event = x86_entry(image, dispatch_event, 3)?;
    }
    let open_url = match locate_open_url(image)? {
        OpenUrl::Target(target) => OpenUrl::Target(x86_entry(image, target, 1)?),
        OpenUrl::Platform(target) => OpenUrl::Platform(x86_entry(image, target, 3)?),
    };
    Ok((dispatch_event, open_url))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MouseRelease {
    pub position: [f32; 2],
    pub modifiers: [u8; 4],
}

thread_local! {
    pub(crate) static MOUSE_RELEASE: Cell<Option<MouseRelease>> = const { Cell::new(None) };
    static MIDDLE_DISPATCH: Cell<bool> = const { Cell::new(false) };
    static LAST_MIDDLE_UP: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(super) struct MouseDispatch(bool);

impl MouseDispatch {
    pub(super) fn new(middle: bool, released: bool) -> Self {
        if middle && released {
            LAST_MIDDLE_UP.set(Some(Instant::now()));
        }
        Self(MIDDLE_DISPATCH.replace(middle))
    }
}

impl Drop for MouseDispatch {
    fn drop(&mut self) {
        MIDDLE_DISPATCH.set(self.0);
    }
}

fn is_media_url(url: &str, message: u64) -> bool {
    use serde_json::Value;

    if let Some(channel) = crate::plugin_api::message_decorations::rendered_channel(message)
        && let Some(json) = crate::api::state::cached_message_json(&channel.to_string(), &message.to_string())
        && let Ok(row) = serde_json::from_str::<Value>(&json)
    {
        let matches = |item: &Value| item["url"] == url || item["proxy_url"] == url;
        if let Some(mime) = row["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|item| matches(item))
            .and_then(|item| item["content_type"].as_str())
        {
            return mime.starts_with("image/") || mime.starts_with("video/");
        }
        for embed in row["embeds"].as_array().into_iter().flatten() {
            if ["image", "video", "thumbnail"]
                .iter()
                .any(|&field| matches(&embed[field]))
            {
                return true;
            }
            if matches(embed)
                && let Some(kind) = embed["type"].as_str()
            {
                return matches!(kind, "image" | "video" | "gifv");
            }
        }
    }
    let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".bmp", ".svg", ".mp4", ".webm", ".mov", ".m4v",
    ]
    .iter()
    .any(|ext| path.ends_with(ext))
}

fn paste_threshold() -> u64 {
    settings_model::value("plugins.MiddleClickTweaks.pasteThreshold")
        .and_then(|v| v.as_f64())
        .map(|n| n.round().max(1.0) as u64)
        .unwrap_or(100)
}

fn blocks_paste(scope: &str, outside_input: bool, elapsed: u64, threshold: u64) -> bool {
    elapsed < threshold && (scope == "always" || (scope == "focus" && outside_input))
}

pub(crate) fn should_block_paste(outside_input: bool) -> bool {
    if !settings_model::get_or("plugins.MiddleClickTweaks.enabled", false) {
        return false;
    }
    let Some(last) = LAST_MIDDLE_UP.get() else {
        return false;
    };
    let scope = settings_model::value("plugins.MiddleClickTweaks.pasteScope");
    blocks_paste(
        scope.as_ref().and_then(|v| v.as_str()).unwrap_or("always"),
        outside_input,
        last.elapsed().as_millis() as u64,
        paste_threshold(),
    )
}

fn should_block_url(url_ptr: *const u8, url_len: usize) -> bool {
    if !MIDDLE_DISPATCH.get() || !settings_model::get_or("plugins.MiddleClickTweaks.enabled", false) {
        return false;
    }
    if url_ptr.is_null() || url_len == 0 || url_len > 16_384 {
        return false;
    }
    let Ok(url) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(url_ptr, url_len) }) else {
        return false;
    };
    if url == "#" {
        return false;
    }
    let scope = settings_model::value("plugins.MiddleClickTweaks.openScope")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "none".to_owned());
    match scope.as_str() {
        "both" => true,
        "media" | "links" => {
            let message = crate::plugin_api::message_decorations::hovered_message_id();
            is_media_url(url, message) == (scope == "media")
        }
        _ => false,
    }
}

#[cfg(target_arch = "aarch64")]
extern "C" fn mac_open_url_detour(platform: *const c_void, url_ptr: *const u8, url_len: usize) {
    if should_block_url(url_ptr, url_len) {
        return;
    }
    let orig = MAC_OPEN_URL_TRAMP.load(Ordering::Acquire);
    let f: extern "C" fn(*const c_void, *const u8, usize) = unsafe { std::mem::transmute(orig) };
    f(platform, url_ptr, url_len);
}

#[cfg(target_arch = "aarch64")]
extern "C" fn platform_open_url_detour(this: *const c_void, url_ptr: *const u8, url_len: usize) -> *mut c_void {
    if should_block_url(url_ptr, url_len) {
        return std::ptr::null_mut();
    }
    let orig = PLATFORM_OPEN_URL_TRAMP.load(Ordering::Acquire);
    let f: extern "C" fn(*const c_void, *const u8, usize) -> *mut c_void = unsafe { std::mem::transmute(orig) };
    f(this, url_ptr, url_len)
}

#[cfg(target_arch = "aarch64")]
pub fn install(image: &Image) -> String {
    match locate_middle_click_tweaks(image) {
        Ok(targets) => {
            let ha = unsafe {
                Hook::install(
                    targets.mac_open_url,
                    mac_open_url_detour as *const () as usize,
                    &MAC_OPEN_URL_TRAMP,
                )
            };
            let hb = unsafe {
                Hook::install(
                    targets.platform_open_url,
                    platform_open_url_detour as *const () as usize,
                    &PLATFORM_OPEN_URL_TRAMP,
                )
            };
            match (ha, hb) {
                (Ok(ha), Ok(hb)) => {
                    std::mem::forget(ha);
                    std::mem::forget(hb);
                    format!(
                        "MiddleClickTweaks: hooked open_url at {:#x} and {:#x}",
                        targets.mac_open_url - image.base,
                        targets.platform_open_url - image.base,
                    )
                }
                (ra, rb) => format!(
                    "MiddleClickTweaks: hook failed (mac={:?}, plat={:?})",
                    ra.err(),
                    rb.err()
                ),
            }
        }
        Err(e) => format!("MiddleClickTweaks: {e}"),
    }
}

static TEXT_FOCUS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

#[cfg(any(test, target_arch = "x86_64"))]
fn text_focus_offset(image: &Image) -> Result<usize, String> {
    use iced_x86::{Mnemonic, OpKind, Register};

    let roots = functions_referencing(image, b"window root");
    let [root] = roots
        .into_iter()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "window root not unique")?;
    let draw = image
        .only_caller(root)
        .and_then(|site| image.function_start(site))
        .ok_or("Window::draw not unique")?;
    let (_, code) = super::locate::x86_body(image, draw).ok_or("Window::draw missing")?;
    let mut offsets = code.windows(11).filter_map(|ops| {
        let [old, index, new, rest @ ..] = ops else { return None };
        let offset = u16::try_from(old.memory_displacement64()).ok()? as u64;
        let window = old.memory_base();
        if matches!(window, Register::None | Register::RIP | Register::RSP | Register::RBP)
            || ![old, index, new].iter().all(|op| {
                op.mnemonic() == Mnemonic::Mov
                    && op.memory_base() == window
                    && op.memory_index() == Register::None
                    && op.memory_size().size() == 4
            })
            || old.op1_kind() != OpKind::Memory
            || index.op1_kind() != OpKind::Memory
            || index.memory_displacement64() != offset + 4
            || new.op0_kind() != OpKind::Memory
            || new.memory_displacement64() != offset
        {
            return None;
        }
        let rest = match rest {
            [reload, tail @ ..] if reload.mnemonic() == Mnemonic::Mov && reload.memory_base() == Register::RSP => tail,
            _ => rest,
        };
        let [store, before, had, after, has, changed, branch, ..] = rest else {
            return None;
        };
        (store.mnemonic() == Mnemonic::Mov
            && store.op0_kind() == OpKind::Memory
            && store.memory_base() == window
            && store.memory_index() == Register::None
            && store.memory_size().size() == 4
            && store.memory_displacement64() == offset + 4
            && before.mnemonic() == Mnemonic::Test
            && before.op0_register() == old.op0_register()
            && before.op1_register() == old.op0_register()
            && after.mnemonic() == Mnemonic::Test
            && after.op0_register() == new.op1_register()
            && after.op1_register() == new.op1_register()
            && had.mnemonic() == Mnemonic::Setne
            && has.mnemonic() == Mnemonic::Setne
            && changed.mnemonic() == Mnemonic::Xor
            && changed.op0_register() == has.op0_register()
            && changed.op1_register() == had.op0_register()
            && branch.mnemonic() == Mnemonic::Je)
            .then_some(offset as usize)
    });
    let offset = offsets.next().ok_or("focused text input missing")?;
    if offsets.next().is_some() {
        return Err("focused text input not unique".into());
    }
    Ok(offset)
}

type DispatchEvent = extern "Rust" fn(*mut c_void, *const u8, *mut c_void) -> (bool, bool);

extern "Rust" fn dispatch_event_detour<const PASSIVE: bool>(
    window: *mut c_void,
    event: *const u8,
    cx: *mut c_void,
) -> (bool, bool) {
    // SAFETY: set before the entry is patched.
    let original: DispatchEvent = unsafe { std::mem::transmute(DISPATCH_EVENT_TRAMP.load(Ordering::Acquire)) };
    // SAFETY: the validated dispatch entry receives a PlatformInput with its discriminant at zero.
    let kind = unsafe { event.cast::<u32>().read() };
    struct Restore(Option<MouseRelease>);
    impl Drop for Restore {
        fn drop(&mut self) {
            MOUSE_RELEASE.set(self.0);
        }
    }
    // SAFETY: mouse_up carries the position at 0x08 and the four modifiers just after the button.
    let release = (kind == MOUSE_UP).then(|| unsafe {
        MouseRelease {
            position: event.add(0x08).cast::<[f32; 2]>().read_unaligned(),
            modifiers: event.add(BUTTON + 1).cast::<[u8; 4]>().read_unaligned(),
        }
    });
    let _restore = Restore(MOUSE_RELEASE.replace(release));
    if matches!(kind, MOUSE_DOWN | MOUSE_UP | MOUSE_MOVE) {
        let at = if kind == MOUSE_MOVE { 0x04 } else { 0x08 };
        // SAFETY: a mouse_move keeps its window position in logical pixels at 0x04, a mouse_down or mouse_up at 0x08 and
        // its button at BUTTON.
        let (position, released) = unsafe {
            (
                event.add(at).cast::<[f32; 2]>().read_unaligned(),
                kind == MOUSE_UP && event.add(BUTTON).read() == RIGHT,
            )
        };
        crate::plugin_api::badges::full_profile::mouse_input(position, released);
    }
    let dispatch = || {
        let result = original(window, event, cx);
        // SAFETY: dispatch still owns the live Window and App after the event returns.
        unsafe {
            super::instant_screenshare::dispatch(window, cx);
            super::open_channel::dispatch_favorites(window, cx);
        }
        result
    };
    if PASSIVE && !matches!(kind, MOUSE_DOWN | MOUSE_UP) {
        let name = match kind {
            KEY_DOWN => "equicord:keydown",
            KEY_UP => "equicord:keyup",
            _ => return dispatch(),
        };
        if !crate::api::gateway::has_after(name) {
            return dispatch();
        }
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    let toolbox = crate::plugins::equicord_toolbox::PLUGIN.enabled();
    #[cfg(all(windows, target_arch = "x86_64"))]
    let surface_focus = crate::components::gpui::tracks_surface_focus_input();
    #[cfg(all(windows, target_arch = "x86_64"))]
    if surface_focus && kind == MOUSE_DOWN {
        crate::components::gpui::note_surface_focus_input(window, false);
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if surface_focus && matches!(kind, MOUSE_DOWN | MOUSE_UP) {
        crate::components::gpui::request_surface_popup(window, false);
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if kind == KEY_DOWN && (surface_focus || toolbox) {
        // SAFETY: the validated dispatch entry receives a PlatformInput; key-down owns these String and modifier fields.
        let handled = std::panic::catch_unwind(|| unsafe {
            let key = event.add(0x10).cast::<*const u8>().read_unaligned();
            let size = event.add(0x18).cast::<usize>().read_unaligned();
            if key.is_null() || !(1..=8).contains(&size) {
                return false;
            }
            let Ok(key) = std::str::from_utf8(std::slice::from_raw_parts(key, size)) else {
                return false;
            };
            if surface_focus && matches!(key, "tab" | "left" | "right" | "up" | "down" | "enter" | "space") {
                crate::components::gpui::note_surface_focus_input(window, true);
            }
            if surface_focus && matches!(key, "enter" | "space") {
                crate::components::gpui::request_surface_popup(window, true);
            }
            if event.add(0x38).cast::<u32>().read_unaligned() != 0 {
                return false;
            }
            if key == "escape" {
                return crate::components::gpui::with_input_app(cx, || {
                    if toolbox {
                        crate::plugins::equicord_toolbox::dismiss_on_escape();
                    }
                    false
                });
            }
            toolbox
                && matches!(key, "left" | "right" | "up" | "down" | "enter")
                && crate::components::gpui::with_input_app(cx, || {
                    crate::plugins::equicord_toolbox::navigate(key, window, cx)
                })
        })
        .unwrap_or(false);
        if handled {
            return (false, true);
        }
    }
    let text_input_focused = || {
        TEXT_FOCUS.get().map(|&offset| {
            // SAFETY: Window::draw stores the focused input's FocusId here, with generation zero for None.
            unsafe { window.byte_add(offset).cast::<u32>().read_unaligned() != 0 }
        })
    };
    if matches!(kind, KEY_DOWN | KEY_UP | MODIFIERS_CHANGED) {
        use crate::api::gateway::{self, Verdict};

        // SAFETY: the validated dispatch entry receives a PlatformInput. Key events keep the key String at 0x08,
        // key_char Option<String> at 0x20, modifiers at 0x38 and is_held at 0x40, modifiers_changed its modifiers at 0x04.
        let prevented = std::panic::catch_unwind(|| unsafe {
            let held = |at: usize| {
                let flags = event.add(at).cast::<[u8; 4]>().read_unaligned();
                serde_json::json!({ "ctrl": flags[0] != 0, "alt": flags[1] != 0, "shift": flags[2] != 0, "meta": flags[3] != 0 })
            };
            if kind == MODIFIERS_CHANGED {
                let modifiers = held(0x04);
                #[cfg(windows)]
                let modifiers = {
                    use crate::plugin_api::extensions::key_held;
                    let mut data = modifiers;
                    for (name, left) in [("ctrl", 0xa2), ("alt", 0xa4), ("shift", 0xa0), ("meta", 0x5b)] {
                        if data[name] == true && key_held(left + 1) && !key_held(left) {
                            data["right"][name] = true.into();
                        }
                    }
                    data
                };
                #[cfg(target_os = "macos")]
                let modifiers = {
                    let mut data = modifiers;
                    appkit_key_code(&mut data, super::macos_appkit::KEY_CODE.get());
                    data
                };
                gateway::emit("equicord:modifiers", &modifiers.to_string());
                return false;
            }
            let text = |at: usize| {
                let capacity = event.add(at).cast::<usize>().read_unaligned();
                if capacity > isize::MAX as usize {
                    return None;
                }
                let pointer = event.add(at + 8).cast::<*const u8>().read_unaligned();
                let size = event.add(at + 16).cast::<usize>().read_unaligned();
                if pointer.is_null() || size > capacity || !(1..=32).contains(&size) {
                    return None;
                }
                std::str::from_utf8(std::slice::from_raw_parts(pointer, size)).ok()
            };
            let Some(key) = text(0x08) else { return false };
            let mut data = held(0x38);
            data["textInputFocused"] = text_input_focused().into();
            data["key"] = key.into();
            data["keyChar"] = text(0x20).into();
            #[cfg(target_os = "macos")]
            appkit_key_code(&mut data, super::macos_appkit::KEY_CODE.get());
            if kind == KEY_UP {
                gateway::emit("equicord:keyup", &data.to_string());
                return false;
            }
            let paste = !PASSIVE
                && data["alt"] == false
                && data["meta"] == false
                && ((data["ctrl"] == true && key.eq_ignore_ascii_case("v"))
                    || (data["ctrl"] == false && data["shift"] == true && key.eq_ignore_ascii_case("insert")))
                && should_block_paste(data["textInputFocused"] == false);
            data["repeat"] = (event.add(0x40).read() != 0).into();
            #[cfg(windows)]
            if let Some(code) = numpad_code(key, crate::plugin_api::extensions::key_held) {
                data["code"] = code.into();
            }
            let data = data.to_string();
            if PASSIVE
                && !(key.eq_ignore_ascii_case("f1") && settings_model::get_or("plugins.NoF1.enabled", false))
            {
                gateway::emit("equicord:keydown", &data);
                return false;
            }
            let verdict = gateway::local("equicord:keydown", data.clone());
            gateway::emit("equicord:keydown", &data);
            paste || matches!(verdict, Some(Verdict::Drop))
        })
        .unwrap_or(false);
        // The key strings of a prevented event are never freed, a few bytes per press.
        if prevented {
            return (false, true);
        }
    }
    #[cfg(target_arch = "x86_64")]
    if kind == SCROLL_WHEEL && crate::api::gateway::has_after("equicord:wheel") {
        // SAFETY: a scroll PlatformInput keeps its ScrollDelta tag (0 pixels, 1 lines) at 0x04, the delta at 0x08
        // and its modifiers at 0x18. Phoenix counts scrolling up and left as positive, the DOM down and right.
        let data = unsafe {
            let delta = event.add(0x08).cast::<[f32; 2]>().read_unaligned();
            let flags = event.add(0x18).cast::<[u8; 4]>().read_unaligned();
            serde_json::json!({
                "deltaX": 0.0 - delta[0],
                "deltaY": 0.0 - delta[1],
                "deltaMode": event.add(0x04).cast::<u32>().read_unaligned(),
                "ctrl": flags[0] != 0, "alt": flags[1] != 0, "shift": flags[2] != 0, "meta": flags[3] != 0,
            })
        };
        crate::api::gateway::emit("equicord:wheel", &data.to_string());
    }
    // SAFETY: a mouse_down or mouse_up keeps its button at BUTTON.
    let mouse_button = matches!(kind, MOUSE_DOWN | MOUSE_UP).then(|| unsafe { event.add(BUTTON).read() });
    #[cfg(target_arch = "x86_64")]
    let _dispatch = (!PASSIVE).then(|| MouseDispatch::new(mouse_button == Some(MIDDLE), kind == MOUSE_UP));
    if let Some(button) = mouse_button {
        use crate::api::gateway::{self, Verdict};

        // Phoenix's buttons are back 0, forward 1, left 2, right 3, middle 4, the DOM's left 0, middle 1, right 2,
        // back 3, forward 4.
        let button = usize::from(button.min(4));
        let bit = [8, 16, 1, 2, 4][button];
        if kind == MOUSE_DOWN {
            HELD_BUTTONS.fetch_or(bit, Ordering::AcqRel);
        } else {
            let held = HELD_BUTTONS.fetch_and(!bit, Ordering::AcqRel) & !bit;
            let aux = button != 2;
            let listens = |event: &str| gateway::has_after(event) || !PASSIVE && gateway::has_before(event);
            if let Some(MouseRelease {
                position,
                modifiers: flags,
            }) = release
                && (listens("equicord:mouseup") || aux && listens("equicord:auxclick"))
            {
                // SAFETY: a mouse_up keeps its click count at 0x10.
                let data = unsafe {
                    serde_json::json!({
                        "button": ([3, 4, 0, 2, 1][button]),
                        "buttons": held,
                        "clientX": position[0],
                        "clientY": position[1],
                        "detail": event.add(0x10).cast::<usize>().read_unaligned(),
                        "ctrl": flags[0] != 0, "alt": flags[1] != 0, "shift": flags[2] != 0, "meta": flags[3] != 0,
                    })
                    .to_string()
                };
                let emit = |event: &str| {
                    let prevented = !PASSIVE && matches!(gateway::local(event, data.clone()), Some(Verdict::Drop));
                    gateway::emit(event, &data);
                    prevented
                };
                let mut prevented = emit("equicord:mouseup");
                if aux {
                    prevented |= emit("equicord:auxclick");
                }
                if prevented {
                    return (false, true);
                }
            }
        }
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if kind == MOUSE_UP && unsafe { event.add(BUTTON).read() == LEFT } {
        use crate::plugin_api::surface_classes::{SurfaceEvent, event_mask};

        if event_mask("userArea") & SurfaceEvent::Move.mask() != 0 {
            return crate::components::gpui::release_user_area_drag(window, || original(window, event, cx));
        }
    }
    dispatch()
}

#[cfg(target_arch = "x86_64")]
extern "C-unwind" fn open_target_detour(target: *const usize) -> usize {
    // SAFETY: target is the String open_target opens: capacity, pointer, length.
    let (url_ptr, url_len) = unsafe { (target.add(1).read() as *const u8, target.add(2).read()) };
    if should_block_url(url_ptr, url_len) {
        return 0;
    }
    // SAFETY: set before the entry is patched.
    let original: extern "C-unwind" fn(*const usize) -> usize =
        unsafe { std::mem::transmute(OPEN_URL_TRAMP.load(Ordering::Acquire)) };
    original(target)
}

#[cfg(target_arch = "x86_64")]
extern "C-unwind" fn open_url_detour(platform: *const c_void, url_ptr: *const u8, url_len: usize) {
    if should_block_url(url_ptr, url_len) {
        return;
    }
    // SAFETY: set before the entry is patched.
    let original: extern "C-unwind" fn(*const c_void, *const u8, usize) =
        unsafe { std::mem::transmute(OPEN_URL_TRAMP.load(Ordering::Acquire)) };
    original(platform, url_ptr, url_len);
}

#[cfg(any(windows, target_os = "macos", target_arch = "aarch64"))]
pub(crate) fn install_keyboard(image: &Image) -> String {
    #[cfg(all(windows, target_arch = "x86_64"))]
    let label = "toolbox keyboard";
    #[cfg(any(target_os = "macos", target_arch = "aarch64"))]
    let label = "keyboard";
    if DISPATCH_EVENT_TRAMP.load(Ordering::Acquire) != 0 {
        return format!("{label}: ready");
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    let entry = locate_dispatch_event(image).and_then(|at| x86_entry(image, at, 3));
    #[cfg(any(target_os = "macos", target_arch = "aarch64"))]
    let entry = passive_keyboard_entry(image);
    let target = match entry {
        Ok(at) => at,
        Err(error) => return format!("{label}: {error}"),
    };
    // SAFETY: the shared dispatch locator validates all three arguments.
    match unsafe {
        Hook::install(
            target,
            dispatch_event_detour::<{ cfg!(any(target_os = "macos", target_arch = "aarch64")) }> as *const () as usize,
            &DISPATCH_EVENT_TRAMP,
        )
    } {
        Ok(hook) => {
            std::mem::forget(hook);
            format!("{label}: ready")
        }
        Err(error) => format!("{label}: {error}"),
    }
}

#[cfg(target_arch = "x86_64")]
pub fn install(image: &Image) -> String {
    match text_focus_offset(image) {
        Ok(offset) => {
            let _ = TEXT_FOCUS.set(offset);
        }
        Err(error) => crate::log(&format!("keyboard: {error}")),
    }
    let (dispatch_event, open_url) = match entries(image) {
        Ok(found) => found,
        Err(err) => return format!("MiddleClickTweaks: {err}"),
    };
    let (open_url, open_url_detour) = match open_url {
        OpenUrl::Target(target) => (target, open_target_detour as *const () as usize),
        OpenUrl::Platform(target) => (target, open_url_detour as *const () as usize),
    };
    if DISPATCH_EVENT_TRAMP.load(Ordering::Acquire) != 0 {
        // SAFETY: the dispatch hook is already shared; the validated URL wrapper still needs its own hook.
        return match unsafe { Hook::install(open_url, open_url_detour, &OPEN_URL_TRAMP) } {
            Ok(hook) => {
                std::mem::forget(hook);
                "MiddleClickTweaks: reused input dispatch and installed URL hook".into()
            }
            Err(error) => format!("MiddleClickTweaks: {error}"),
        };
    }
    // SAFETY: dispatch_event starts Window::dispatch_event(&mut Window, PlatformInput, &mut App),
    // which returns (bool, bool) in two registers like the detour. open_url starts open_target(&String)
    // returning io::Result<()> on Windows, or LinuxPlatform::open_url(&self, &str) on Linux. None
    // reads a stack argument.
    match unsafe {
        Hook::install_all(&[
            (
                dispatch_event,
                dispatch_event_detour::<false> as *const () as usize,
                &DISPATCH_EVENT_TRAMP,
            ),
            (open_url, open_url_detour, &OPEN_URL_TRAMP),
        ])
    } {
        Ok(()) => format!(
            "MiddleClickTweaks: hooked dispatch_event at {:#x} and open_url at {:#x}",
            dispatch_event - image.base,
            open_url - image.base,
        ),
        Err((position, err)) => format!("MiddleClickTweaks: hook {position} failed: {err}"),
    }
}

#[cfg(any(test, target_os = "macos", target_arch = "aarch64"))]
fn passive_keyboard_entry(image: &Image) -> Result<usize, String> {
    use crate::utils::arm64::{self, Ins};
    use crate::utils::ops::{self, Op, Operand, Reg, Target};

    let entry = locate_dispatch_event(image)?;
    let (_, end) = image.function_bounds(entry).ok_or("missing dispatch bounds")?;
    let pe_or_elf_arm64 = image.arm64 && matches!(image.read(image.base, 2), Some(b"MZ" | b"\x7fE"));
    let args = if image.arm64 { [0, 1, 2] } else { [7, 6, 2] };
    let code = ops::code(image, entry, entry + 512);
    if !args.iter().all(|&r| {
        let bit = Reg(r).bit();
        code.iter()
            .take_while(|ins| !matches!(ins.op, Op::Call(Target::Direct(_))))
            .find(|ins| (ins.reads | ins.writes) & bit != 0)
            .is_some_and(|ins| ins.reads & bit != 0)
    }) {
        return Err("missing dispatch arguments".into());
    }
    if pe_or_elf_arm64 {
        crate::utils::arguments::forwards(image, entry, 3).map_err(|err| err.describe("dispatch_event"))?;
        if !code
            .iter()
            .take_while(|ins| !matches!(ins.op, Op::Call(_)) && ins.writes & Reg(1).bit() == 0)
            .any(|ins| matches!(ins.op, Op::Load { mem, size: 4, .. } if mem.base == Some(Reg(1)) && mem.offset == 0))
        {
            return Err("missing PlatformInput tag in second argument".into());
        }
    }
    let first = Reg(args[0]);
    for (_, target) in image.calls_in(entry, end) {
        let Some((start, stop)) = image.function_bounds(target) else {
            continue;
        };
        if start != target || stop - start > 512 {
            continue;
        }
        let body = ops::code(image, start, stop);
        let Some(tag) = body
            .iter()
            .take(6)
            .find(|ins| matches!(ins.op, Op::Load { mem, size: 4, .. } if mem.base == Some(first) && mem.offset == 0))
        else {
            continue;
        };
        let subtracts_key_down = if image.arm64 {
            let Op::Load { dst, .. } = tag.op else { continue };
            let at = tag.next() + if pe_or_elf_arm64 { 4 } else { 0 };
            matches!(
                super::locate::read_u32(image, at).map(|word| arm64::decode(word, at)),
                Some(Ins::Add { rn, imm: -7, .. }) if !pe_or_elf_arm64 || rn == dst.0
            )
        } else {
            super::locate::x86_code(image, tag.next(), tag.next() + 12)
                .iter()
                .take(2)
                .any(|ins| ins.mnemonic() == iced_x86::Mnemonic::Sub && super::locate::x86_has_immediate(ins, 7))
        };
        if !subtracts_key_down {
            continue;
        }
        for (i, ins) in body.iter().enumerate() {
            if !matches!(ins.op, Op::Add { dst, src, imm: 8 } if src == first && dst == first) {
                continue;
            }
            let Some(drop_key) =
                body[i + 1..]
                    .iter()
                    .take(if pe_or_elf_arm64 { 3 } else { 2 })
                    .find_map(|ins| match ins.op {
                        Op::Jump(Target::Direct(at)) => Some(at),
                        _ => None,
                    })
            else {
                continue;
            };
            let key = ops::code(image, drop_key, drop_key + 96);
            if key.iter().any(|ins| {
                matches!(ins.op,
                    Op::Load { mem, size: 8, .. } | Op::Compare { lhs: Operand::Mem(mem), .. } if mem.offset == 24
                )
            }) {
                return Ok(entry);
            }
        }
    }
    Err("unrecognized PlatformInput key layout".into())
}

#[cfg(any(test, target_os = "macos"))]
fn appkit_key_code(data: &mut serde_json::Value, code: Option<u16>) {
    let Some(code) = code else { return };
    if data.get("key").is_none() {
        let flag = match code {
            0x36 => "meta",
            0x3c => "shift",
            0x3d => "alt",
            0x3e => "ctrl",
            _ => return,
        };
        if data[flag] == true {
            data["right"][flag] = true.into();
        }
        return;
    }
    let name = match code {
        0x41 => "NumpadDecimal",
        0x43 => "NumpadMultiply",
        0x45 => "NumpadAdd",
        0x47 => "NumLock",
        0x4b => "NumpadDivide",
        0x4c => "NumpadEnter",
        0x4e => "NumpadSubtract",
        0x51 => "NumpadEqual",
        0x52 => "Numpad0",
        0x53 => "Numpad1",
        0x54 => "Numpad2",
        0x55 => "Numpad3",
        0x56 => "Numpad4",
        0x57 => "Numpad5",
        0x58 => "Numpad6",
        0x59 => "Numpad7",
        0x5b => "Numpad8",
        0x5c => "Numpad9",
        _ => return,
    };
    data["code"] = name.into();
}

#[cfg(windows)]
fn numpad_code(key: &str, held: impl Fn(i32) -> bool) -> Option<String> {
    let (vk, code) = match key {
        "*" => (0x6a, "Multiply"),
        "+" => (0x6b, "Add"),
        "-" => (0x6d, "Subtract"),
        "." | "," => (0x6e, "Decimal"),
        "/" => (0x6f, "Divide"),
        _ if let [digit @ b'0'..=b'9'] = key.as_bytes()
            && !held(i32::from(*digit)) =>
        {
            (0x60 + i32::from(*digit - b'0'), key)
        }
        _ => return None,
    };
    held(vk).then(|| format!("Numpad{code}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passive_dispatch_reports_mouse_releases_without_preventing_them() {
        use crate::api::gateway::{self, Owner, Verdict};
        use std::ptr::null_mut;

        extern "Rust" fn original(_: *mut c_void, event: *const u8, _: *mut c_void) -> (bool, bool) {
            let up = unsafe { event.cast::<u32>().read() } == MOUSE_UP;
            assert_eq!(
                MOUSE_RELEASE.get(),
                up.then_some(MouseRelease {
                    position: [37.5, 82.0],
                    modifiers: [0, 0, 1, 0]
                })
            );
            (true, false)
        }

        let owner = Owner::new();
        let (send, receive) = std::sync::mpsc::channel();
        let before = gateway::before(owner, "equicord:mouseup", |_, _| Verdict::Drop);
        let after = gateway::after(owner, "equicord:mouseup", move |_, data| {
            send.send(data.to_owned()).unwrap()
        });
        let previous = DISPATCH_EVENT_TRAMP.swap(original as *const () as usize, Ordering::AcqRel);
        let mut event = [0_u32; 18];
        event[2] = 37.5f32.to_bits();
        event[3] = 82f32.to_bits();
        event[4] = 1;
        let mut results = Vec::new();
        for (kind, button) in [(MOUSE_DOWN, RIGHT), (MOUSE_DOWN, 2), (MOUSE_UP, 2), (MOUSE_UP, RIGHT)] {
            event[0] = kind;
            event[6] = u32::from_ne_bytes([button, 0, 0, 1]);
            results.push(dispatch_event_detour::<true>(
                null_mut(),
                event.as_ptr().cast(),
                null_mut(),
            ));
        }
        DISPATCH_EVENT_TRAMP.store(previous, Ordering::Release);
        gateway::remove(before);
        gateway::remove(after);
        let releases: Vec<serde_json::Value> = receive
            .try_iter()
            .map(|data| serde_json::from_str(&data).unwrap())
            .collect();
        assert_eq!(results, [(true, false); 4]);
        assert_eq!(MOUSE_RELEASE.get(), None);
        assert_eq!(releases.len(), 2);
        assert_eq!(
            releases[0],
            serde_json::json!({
                "button": 0, "buttons": 2, "clientX": 37.5, "clientY": 82.0, "detail": 1,
                "ctrl": false, "alt": false, "shift": true, "meta": false
            })
        );
        assert_eq!(releases[1]["button"], 2);
        assert_eq!(releases[1]["buttons"], 0);
    }

    #[test]
    fn appkit_keyboard_distinguishes_right_modifiers_and_keypad_events() {
        use serde_json::json;
        for (left, right, flag) in [
            (0x37, 0x36, "meta"),
            (0x38, 0x3c, "shift"),
            (0x3a, 0x3d, "alt"),
            (0x3b, 0x3e, "ctrl"),
        ] {
            let mut event = json!({(flag):true});
            appkit_key_code(&mut event, Some(left));
            assert!(event.get("right").is_none());
            appkit_key_code(&mut event, Some(right));
            assert_eq!(event["right"][flag], true);
            let mut release = json!({(flag):false});
            appkit_key_code(&mut release, Some(right));
            assert!(release.get("right").is_none());
        }
        for (code, key, name) in [
            (0x52, "0", "Numpad0"),
            (0x59, "7", "Numpad7"),
            (0x5b, "8", "Numpad8"),
            (0x5c, "9", "Numpad9"),
            (0x4b, "/", "NumpadDivide"),
            (0x41, ",", "NumpadDecimal"),
        ] {
            let mut event = json!({"key":key});
            appkit_key_code(&mut event, Some(code));
            assert_eq!(event["code"], name);
        }
        for code in [None, Some(0x1a), Some(0x5a)] {
            let mut event = json!({"key":"7"});
            appkit_key_code(&mut event, code);
            assert!(event.get("code").is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn numpad_does_not_capture_top_row_digits() {
        assert_eq!(numpad_code("7", |key| key == 0x67).as_deref(), Some("Numpad7"));
        assert_eq!(numpad_code("7", |key| matches!(key, 0x37 | 0x67)), None);
        assert_eq!(numpad_code("7", |_| false), None);
        assert_eq!(numpad_code("*", |key| key == 0x6a).as_deref(), Some("NumpadMultiply"));
    }

    #[test]
    fn middle_click_uses_the_hovered_messages_media_type_before_the_extension() {
        use crate::api::state;
        use crate::plugin_api::message_decorations::remember_rendered;

        let _lock = settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let channel = 123456789012345678;
        let message = 234567890123456789;
        state::reset();
        state::ingest("MESSAGE_CREATE", &serde_json::json!({
            "channel_id": channel.to_string(), "id": message.to_string(),
            "attachments": [
                {"url":"https://cdn.example/photo", "proxy_url":"https://media.example/photo", "content_type":"image/png"},
                {"url":"https://cdn.example/file.png", "content_type":"text/plain"}
            ],
            "embeds":[
                {"type":"video","url":"https://example/video", "video":{"proxy_url":"https://media.example/movie"}},
                {"type":"link","url":"https://example/page", "thumbnail":{"url":"https://example/thumb"}}
            ]
        }).to_string());
        remember_rendered(channel, message);
        for url in [
            "https://cdn.example/photo",
            "https://media.example/photo",
            "https://example/video",
            "https://media.example/movie",
            "https://example/thumb",
        ] {
            assert!(is_media_url(url, message), "{url}");
            assert!(!is_media_url(url, message + 1));
        }
        assert!(!is_media_url("https://example/page", message));
        assert!(!is_media_url("https://cdn.example/file.png", message));
        assert!(is_media_url("https://example/other.GIF?size=32", message));
        state::reset();
    }

    #[test]
    fn middle_click_scopes_url_opens_to_dispatch_and_times_paste_from_release() {
        let _lock = settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let keys = [
            "plugins.MiddleClickTweaks.enabled",
            "plugins.MiddleClickTweaks.openScope",
            "plugins.MiddleClickTweaks.pasteScope",
            "plugins.MiddleClickTweaks.pasteThreshold",
        ];
        let previous = keys.map(settings_model::value);
        settings_model::set(keys[0], true);
        settings_model::put(keys[1], serde_json::json!("media"));
        settings_model::put(keys[2], serde_json::json!("always"));
        settings_model::put(keys[3], serde_json::json!(60000));
        let blocked = |url: &str| should_block_url(url.as_ptr(), url.len());
        let image = "https://cdn.discordapp.com/attachments/1/photo.PNG?size=512";
        LAST_MIDDLE_UP.set(None);
        {
            let _press = MouseDispatch::new(true, false);
            assert!(!should_block_paste(false));
            assert!(blocked(image));
            assert!(!blocked("https://cdn.discordapp.com/attachments/1/file.txt"));
            assert!(!blocked("https://example.org/?redirect=cdn.discordapp.com/photo.png"));
            assert!(!blocked("https://example.org/song.mp3"));
        }
        {
            let _release = MouseDispatch::new(true, true);
            assert!(should_block_paste(false));
            settings_model::put(keys[2], serde_json::json!("focus"));
            assert!(!should_block_paste(false));
            assert!(should_block_paste(true));
            {
                let _other = MouseDispatch::new(false, true);
                assert!(!blocked(image));
            }
            assert!(blocked(image));
            settings_model::put(keys[1], serde_json::json!("links"));
            assert!(blocked("https://example.org"));
            assert!(!blocked("#"));
            assert!(!blocked(image));
        }
        assert!(!blocked("https://example.org"));
        LAST_MIDDLE_UP.set(None);
        for (key, value) in keys.into_iter().zip(previous) {
            settings_model::write_quiet(key, value);
        }
    }

    #[test]
    fn middle_click_only_suppresses_paste_shortcuts_after_release() {
        use std::ptr::null_mut;

        extern "Rust" fn original(_: *mut c_void, _: *const u8, _: *mut c_void) -> (bool, bool) {
            (true, false)
        }

        let _lock = settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let keys = [
            "plugins.MiddleClickTweaks.enabled",
            "plugins.MiddleClickTweaks.pasteScope",
            "plugins.MiddleClickTweaks.pasteThreshold",
        ];
        let previous = keys.map(settings_model::value);
        settings_model::set(keys[0], true);
        settings_model::put(keys[1], serde_json::json!("always"));
        settings_model::put(keys[2], serde_json::json!(60000));
        let old = DISPATCH_EVENT_TRAMP.swap(original as *const () as usize, Ordering::AcqRel);
        let key = |key: &str, modifiers: [u8; 4]| {
            let mut event = [0usize; 9];
            event[0] = KEY_DOWN as usize;
            event[1] = key.len();
            event[2] = key.as_ptr() as usize;
            event[3] = key.len();
            event[7] = u32::from_ne_bytes(modifiers) as usize;
            dispatch_event_detour::<false>(null_mut(), event.as_ptr().cast(), null_mut()).1
        };
        LAST_MIDDLE_UP.set(None);
        let ctrl = [1, 0, 0, 0];
        let before = key("v", ctrl);
        let _release = MouseDispatch::new(true, true);
        let after = [
            key("v", ctrl),
            key("V", [1, 0, 1, 0]),
            key("insert", [0, 0, 1, 0]),
            key("v", [0; 4]),
            key("v", [1, 1, 0, 0]),
            key("c", ctrl),
        ];
        settings_model::put(keys[1], serde_json::json!("focus"));
        let unknown = key("v", ctrl);
        DISPATCH_EVENT_TRAMP.store(old, Ordering::Release);
        LAST_MIDDLE_UP.set(None);
        for (key, value) in keys.into_iter().zip(previous) {
            settings_model::write_quiet(key, value);
        }
        assert!(!before);
        assert_eq!(after, [true, true, true, false, false, false]);
        assert!(!unknown);
    }

    #[test]
    fn middle_click_paste_respects_input_focus_and_the_time_limit() {
        assert!(blocks_paste("always", false, 99, 100));
        assert!(blocks_paste("focus", true, 0, 1));
        assert!(!blocks_paste("focus", false, 0, 100));
        assert!(!blocks_paste("always", true, 100, 100));
        assert!(!blocks_paste("unknown", true, 1, 100));
    }

    #[test]
    fn locates_mac_keyboard() {
        let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_MACHO") else {
            return;
        };
        let entry = passive_keyboard_entry(&image).unwrap();
        crate::utils::pins::Pins::open(&image, "mac_keyboard").address("dispatch_event", entry);
        if image.arm64 {
            use crate::utils::arm64::{self, Ins};
            let (_, end) = image.function_bounds(entry).unwrap();
            let code = (entry..end)
                .step_by(4)
                .map(|at| arm64::decode(crate::patches::locate::read_u32(&image, at).unwrap(), at));
            let input = code
                .clone()
                .take(24)
                .find_map(|ins| match ins {
                    Ins::MovReg { rd, rm: 1 } if (19..=28).contains(&rd) => Some(rd),
                    _ => None,
                })
                .unwrap();
            for (offset, size) in [(8, 8), (16, 8), (BUTTON, 1), (BUTTON + 1, 4)] {
                assert!(
                    code.clone()
                        .any(|ins| matches!(ins, Ins::Load { rn, offset: at, size: width, .. }
                        if rn == input && at == offset as i64 && width == size)),
                    "missing mouse field at {offset}"
                );
            }
        }
    }

    #[test]
    fn locates_the_arm64_hooks() {
        let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_MACHO") else {
            return;
        };
        let mid_click = locate_middle_click_tweaks(&image).expect("MiddleClickTweaks");
        assert!(mid_click.mac_open_url > image.base && mid_click.platform_open_url > image.base);
        assert_ne!(mid_click.mac_open_url, mid_click.platform_open_url);
    }

    #[test]
    fn locates_windows_and_linux_hooks() {
        use crate::utils::pins::{Address, Pins};
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            if image.arm64 {
                let entry = passive_keyboard_entry(&image).unwrap();
                Pins::open(&image, "middle_click_tweaks").address("dispatch_event", entry);
                continue;
            }
            let at = |address: usize| Address(address - image.base);
            let mut pins = Pins::open(&image, "middle_click_tweaks");
            pins.pin(
                "text_focus_offset",
                crate::utils::pins::Offset(text_focus_offset(&image).unwrap()),
            );
            let dispatch_event = locate_dispatch_event(&image).and_then(|target| x86_entry(&image, target, 3));
            pins.pin("dispatch_event", dispatch_event.ok().map(at));
            let open_url = locate_open_url(&image).ok();
            pins.pin(
                "open_target",
                open_url.and_then(|open_url| match open_url {
                    OpenUrl::Target(target) => x86_entry(&image, target, 1).ok().map(at),
                    OpenUrl::Platform(_) => None,
                }),
            );
            pins.pin(
                "open_url",
                open_url.and_then(|open_url| match open_url {
                    OpenUrl::Target(_) => None,
                    OpenUrl::Platform(target) => x86_entry(&image, target, 3).ok().map(at),
                }),
            );
        }
    }
}
