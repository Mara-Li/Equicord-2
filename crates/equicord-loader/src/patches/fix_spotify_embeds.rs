use std::cell::RefCell;
use std::ffi::c_void;
use std::ops::ControlFlow;
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::locate::{OUTSIDE_DIRECT_AND_SLOT_CALLS, functions_referencing, x86_entry};
use crate::api::settings_model;
use crate::components::gpui;
use crate::utils::flow::{self, Value};
use crate::utils::hook::Hook;
use crate::utils::image::Image;
use crate::utils::ops::{Op, Target};

const NAVIGATION_COMPLETED_EVENT_ARGS2: [u8; 16] = [
    0x38, 0xb7, 0xf8, 0xfd, 0x1e, 0xee, 0xb2, 0x4d, 0xa3, 0x29, 0x8d, 0x7d, 0x7b, 0x74, 0xd7, 0x92,
];
const ADD_SCRIPT_SLOT_BYTES: usize = 27 * 8;
const EXEC_SCRIPT_SLOT_BYTES: usize = 29 * 8;

static ADD_DOC_SCRIPT_TRAMP: AtomicUsize = AtomicUsize::new(0);
static NAV_COMPLETED_TRAMP: AtomicUsize = AtomicUsize::new(0);
static ADD_SCRIPT_SLOT: AtomicUsize = AtomicUsize::new(0);
static EXEC_SCRIPT_SLOT: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixSpotifyEmbedsTargets {
    pub add_document_script: usize,
    pub navigation_completed: usize,
    pub add_script_slot: usize,
    pub execute_script_slot: usize,
}

fn com_vtable_slot_in_callee(image: &Image, func: usize, expected_slot: usize) -> Option<usize> {
    let (start, end) = image.function_bounds(func)?;
    let mut found = None;
    for callee in image.callees(func, OUTSIDE_DIRECT_AND_SLOT_CALLS) {
        let Some((cs, ce)) = image.function_bounds(callee) else {
            continue;
        };
        if !(0x28..=0xc0).contains(&(ce - cs)) {
            continue;
        }
        let mut slot = None;
        flow::walk::<()>(image, cs, ce, |insn, _| {
            if let Op::Load { mem, size: 8, .. } = insn.op
                && mem.accessed() == expected_slot as i64
            {
                slot = Some(expected_slot);
            }
            ControlFlow::Continue(())
        });
        if let Some(offset) = slot {
            // Confirm `func` passes its third argument (`&ICoreWebView2`) as arg 0 to this COM wrapper.
            let passes_webview = flow::walk(image, start, end, |insn, state| {
                if let Op::Call(Target::Direct(target)) = insn.op
                    && target == callee
                    && state.argument(0) == Value::Argument(2)
                {
                    return ControlFlow::Break(true);
                }
                ControlFlow::Continue(())
            }) == Some(true);
            if passes_webview {
                found = Some(offset);
                break;
            }
        }
    }
    found
}

