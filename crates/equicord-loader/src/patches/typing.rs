use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

use serde_json::Value as Json;

use crate::plugins::natives;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::hook::Hook;
use crate::utils::image::Image;
use crate::utils::ops::{Cond, Op};

const BLOCK_ALL: u8 = 1;
const CHECK_CHANNEL: u8 = 2;
static POLICY: AtomicU8 = AtomicU8::new(0);
static SCOPED_BLOCK_LOGGED: AtomicBool = AtomicBool::new(false);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);

type Entry = extern "C-unwind" fn(usize, usize, usize, usize, usize, usize);

extern "C-unwind" fn detour(handle: usize, arg1: usize, channel: usize, arg3: usize, arg4: usize, arg5: usize) {
    let policy = POLICY.load(Ordering::Relaxed);
    if policy == BLOCK_ALL {
        return;
    }
    if policy == CHECK_CHANNEL {
        use crate::api::gateway::{self, Verdict};

        let data = serde_json::json!({ "channel_id": channel.to_string() });
        let allowed = matches!(
            gateway::local("equicord:typing-before", data.to_string()),
            Some(Verdict::Replace(decision))
                if serde_json::from_str::<Json>(&decision).is_ok_and(|value| value["allow"] == true)
        );
        if !allowed {
            if !SCOPED_BLOCK_LOGGED.swap(true, Ordering::Relaxed) {
                crate::log("typing: blocked an outgoing indicator by channel policy");
            }
            return;
        }
    }
    // SAFETY: set before the entry is patched.
    let original: Entry = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire)) };
    original(handle, arg1, channel, arg3, arg4, arg5);
}

const ARGUMENTS: usize = 6;

#[derive(Debug, PartialEq, Eq)]
enum Refusal {
    NotUnique(usize),
    NoFunction(usize),
    Channel,
    Arguments(arguments::Refusal),
}

impl Refusal {
    fn describe(&self) -> String {
        match self {
            Refusal::NotUnique(found) => format!("typing: entry not unique ({found} matches)"),
            Refusal::NoFunction(site) => format!("typing: no function around {site:#x}"),
            Refusal::Channel => "typing: channel argument not verified".into(),
            Refusal::Arguments(refusal) => refusal.describe("typing: entry"),
        }
    }
}

fn locate(image: &Image) -> Result<(usize, usize), Refusal> {
    let mut found = image
        .column_refs(b"ops/typing.rs", 14)
        .into_iter()
        .map(|site| image.function_bounds(site).ok_or(Refusal::NoFunction(site)))
        .collect::<Result<Vec<_>, _>>()?;
    found.sort_unstable();
    found.dedup();
    let [bounds] = found[..] else {
        return Err(Refusal::NotUnique(found.len()));
    };
    Ok(bounds)
}

