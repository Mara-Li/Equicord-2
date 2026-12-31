use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value as Json, json};

use crate::api::gateway::{self, Verdict};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::Image;
use crate::utils::ops::{Op, Target};

const EVENT: &str = "equicord:pending-reply";
const MESSAGE: usize = 32;
const AUTHOR: usize = 40;
const MENTION: usize = 48;
const TOGGLE: usize = 49;
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn locate(image: &Image) -> Option<(usize, usize)> {
    let fields = [
        ("message_id", MESSAGE),
        ("author_id", AUTHOR),
        ("should_mention", MENTION),
        ("show_mention_toggle", TOGGLE),
    ];
    let mut setters = BTreeSet::new();
    for serializer in image
        .find(b"show_mention_toggle")
        .into_iter()
        .flat_map(|at| image.lea_refs(at))
        .filter_map(|site| image.function_start(site))
    {
        let mut found = BTreeSet::new();
        flow::walk_with_output::<()>(image, serializer, image.function_bounds(serializer)?.1, |i, state| {
            if let Op::Call(_) = i.op
                && let Value::Address(name) = state.argument(1)
                && let Value::Offset {
                    from: Holder::Output,
                    offset,
                } = state.argument(3)
            {
                for (field, expected) in fields {
                    if expected as i64 == offset
                        && state.argument(2) == Value::Constant(field.len() as u64)
                        && image.read(name, field.len()) == Some(field.as_bytes())
                    {
                        found.insert(field);
                    }
                }
            }
            ControlFlow::Continue(())
        });
        if found.len() == fields.len() {
            setters.extend(
                image
                    .call_refs(serializer)
                    .into_iter()
                    .filter_map(|site| image.function_start(site)),
            );
        }
    }
    let mut matches = BTreeSet::new();
    for setter in setters {
        let callers: BTreeSet<_> = image
            .call_refs(setter)
            .into_iter()
            .filter_map(|site| image.function_start(site))
            .collect();
        for caller in callers {
            let mut loads = BTreeSet::new();
            let mut saves = 0;
            let mut pane_tag = false;
            let mut clear = false;
            flow::walk_with_output::<()>(image, caller, image.function_bounds(caller)?.1, |i, state| {
                if let Some(flow::Test {
                    lhs: Value::Loaded { from, offset: 0, size },
                    rhs: Value::Constant(tag),
                    ..
                }) = state.test(i)
                {
                    pane_tag |= (from, size, tag) == (Holder::Output, 4, 1);
                    clear |= (from, size, tag) == (Holder::Argument(0), 8, u64::MAX);
                }
                if let Op::Load { mem, size, .. } = i.op
                    && let Value::Offset {
                        from: Holder::Argument(0),
                        offset,
                    } = state.address(mem, 0)
                {
                    loads.insert((offset as usize, size));
                }
                if let Op::Call(Target::Direct(target)) = i.op
                    && target == setter
                    && matches!(
                        state.argument(1),
                        Value::Loaded {
                            from: Holder::Output,
                            offset: 8,
                            size: 8
                        }
                    )
                    && matches!(state.argument(2), Value::Stack(_))
                {
                    saves += 1;
                }
                ControlFlow::Continue(())
            });
            if !pane_tag
                || !clear
                || saves != 2
                || ![(MESSAGE, 8), (AUTHOR, 8), (MENTION, 1), (TOGGLE, 1)]
                    .iter()
                    .all(|field| loads.contains(field))
            {
                continue;
            }
            let [site] = image.call_refs(caller)[..] else { continue };
            let (start, end) = image.function_bounds(site)?;
            let mut copied = BTreeSet::new();
            flow::walk_with_output::<()>(image, start, end, |i, state| {
                if let Op::Store { mem, size, .. } = i.op
                    && let Value::Stack(slot) = state.address(mem, 0)
                {
                    copied.insert((slot, size));
                }
                if i.at == site
                    && state.argument(0) == Value::Output
                    && let Value::Stack(out) = state.argument(1)
                    && state.argument(2) == Value::Argument(1)
                    && [(0, 16), (16, 16), (32, 16), (48, 8)]
                        .iter()
                        .all(|&(at, size)| copied.contains(&(out + at, size)))
                {
                    matches.insert((site, caller));
                }
                ControlFlow::Continue(())
            });
        }
    }
    if matches.len() != 1 {
        return None;
    }
    let (site, target) = matches.pop_first()?;
    crate::utils::arguments::forwards(image, target, 3).ok()?;
    Some((site, target))
}