pub fn locate_fix_spotify_embeds(image: &Image) -> Result<FixSpotifyEmbedsTargets, String> {
    let add_fns: Vec<usize> = functions_referencing(image, b"webview: document script not added")
        .into_iter()
        .collect();
    let [add_document_script] = add_fns[..] else {
        return Err(format!(
            "webview add_document_script not unique ({} matches)",
            add_fns.len()
        ));
    };
    let eval_fns: Vec<usize> = functions_referencing(image, b"webview: evaluate failed")
        .into_iter()
        .collect();
    let [evaluate] = eval_fns[..] else {
        return Err(format!("webview evaluate not unique ({} matches)", eval_fns.len()));
    };
    let nav_fns: Vec<usize> = functions_referencing(image, b"webview: navigation completed")
        .into_iter()
        .collect();
    let [navigation_completed] = nav_fns[..] else {
        return Err(format!(
            "webview navigation_completed not unique ({} matches)",
            nav_fns.len()
        ));
    };

    let (start, end) = image
        .function_bounds(navigation_completed)
        .ok_or("missing navigation callback bounds")?;
    let args = flow::walk(image, start, end, |insn, state| {
        if matches!(insn.op, Op::Call(_))
            && let Value::Address(iid) = state.argument(1)
            && image.read(iid, 16) == Some(&NAVIGATION_COMPLETED_EVENT_ARGS2)
            && matches!(state.argument(2), Value::Stack(_))
        {
            return ControlFlow::Break(state.argument(0));
        }
        ControlFlow::Continue(())
    });
    if args != Some(Value::Argument(2)) {
        return Err("webview navigation event arguments not found".into());
    }

    let add_script_slot = com_vtable_slot_in_callee(image, add_document_script, ADD_SCRIPT_SLOT_BYTES)
        .ok_or("ICoreWebView2::AddScriptToExecuteOnDocumentCreated vtable slot not verified")?;
    let execute_script_slot = com_vtable_slot_in_callee(image, evaluate, EXEC_SCRIPT_SLOT_BYTES)
        .ok_or("ICoreWebView2::ExecuteScript vtable slot not verified")?;

    Ok(FixSpotifyEmbedsTargets {
        add_document_script: x86_entry(image, add_document_script, 3)?,
        navigation_completed: x86_entry(image, navigation_completed, 3)?,
        add_script_slot,
        execute_script_slot,
    })
}

fn spotify_volume_script(volume_percent: f64) -> Vec<u16> {
    super::better_youtube_embeds::spotify_script(volume_percent)
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect()
}

fn configured_volume_script() -> Option<Vec<u16>> {
    catch_unwind(|| {
        if !gpui::is_ready() || !settings_model::get_or("plugins.FixSpotifyEmbeds.enabled", false) {
            return None;
        }
        let volume = settings_model::value("plugins.FixSpotifyEmbeds.volume")
            .and_then(|v| v.as_f64())
            .unwrap_or(10.0);
        Some(spotify_volume_script(volume))
    })
    .ok()
    .flatten()
}

/// Calls a 3-argument `ICoreWebView2` COM method `(this, pcwstr, handler_opt)` by verified vtable byte offset.
unsafe fn invoke_webview_script_method(com_ptr: *mut c_void, slot_bytes: usize, script: &[u16]) -> bool {
    if com_ptr.is_null() || slot_bytes == 0 || !slot_bytes.is_multiple_of(size_of::<usize>()) {
        return false;
    }
    type WebViewScriptMethod = unsafe extern "system" fn(*mut c_void, *const u16, *mut c_void) -> i32;
    // SAFETY: `com_ptr` is a live `ICoreWebView2*` on the WebView2 UI thread, and `slot_bytes` was
    // verified against Phoenix's own `webview2-com` COM call sites.
    unsafe {
        let vtable = *(com_ptr as *const *const usize);
        if vtable.is_null() {
            return false;
        }
        let method_addr = *vtable.add(slot_bytes / size_of::<usize>());
        if method_addr == 0 {
            return false;
        }
        let method: WebViewScriptMethod = std::mem::transmute(method_addr);
        method(com_ptr, script.as_ptr(), std::ptr::null_mut()) >= 0
    }
}

extern "C-unwind" fn add_document_script_detour(utf16_ptr: usize, utf16_cap: usize, webview_ref: *const *mut c_void) {
    // SAFETY: set before patching, and `locate_fix_spotify_embeds` verified the 3 arguments.
    let original: extern "C-unwind" fn(usize, usize, *const *mut c_void) =
        unsafe { std::mem::transmute(ADD_DOC_SCRIPT_TRAMP.load(Ordering::Acquire)) };
    original(utf16_ptr, utf16_cap, webview_ref);
    if webview_ref.is_null() {
        return;
    }
    let Some(script) = configured_volume_script() else {
        return;
    };
    let slot = ADD_SCRIPT_SLOT.load(Ordering::Relaxed);
    // SAFETY: `webview_ref` is `&ICoreWebView2` still live on the WebView2 UI thread.
    unsafe { invoke_webview_script_method(*webview_ref, slot, &script) };
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const WEBVIEW2: Guid = Guid(
    0x76eceacb,
    0x0462,
    0x4d94,
    [0xac, 0x83, 0x42, 0x3a, 0x67, 0x93, 0x77, 0x5e],
);

struct WebView(*mut c_void);

impl Drop for WebView {
    fn drop(&mut self) {
        // SAFETY: QueryInterface gave us one reference on this thread. IUnknown::Release is slot 2.
        unsafe {
            let release: extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*(*self.0.cast::<*const usize>()).add(2));
            release(self.0);
        }
    }
}