fn throttles_by(image: &Image, start: usize, end: usize, argument: u8) -> bool {
    let channel = Value::Argument(argument);
    let client = Holder::Loaded {
        from: Root::Argument(0),
        offset: 0,
    };
    let mut compared = None;
    flow::walk(image, start, end, |ins, state| {
        if let Some(test) = state.test(ins)
            && matches!(test.cond, Cond::Equal | Cond::NotEqual)
            && !test.and
            && test.size == 8
            && let (Value::Argument(index), field) | (field, Value::Argument(index)) = (test.lhs, test.rhs)
            && index == argument
            && let Value::Loaded { from, offset, size: 8 } = field
            && from == client
        {
            compared = Some(offset);
        }
        if let Op::Store { mem, src, size: 8, .. } = ins.op
            && state.operand(src) == channel
            && let Value::Offset { from, offset } = state.address(mem, 0)
            && from == client
            && compared == Some(offset)
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .is_some()
}

fn entry(image: &Image) -> Result<usize, Refusal> {
    let (start, end) = locate(image)?;
    if !throttles_by(image, start, end, 2) {
        return Err(Refusal::Channel);
    }
    arguments::forwards(image, start, ARGUMENTS).map_err(Refusal::Arguments)?;
    Ok(start)
}

pub fn install(image: &Image) -> String {
    let target = match entry(image) {
        Ok(target) => target,
        Err(refusal) => return refusal.describe(),
    };
    // SAFETY: target starts the function that spawns the ops/typing.rs column 14 task,
    // and the detour forwards every argument it takes.
    match unsafe { Hook::install(target, detour as *const () as usize, &TRAMPOLINE) } {
        Ok(_) => {
            natives::register("setSilentTyping", |args| {
                let enabled = args[0].as_bool().ok_or("expected a boolean")?;
                let policy = if enabled {
                    BLOCK_ALL
                } else if args[1].as_bool() == Some(true) {
                    CHECK_CHANNEL
                } else {
                    0
                };
                POLICY.store(policy, Ordering::Relaxed);
                Ok(Json::Null)
            });
            format!("typing: hooked at {target:#x}")
        }
        Err(err) => format!("typing: hook failed: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use crate::utils::arguments;
    use crate::utils::image::testing::load;
    use crate::utils::pins::Pins;

    #[test]
    fn only_forwards_allowed_channels_while_scoped() {
        use super::*;
        use crate::api::gateway::{self, Owner, Verdict};
        use crate::api::settings_model::tests::LOCK;
        use std::sync::Mutex;

        static SENT: Mutex<Vec<[usize; 6]>> = Mutex::new(Vec::new());
        extern "C-unwind" fn send(a: usize, b: usize, channel: usize, d: usize, e: usize, f: usize) {
            SENT.lock().unwrap().push([a, b, channel, d, e, f]);
        }

        let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let original = TRAMPOLINE.swap(send as *const () as usize, Ordering::AcqRel);
        let logged = SCOPED_BLOCK_LOGGED.swap(true, Ordering::Relaxed);
        let policy = POLICY.swap(BLOCK_ALL, Ordering::Relaxed);
        let handler = gateway::before(Owner::new(), "equicord:typing-before", |_, data| {
            if data == r#"{"channel_id":"123456789012345678"}"# {
                Verdict::Replace(r#"{"allow":true}"#.into())
            } else {
                Verdict::Drop
            }
        });
        detour(0, 1, 123456789012345678, 3, 4, 5);
        POLICY.store(CHECK_CHANNEL, Ordering::Relaxed);
        detour(1, 2, 77, 4, 5, 6);
        detour(2, 3, 123456789012345678, 5, 6, 7);
        gateway::remove(handler);
        detour(3, 4, 123456789012345678, 6, 7, 8);
        POLICY.store(0, Ordering::Relaxed);
        detour(4, 5, 77, 7, 8, 9);
        POLICY.store(policy, Ordering::Relaxed);
        SCOPED_BLOCK_LOGGED.store(logged, Ordering::Relaxed);
        TRAMPOLINE.store(original, Ordering::Release);
        assert_eq!(
            *SENT.lock().unwrap(),
            [[2, 3, 123456789012345678, 5, 6, 7], [4, 5, 77, 7, 8, 9]]
        );
    }

    #[test]
    fn locates_the_entry() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            let start = super::entry(&image).unwrap_or_else(|refusal| panic!("{variable}: {refusal:?}"));
            let (_, end) = image.function_bounds(start).unwrap();
            for other in [0, 1, 3, 4, 5] {
                assert!(
                    !super::throttles_by(&image, start, end, other),
                    "{variable} argument {other}"
                );
            }
            Pins::open(&image, "typing").address("entry", start);
        }
    }

    #[test]
    fn the_entry_reads_six_arguments() {
        for (variable, expected) in [
            ("EQUICORD_TEST_PE", 6),
            ("EQUICORD_TEST_ELF", 6),
            ("EQUICORD_TEST_MACHO", 8),
        ] {
            let Some((_memory, image)) = load(variable) else {
                continue;
            };
            let (start, end) = super::locate(&image).unwrap();
            let abi = arguments::abi(&image).unwrap();
            assert_eq!(
                arguments::read(
                    image.read(start, end - start).unwrap(),
                    start,
                    abi,
                    arguments::stack_probe(&image, abi)
                ),
                Ok(expected),
                "{variable}"
            );
            assert_eq!(super::entry(&image), Ok(start), "{variable}");
        }
    }
}
