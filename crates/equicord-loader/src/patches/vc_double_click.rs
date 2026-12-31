use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::api::gateway::{self, Verdict};
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::hook::Hook;
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{Cond, Op, Target};

static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static JOIN: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static DOUBLE_CLICKED: Cell<u64> = const { Cell::new(0) };
}

fn locate(image: &Image) -> Result<usize, String> {
    let mut checks = Vec::new();
    for (start, end) in image.functions_at_column(b"discord-desktop-voice/src/voice/joins.rs", 10) {
        let mut called = false;
        let check = flow::walk(image, start, end, |insn, state| {
            if matches!(insn.op, Op::Call(_)) {
                if called
                    || state.argument(0) != Value::Argument(0)
                    || state.argument(1) != Value::Argument(1)
                    || state.argument(2) != Value::Constant(0)
                    || state.argument(3) != Value::Argument(4)
                {
                    return ControlFlow::Break(None);
                }
                called = true;
            }
            if let Some(test) = state.test(insn)
                && let Value::Returned(Some(target)) = test.lhs
                && matches!(test.cond, Cond::NotEqual | Cond::Equal)
                && matches!(
                    (test.rhs, test.and),
                    (Value::Constant(0), false) | (Value::Constant(1), true)
                )
            {
                return ControlFlow::Break(Some(target));
            }
            ControlFlow::Continue(())
        });
        if let Some(Some(target)) = check {
            checks.push(target);
        }
    }
    let [target, rest @ ..] = checks.as_slice() else {
        return Err("voice join check not found".into());
    };
    if rest.is_empty() || rest.iter().any(|other| other != target) {
        return Err("voice joins have no unique shared check".into());
    }
    super::locate::x86_entry(image, *target, 4)
}

fn locate_join(image: &Image, check: usize) -> Result<usize, String> {
    let tray = super::locate::functions_referencing(image, b"voice control tray");
    let join = super::locate::functions_referencing(image, b"Join Call");
    let mut targets = BTreeSet::new();
    for &handler in tray.intersection(&join) {
        let Some((start, end)) = image.function_bounds(handler) else {
            continue;
        };
        flow::walk(image, start, end, |insn, state| {
            let target = match insn.op {
                Op::Call(Target::Direct(target)) | Op::Jump(Target::Direct(target)) => Some(target),
                Op::Call(Target::Slot(slot)) | Op::Jump(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
                _ => None,
            };
            if let Some(target) = target
                && state.argument(0) == Value::Argument(1)
                && matches!(
                    state.argument(1),
                    Value::Loaded {
                        from: Holder::Loaded {
                            from: Root::Argument(0),
                            offset: 0
                        },
                        offset: 0,
                        size: 8
                    }
                )
                && state.argument(2) == state.argument(1)
                && state.argument(3) == Value::Constant(1)
                && state.argument(4) == Value::Argument(3)
                && image.callees(target, Callees::CODE_CALLS).contains(&check)
            {
                targets.insert(target);
            }
            ControlFlow::<()>::Continue(())
        });
    }
    let [target] = targets.into_iter().collect::<Vec<_>>()[..] else {
        return Err("no unique voice tray join action".to_owned());
    };
    crate::utils::arguments::forwards(image, target, 5).map_err(|err| err.describe("voice tray join"))?;
    Ok(target)
}

type Check = extern "C-unwind" fn(usize, u64, u8, usize) -> bool;

extern "C-unwind" fn check(voice: usize, channel: u64, flag: u8, cx: usize) -> bool {
    let original: Check = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire)) };
    original(voice, channel, flag, cx)
        || std::panic::catch_unwind(|| {
            DOUBLE_CLICKED.get() != channel
                && gateway::has_before("equicord:voice-join")
                && matches!(
                    gateway::local("equicord:voice-join", format!(r#"{{"channel_id":"{channel}"}}"#)),
                    Some(Verdict::Drop)
                )
        })
        .unwrap_or(false)
}

pub fn install(image: &Image) -> String {
    let target = match locate(image) {
        Ok(target) => target,
        Err(error) => return format!("VoiceChatDoubleClick: {error}"),
    };
    match locate_join(image, target) {
        Ok(join) => {
            JOIN.store(join, Ordering::Relaxed);
            crate::plugins::natives::register("selectVoiceChannel", |args| {
                let id = args[0].as_str().ok_or("Expected a voice channel")?;
                let channel = id
                    .parse()
                    .ok()
                    .filter(|&n| crate::plugin_api::extensions::is_snowflake(n))
                    .ok_or("Invalid voice channel ID")?;
                let kind = crate::api::state::query("channel", id, "")["type"].as_u64();
                if !matches!(kind, Some(1 | 2 | 3 | 13))
                    || super::open_channel::update_entity().is_none()
                    || super::open_channel::workspace_accessory_id() == 0
                {
                    return Ok(serde_json::Value::Bool(false));
                }
                Ok(serde_json::Value::Bool(crate::plugin_api::notifications::run_on_app(
                    move |app| {
                        super::open_channel::update_workspace(app, |workspace, cx| {
                            struct Restore(u64);
                            impl Drop for Restore {
                                fn drop(&mut self) {
                                    DOUBLE_CLICKED.set(self.0);
                                }
                            }
                            let _restore = Restore(DOUBLE_CLICKED.replace(channel));
                            // SAFETY: the tray passes its leased workspace, the channel twice, true and the workspace context.
                            let join: extern "C-unwind" fn(*mut c_void, u64, u64, u8, *mut c_void) =
                                unsafe { std::mem::transmute(JOIN.load(Ordering::Relaxed)) };
                            join(workspace, channel, channel, 1, cx);
                        });
                    },
                )))
            });
        }
        Err(error) => crate::log(&format!("UserVoiceShow: {error}")),
    }
    match unsafe { Hook::install(target, check as *const () as usize, &TRAMPOLINE) } {
        Ok(hook) => {
            std::mem::forget(hook);
            format!(
                "VoiceChatDoubleClick: hooked voice join check at {:#x}",
                target - image.base
            )
        }
        Err(error) => format!("VoiceChatDoubleClick: hook failed: {error}"),
    }
}

#[test]
fn locates_the_shared_voice_join_check() {
    use crate::utils::pins::{Address, Pins};

    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let mut pins = Pins::open(&image, "vc_double_click");
        let target = locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        pins.pin("check", Some(Address(target - image.base)));
        pins.address(
            "join",
            locate_join(&image, target).unwrap_or_else(|error| panic!("{variable}: {error}")),
        );
    }
}