extern "C-unwind" fn begin(pane: *const u8, reply: *mut u8, cx: usize) {
    type Begin = extern "C-unwind" fn(*const u8, *mut u8, usize);
    // SAFETY: The call site passes the pane, its local copy of the reply and the context.
    let original: Begin = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let _ = std::panic::catch_unwind(|| {
        if !gateway::has_before(EVENT) || pane.is_null() || reply.is_null() {
            return;
        }
        // SAFETY: The setter reads the pane tag before its channel and skips cleared replies.
        let (channel, message, author, show) = unsafe {
            if pane.cast::<u32>().read_unaligned() != 1 || reply.cast::<u64>().read_unaligned() == u64::MAX {
                return;
            }
            (
                pane.add(8).cast::<u64>().read_unaligned(),
                reply.add(MESSAGE).cast::<u64>().read_unaligned(),
                reply.add(AUTHOR).cast::<u64>().read_unaligned(),
                reply.add(TOGGLE).read(),
            )
        };
        if channel == 0 || message == 0 || author == 0 || show > 1 {
            return;
        }
        let mut data = json!({
            "channelId": channel.to_string(),
            "messageId": message.to_string(),
            "authorId": author.to_string(),
            "showMentionToggle": show != 0,
        });
        crate::plugin_api::extensions::add_click_modifiers(&mut data);
        let Some(Verdict::Replace(data)) = gateway::local(EVENT, data.to_string()) else {
            return;
        };
        let Ok(data) = serde_json::from_str::<Json>(&data) else {
            return;
        };
        if let (Some(mention), Some(toggle)) = (data["shouldMention"].as_bool(), data["showMentionToggle"].as_bool()) {
            // SAFETY: Both flags belong to the caller's stack copy and match the serialized fields.
            unsafe {
                reply.add(MENTION).write(mention.into());
                reply.add(TOGGLE).write(toggle.into());
            }
        }
    });
    original(pane, reply, cx);
}

pub fn install(image: &Image) -> String {
    let Some((site, target)) = locate(image) else {
        return "no_reply_mention: pending reply not found".into();
    };
    match crate::utils::hook::replace_direct_call(image, site, target, begin as *const () as usize, || {
        ORIGINAL.store(target, Ordering::Release);
        Ok(())
    }) {
        Ok(()) => format!("no_reply_mention: hooked at {site:#x}"),
        Err(err) => format!("no_reply_mention: {err}"),
    }
}

#[test]
fn pending_reply_changes_only_the_two_initial_flags() {
    extern "C-unwind" fn original(_: *const u8, _: *mut u8, _: usize) {}
    ORIGINAL.store(original as *const () as usize, Ordering::Release);
    let handler = gateway::before(gateway::Owner::new(), EVENT, |_, raw| {
        let data: Json = serde_json::from_str(raw).unwrap();
        if data["channelId"] != "10"
            || data["messageId"] != "20"
            || data["authorId"] != "30"
            || data["showMentionToggle"] != false
        {
            return Verdict::Pass;
        }
        Verdict::Replace(json!({"shouldMention":false,"showMentionToggle":true}).to_string())
    });
    let pane = [1u64, 10];
    let mut reply = [2u64, 0, 0, 0, 20, 30, 1];
    begin(pane.as_ptr().cast(), reply.as_mut_ptr().cast(), 0);
    assert_eq!(reply, [2, 0, 0, 0, 20, 30, 256]);
    reply[0] = u64::MAX;
    reply[6] = 1;
    begin(pane.as_ptr().cast(), reply.as_mut_ptr().cast(), 0);
    assert_eq!(reply[6], 1);
    gateway::remove(handler);
    ORIGINAL.store(0, Ordering::Release);
}

#[test]
fn locates_pending_reply_before_the_manual_toggle() {
    let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
    };
    let (site, target) = locate(&image).unwrap();
    let mut pins = crate::utils::pins::Pins::open(&image, "no_reply_mention");
    pins.address("site", site);
    pins.address("begin", target);
}
