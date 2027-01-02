use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value as Json, json};

use crate::patches::locate::functions_referencing;
use crate::plugin_api::{composer, extensions, notifications};
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{Op, Target};

use super::{AUTHOR, MENTION, MESSAGE, TOGGLE, pane_channel};

#[repr(C)]
struct Pending([std::mem::MaybeUninit<u64>; 7]);

type Read = unsafe extern "C-unwind" fn(*const u8, usize) -> Pending;
type Clear = unsafe extern "C-unwind" fn(*const u8, *mut u8, usize);

struct Access {
    read: Read,
    clear: Clear,
}

static ACCESS: OnceLock<Access> = OnceLock::new();

pub(super) fn reader(image: &Image, setter: usize) -> Option<usize> {
    let abi = arguments::abi(image).ok()?;
    let output = flow::output_register(abi);
    let first = usize::from(abi != Abi::Arm64);
    let mut found = BTreeSet::new();
    for render in functions_referencing(image, b"reply-bar-host") {
        let (_, end) = image.function_bounds(render)?;
        let calls = image.branches_of(render, Callees::CALLS);
        let mut result = None;
        let mut loads = BTreeSet::new();
        flow::walk_with_output::<()>(image, render, end, |ins, state| {
            if let Op::Call(_) = ins.op {
                if result.is_some() {
                    return ControlFlow::Break(());
                }
                if let Value::Stack(slot) = state.value(output)
                    && state.argument(first) == Value::Argument(0)
                    && state.argument(first + 1) == Value::Argument(1)
                    && let Some(&(_, read)) = calls.iter().find(|(site, _)| *site == ins.at)
                {
                    result = Some((slot, read));
                }
            }
            if let Some((slot, _)) = result
                && let Op::Load { mem, size, .. } = ins.op
                && let Value::Stack(at) = state.address(mem, 0)
            {
                loads.insert((at - slot, size));
            }
            ControlFlow::Continue(())
        });
        let Some((_, dispatch)) = result else { continue };
        if ![(0, 8), (8, 16), (24, 16), (40, 8), (48, 1), (49, 1), (50, 4), (54, 2)]
            .iter()
            .all(|field| loads.contains(field))
            || !image
                .callees(setter, Callees::CALLS)
                .iter()
                .any(|&update| image.callees(update, Callees::CALLS).contains(&dispatch))
        {
            continue;
        }
        let wrapper = image.function_start(image.only_caller(setter)?)?;
        let [slot] = image.pointer_refs(wrapper)[..] else {
            continue;
        };
        let thunk = image.slot(slot.checked_sub(8)?, Slots::InImage)?;
        let read = flow::walk(image, thunk, thunk + 16, |ins, _| {
            ControlFlow::Break(match ins.op {
                Op::Jump(Target::Direct(read)) => Some(read),
                Op::Jump(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
                _ => None,
            })
        })??;
        let (_, limit) = image.function_bounds(read)?;
        let mut channel = false;
        let mut writes = BTreeSet::new();
        flow::walk_with_output::<()>(image, read, limit, |ins, state| {
            if let Op::Call(_) = ins.op {
                channel |= state.argument(first + 1)
                    == Value::Loaded {
                        from: Holder::Argument(0),
                        offset: 8,
                        size: 8,
                    };
            }
            if let Op::Store { mem, size, pair, .. } = ins.op {
                let offset = match state.address(mem, 0) {
                    Value::Output => 0,
                    Value::Offset {
                        from: Holder::Output,
                        offset,
                    } => offset,
                    _ => return ControlFlow::Continue(()),
                };
                writes.insert((offset, size));
                if pair.is_some() {
                    writes.insert((offset + i64::from(size), size));
                }
            }
            ControlFlow::Continue(())
        });
        if channel
            && writes == BTreeSet::from([(0, 8), (8, 16), (24, 8), (32, 8), (40, 8), (48, 1), (49, 1)])
            && arguments::forwards(image, read, first + 2).is_ok()
        {
            found.insert(read);
        }
    }
    let read = found.pop_first()?;
    found.is_empty().then_some(read)
}

impl Access {
    unsafe fn reply(&self, pane: *const u8, cx: usize, channel: u64, clear: &Json) -> Option<Json> {
        // SAFETY: the app task holds the pane and its Context for this call.
        if unsafe { pane_channel(pane) } != Some(channel) {
            return None;
        }
        // SAFETY: the getter returns seven words. The empty variant only initializes its tag.
        let (message, author, mention, toggle) = unsafe {
            let reply = (self.read)(pane, cx);
            if reply.0[0].assume_init() == u64::MAX {
                return Some(Json::Null);
            }
            let data = reply.0.as_ptr().cast::<u8>();
            (
                data.add(MESSAGE).cast::<u64>().read(),
                data.add(AUTHOR).cast::<u64>().read(),
                data.add(MENTION).read(),
                data.add(TOGGLE).read(),
            )
        };
        if !extensions::is_snowflake(message) || !extensions::is_snowflake(author) || mention > 1 || toggle > 1 {
            return None;
        }
        let reply = json!({
            "messageId": message.to_string(),
            "authorId": author.to_string(),
            "shouldMention": mention != 0,
            "showMentionToggle": toggle != 0,
        });
        if clear == &reply {
            let mut empty = [0u64; 7];
            empty[0] = u64::MAX;
            // SAFETY: the original setter accepts the empty reply for this same pane and Context.
            unsafe { (self.clear)(pane, empty.as_mut_ptr().cast(), cx) };
        }
        Some(reply)
    }
}

pub(super) fn install(image: &Image, setter: usize) -> bool {
    let Some(read) = reader(image, setter) else {
        return false;
    };
    // SAFETY: the paired callbacks match the reply bar's output layout and the setter's three arguments.
    ACCESS.get_or_init(|| unsafe {
        Access {
            read: std::mem::transmute::<usize, Read>(read),
            clear: std::mem::transmute::<usize, Clear>(setter),
        }
    });
    crate::plugins::natives::register("voiceMessageReply", |args| {
        let channel = args[0]
            .as_str()
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|&channel| extensions::is_snowflake(channel))
            .ok_or("Invalid channel")?;
        let user = args[1].as_str().ok_or("Missing account")?.to_owned();
        let clear = args[2].clone();
        let unavailable = "Could not check the current reply.";
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        let deadline = Instant::now() + Duration::from_millis(500);
        if crate::components::settings::on_ui_thread()
            || !notifications::run_on_app(move |app| {
                if Instant::now() >= deadline || crate::api::state::current_user_id().as_deref() != Some(user.as_str())
                {
                    return;
                }
                composer::update_pane(app, channel, |pane, cx| {
                    // SAFETY: update_pane leases the live ChatPaneView and its Context together.
                    let result = unsafe { ACCESS.get().unwrap().reply(pane.cast(), cx as usize, channel, &clear) };
                    let _ = send.try_send(result);
                });
            })
        {
            return Err(unavailable.into());
        }
        notifications::wake();
        receive
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
            .flatten()
            .ok_or_else(|| unavailable.into())
    });
    true
}