thread_local! {
    static VIEWS: RefCell<Vec<WebView>> = const { RefCell::new(Vec::new()) };
}

unsafe fn update_views(sender: *mut c_void, slot: usize, script: Option<&[u16]>) {
    VIEWS.with(|views| {
        let Ok(mut views) = views.try_borrow_mut() else { return };
        let Some(script) = script else {
            views.clear();
            return;
        };
        if sender.is_null() {
            // SAFETY: each view owns an ICoreWebView2 reference on its UI thread.
            views.retain(|view| unsafe { invoke_webview_script_method(view.0, slot, script) });
            return;
        }
        let mut ptr = std::ptr::null_mut();
        // SAFETY: the verified navigation sender implements IUnknown. Slot 0 is QueryInterface.
        let result = unsafe {
            let query: extern "system" fn(*mut c_void, &Guid, &mut *mut c_void) -> i32 =
                std::mem::transmute(**sender.cast::<*const usize>());
            query(sender, &WEBVIEW2, &mut ptr)
        };
        if result < 0 || ptr.is_null() {
            return;
        }
        let view = WebView(ptr);
        views.retain(|old| old.0 != ptr);
        // SAFETY: the returned interface is ICoreWebView2 on its UI thread.
        if unsafe { invoke_webview_script_method(ptr, slot, script) } {
            if views.len() == 32 {
                views.remove(0);
            }
            views.push(view);
        }
    });
}

extern "C" fn on_navigation_completed(_handler: usize, sender: *mut c_void) {
    if sender.is_null() {
        return;
    }
    let Some(script) = configured_volume_script() else {
        return;
    };
    let slot = EXEC_SCRIPT_SLOT.load(Ordering::Relaxed);
    // SAFETY: `sender` is the live `ICoreWebView2*` argument before Phoenix consumes it.
    unsafe { update_views(sender, slot, Some(&script)) };
}

#[unsafe(naked)]
unsafe extern "C" fn navigation_completed_entry() {
    // ASM: Invoke takes (handler, sender, args). Preserve all three and the original return convention.
    core::arch::naked_asm!(
        "sub rsp, 0x48",
        "mov [rsp + 0x20], rcx",
        "mov [rsp + 0x28], rdx",
        "mov [rsp + 0x30], r8",
        "call {hook}",
        "mov rcx, [rsp + 0x20]",
        "mov rdx, [rsp + 0x28]",
        "mov r8, [rsp + 0x30]",
        "add rsp, 0x48",
        "jmp qword ptr [rip + {tramp}]",
        hook = sym on_navigation_completed,
        tramp = sym NAV_COMPLETED_TRAMP,
    );
}

