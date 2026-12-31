use std::ffi::c_void;
use std::ops::ControlFlow;

use super::Voice;
use crate::api::state;
use crate::patches::locate::functions_referencing;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Cond, Op, Operand};

pub(super) fn locate(image: &Image, client: i64, offset_returned: impl Fn(usize) -> Option<i64>) -> Option<usize> {
    let open = functions_referencing(image, b"voice::OpenGoLive");
    let mut matches = Vec::new();
    for stop in functions_referencing(image, b"stop stream") {
        for site in image.callers(stop) {
            let Some((start, end)) = image.function_bounds(site) else {
                continue;
            };
            let calls = image.branches_of(start, Callees::CODE_CALLS);
            let Some(&(picker, target)) = calls.iter().find(|&&(at, _)| at > site) else {
                continue;
            };
            if !open.contains(&target) {
                continue;
            }
            let mut handle = None;
            let mut passes_client = false;
            let mut skips_picker = false;
            let found = flow::walk(image, start, end, |i, state| {
                if let Op::Store {
                    src: Operand::Reg(reg),
                    mem,
                    size: 8,
                    ..
                } = i.op
                    && let Value::Stack(slot) = state.address(mem, 0)
                    && let Value::Loaded {
                        from: Holder::Returned(Some(accessor)),
                        offset,
                        size: 8,
                    } = state.value(reg)
                    && (offset == client || (offset == 0 && offset_returned(accessor) == Some(client)))
                {
                    handle = Some(Value::Stack(slot));
                }
                if i.at == site {
                    passes_client = handle == Some(state.argument(0)) && state.argument(1) == Value::Argument(1);
                }
                if passes_client
                    && let Op::Branch(to) = i.op
                    && to > picker
                    && let Some(test) = state.test(i)
                {
                    skips_picker = test.lhs == Value::Returned(Some(stop))
                        && test.cond == Cond::NotEqual
                        && matches!(
                            (test.and, test.rhs),
                            (false, Value::Constant(0)) | (true, Value::Constant(1))
                        );
                }
                if i.at == picker {
                    return ControlFlow::Break(
                        skips_picker
                            && state.argument(0) == Value::Constant(1)
                            && state.argument(1) == Value::Argument(0)
                            && state.argument(2) == Value::Argument(1),
                    );
                }
                ControlFlow::Continue(())
            });
            if found == Some(true) {
                matches.push(stop);
            }
        }
    }
    let [target] = matches[..] else { return None };
    arguments::forwards(image, target, 2).ok()?;
    Some(target)
}

pub(super) fn stop(voice: &Voice, app: *mut c_void, channel: &str) {
    let Some(target) = voice.stop_stream else { return };
    let me = state::query("me", "", "");
    let Some(id) = me["id"].as_str() else { return };
    let current = state::query("voiceState", id, "");
    if current["channel_id"] != channel || current["self_stream"] != true {
        return;
    }
    // SAFETY: the app callback lends the voice client to the stop helper, before the picker branch.
    unsafe {
        let global: extern "C" fn(*mut c_void) -> *const c_void = std::mem::transmute(voice.global);
        let base = global(app);
        if !base.is_null() {
            let stop: extern "C" fn(*const c_void, *mut c_void) -> u8 = std::mem::transmute(target);
            stop(base.byte_add(voice.client), app);
        }
    }
}

#[test]
fn stop_stream_only_targets_our_active_stream_in_the_requested_channel() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::api::settings_model;

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn global(app: *mut c_void) -> *const c_void {
        app
    }

    extern "C" fn stop_stream(client: *const c_void, app: *mut c_void) -> u8 {
        if client == app.wrapping_byte_add(32) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        1
    }

    let _lock = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let voice = Voice {
        disconnect: None,
        stop_stream: Some(stop_stream as *const () as usize),
        global: global as *const () as usize,
        client: 32,
        mute: 0,
        deaf: 0,
        toggle_mute: 0,
        toggle_deafen: 0,
    };
    let mut data = [0_u64; 5];
    let app = data.as_mut_ptr().cast();
    state::reset();
    state::ingest("READY", r#"{"user":{"id":"100","username":"me"}}"#);
    state::ingest("VOICE_STATE_UPDATE", r#"{"user_id":"100","channel_id":"2"}"#);
    state::ingest(
        "VOICE_STATE_UPDATE",
        r#"{"user_id":"101","channel_id":"2","self_stream":true}"#,
    );
    stop(&voice, app, "2");
    state::ingest(
        "VOICE_STATE_UPDATE",
        r#"{"user_id":"100","channel_id":"2","self_stream":true}"#,
    );
    stop(&voice, app, "3");
    stop(&voice, std::ptr::null_mut(), "2");
    assert_eq!(CALLS.load(Ordering::Relaxed), 0);
    stop(&voice, app, "2");
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    state::ingest("VOICE_STATE_UPDATE", r#"{"user_id":"100","channel_id":null}"#);
    stop(&voice, app, "2");
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
    state::reset();
}