#[test]
fn voice_reply_only_clears_the_confirmed_message_and_mention_setting() {
    use std::mem::MaybeUninit;
    use std::sync::atomic::{AtomicBool, Ordering};

    const CHANNEL: u64 = 234567890123456789;
    const MESSAGE_ID: u64 = 123456789012345678;
    const AUTHOR_ID: u64 = 345678901234567890;
    static CLEARED: AtomicBool = AtomicBool::new(false);

    extern "C-unwind" fn read(_: *const u8, cx: usize) -> Pending {
        assert_eq!(cx, 73);
        if CLEARED.load(Ordering::Relaxed) {
            let mut empty = [MaybeUninit::uninit(); 7];
            empty[0].write(u64::MAX);
            return Pending(empty);
        }
        Pending([2, 0, 0, 0, MESSAGE_ID, AUTHOR_ID, 256].map(MaybeUninit::new))
    }
    unsafe extern "C-unwind" fn clear(_: *const u8, reply: *mut u8, cx: usize) {
        assert_eq!(cx, 73);
        // SAFETY: the fake setter receives the aligned empty reply from Access::reply.
        assert_eq!(unsafe { reply.cast::<u64>().read() }, u64::MAX);
        assert!(!CLEARED.swap(true, Ordering::Relaxed));
    }

    let access = Access { read, clear };
    let pane = [1u64, CHANNEL];
    let snapshot = |channel, expected: &Json| {
        // SAFETY: the fake reader only needs the pane tag and channel.
        unsafe { access.reply(pane.as_ptr().cast(), 73, channel, expected) }
    };
    let reply = snapshot(CHANNEL, &Json::Null).unwrap();
    assert_eq!(
        reply,
        json!({
            "messageId": MESSAGE_ID.to_string(), "authorId": AUTHOR_ID.to_string(),
            "shouldMention": false, "showMentionToggle": true
        })
    );
    assert_eq!(snapshot(CHANNEL + 1, &reply), None);
    for (key, value) in [
        ("messageId", json!("1")),
        ("authorId", json!("2")),
        ("shouldMention", json!(true)),
        ("showMentionToggle", json!(false)),
    ] {
        let mut changed = reply.clone();
        changed[key] = value;
        assert_eq!(snapshot(CHANNEL, &changed).as_ref(), Some(&reply));
        assert!(!CLEARED.load(Ordering::Relaxed));
    }
    assert_eq!(snapshot(CHANNEL, &reply).as_ref(), Some(&reply));
    assert_eq!(snapshot(CHANNEL, &reply), Some(Json::Null));
}