pub fn install(image: &Image) -> String {
    let targets = match locate_fix_spotify_embeds(image) {
        Ok(targets) => targets,
        Err(err) => return format!("FixSpotifyEmbeds: {err}"),
    };
    ADD_SCRIPT_SLOT.store(targets.add_script_slot, Ordering::Relaxed);
    EXEC_SCRIPT_SLOT.store(targets.execute_script_slot, Ordering::Relaxed);
    // SAFETY: both targets are verified 3-arg Win64 WebView2 UI-thread functions and the hooks
    // forward all arguments and return values unchanged.
    match unsafe {
        Hook::install_all(&[
            (
                targets.add_document_script,
                add_document_script_detour as *const () as usize,
                &ADD_DOC_SCRIPT_TRAMP,
            ),
            (
                targets.navigation_completed,
                navigation_completed_entry as *const () as usize,
                &NAV_COMPLETED_TRAMP,
            ),
        ])
    } {
        Ok(()) => {
            settings_model::on_change(|key| {
                if !matches!(
                    key,
                    "plugins.FixSpotifyEmbeds.volume" | "plugins.FixSpotifyEmbeds.enabled"
                ) {
                    return;
                }
                crate::plugin_api::notifications::run_on_app(|_| {
                    let slot = EXEC_SCRIPT_SLOT.load(Ordering::Relaxed);
                    let script = configured_volume_script();
                    // SAFETY: no sender is borrowed. Only views owned by this thread are updated.
                    unsafe { update_views(std::ptr::null_mut(), slot, script.as_deref()) };
                });
            });
            format!(
                "FixSpotifyEmbeds: hooked add_document_script at {:#x} and navigation_completed at {:#x}",
                targets.add_document_script - image.base,
                targets.navigation_completed - image.base,
            )
        }
        Err((idx, err)) => format!("FixSpotifyEmbeds: hook {idx} failed: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_script_clamps_and_targets_spotify_embeds() {
        let low = String::from_utf16_lossy(spotify_volume_script(-5.0).split_last().unwrap().1);
        assert!(low.contains("https://open.spotify.com/embed/"));
        assert!(low.ends_with("(0.0000);"));

        let mid = String::from_utf16_lossy(spotify_volume_script(10.0).split_last().unwrap().1);
        assert!(mid.ends_with("(0.1000);"));
        assert!(mid.contains("Audio.prototype.play"));

        let high = String::from_utf16_lossy(spotify_volume_script(250.0).split_last().unwrap().1);
        assert!(high.ends_with("(1.0000);"));
    }

    #[test]
    #[cfg(feature = "quickjs")]
    fn spotify_embed_volume_applies_only_to_audio_when_play_starts() {
        let runtime = rquickjs::Runtime::new().unwrap();
        let context = rquickjs::Context::full(&runtime).unwrap();
        context.with(|ctx| {
            let script = |volume| String::from_utf16(spotify_volume_script(volume).split_last().unwrap().1).unwrap();
            ctx.eval::<(), _>(
                r#"
                const location = { href: "https://open.spotify.com/track/test" };
                let receive, sent;
                const parent = {};
                const addEventListener = (type, handler) => { if (type === "message") receive = handler; };
                const document = { querySelectorAll(selector) {
                    if (selector !== 'iframe[src^="https://open.spotify.com/embed/"]') throw Error(selector);
                    return [{ contentWindow: { postMessage(data, origin) { sent = { data, origin }; } } }];
                }};
                class HTMLMediaElement {
                    volume = 1;
                    play(value) { return this.volume * value; }
                }
                class Audio extends HTMLMediaElement {}
                const audio = new Audio();
                const video = new HTMLMediaElement();
                "#,
            )
            .unwrap();
            ctx.eval::<(), _>(script(10.0)).unwrap();
            assert_eq!(ctx.eval::<f64, _>("audio.play(2)").unwrap(), 2.0);
            ctx.eval::<(), _>("location.href = 'https://open.spotify.com/embed/track/test';")
                .unwrap();
            ctx.eval::<(), _>(script(25.0)).unwrap();
            assert_eq!(ctx.eval::<f64, _>("audio.volume").unwrap(), 1.0);
            assert_eq!(ctx.eval::<f64, _>("audio.play(2)").unwrap(), 0.5);
            ctx.eval::<(), _>("const wrapped = Audio.prototype.play;").unwrap();
            ctx.eval::<(), _>(script(75.0)).unwrap();
            assert!(ctx.eval::<bool, _>("wrapped === Audio.prototype.play").unwrap());
            assert_eq!(ctx.eval::<f64, _>("audio.play(2)").unwrap(), 1.5);
            ctx.eval::<(), _>("location.href = 'data:text/html,wrapper'; globalThis.top = globalThis;")
                .unwrap();
            ctx.eval::<(), _>(script(15.0)).unwrap();
            assert_eq!(
                ctx.eval::<String, _>("sent?.origin ?? ''").unwrap(),
                "https://open.spotify.com"
            );
            ctx.eval::<(), _>(
                "receive({source:{}, data:sent.data}); receive({source:parent, data:{equicordSpotifyVolume:2}});",
            )
            .unwrap();
            assert_eq!(ctx.eval::<f64, _>("audio.play(2)").unwrap(), 1.5);
            ctx.eval::<(), _>("receive({source:parent, data:sent.data})").unwrap();
            assert_eq!(ctx.eval::<f64, _>("audio.volume").unwrap(), 0.75);
            assert_eq!(ctx.eval::<f64, _>("audio.play(2)").unwrap(), 0.3);
            assert_eq!(ctx.eval::<f64, _>("video.play(2)").unwrap(), 2.0);
        });
    }

    #[test]
    fn slider_updates_open_webviews_once_and_drops_closed_views() {
        #[repr(C)]
        struct View {
            methods: *const usize,
            refs: std::cell::Cell<u32>,
            scripts: RefCell<Vec<u16>>,
            closed: std::cell::Cell<bool>,
        }
        extern "system" fn query(view: &View, _: &Guid, out: &mut *mut c_void) -> i32 {
            view.refs.set(view.refs.get() + 1);
            *out = std::ptr::from_ref(view).cast_mut().cast();
            0
        }
        extern "system" fn release(view: &View) -> u32 {
            view.refs.set(view.refs.get() - 1);
            view.refs.get()
        }
        extern "system" fn execute(view: &View, script: &u16, _: *mut c_void) -> i32 {
            if view.closed.get() {
                return -1;
            }
            view.scripts.borrow_mut().push(*script);
            0
        }
        let mut methods = [0usize; 30];
        methods[0] = query as *const () as usize;
        methods[2] = release as *const () as usize;
        methods[29] = execute as *const () as usize;
        let views = [(); 2].map(|_| View {
            methods: methods.as_ptr(),
            refs: 0.into(),
            scripts: RefCell::default(),
            closed: false.into(),
        });
        let navigate = |view: &View| {
            // SAFETY: the mock uses the three COM slots above and outlives the final clear.
            unsafe {
                update_views(
                    std::ptr::from_ref(view).cast_mut().cast(),
                    EXEC_SCRIPT_SLOT_BYTES,
                    Some(&[10, 0]),
                )
            };
        };
        let change = |script: Option<&[u16]>| {
            // SAFETY: a null sender only updates the same thread's retained mocks.
            unsafe { update_views(std::ptr::null_mut(), EXEC_SCRIPT_SLOT_BYTES, script) };
        };
        navigate(&views[0]);
        navigate(&views[0]);
        navigate(&views[1]);
        let retained = views.each_ref().map(|view| view.refs.get());
        views[1].closed.set(true);
        change(Some(&[20, 0]));
        let after = views.each_ref().map(|view| view.refs.get());
        change(None);
        assert_eq!(retained, [1, 1]);
        assert_eq!(after, [1, 0]);
        assert_eq!(views.each_ref().map(|view| view.refs.get()), [0, 0]);
        assert_eq!(views[0].scripts.borrow().as_slice(), [10, 10, 20]);
        assert_eq!(views[1].scripts.borrow().as_slice(), [10]);
    }

    #[test]
    fn locates_webview_spotify_embed_hooks() {
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
            return;
        };
        let targets = locate_fix_spotify_embeds(&image).expect("EQUICORD_TEST_PE");
        assert!(targets.add_document_script > image.base);
        assert!(targets.navigation_completed > image.base);
        assert_eq!(targets.add_script_slot, ADD_SCRIPT_SLOT_BYTES);
        assert_eq!(targets.execute_script_slot, EXEC_SCRIPT_SLOT_BYTES);
    }
}
