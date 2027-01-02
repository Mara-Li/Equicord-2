mod pending;

use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value as Json, json};

use crate::api::gateway::{self, Verdict};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::Image;
use crate::utils::ops::{Cond, Op};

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
        flow::walk::<()>(image, serializer, image.function_bounds(serializer)?.1, |i, state| {
            if let Op::Call(_) = i.op
                && let Value::Address(name) = state.argument(1)
                && let Value::Offset {
                    from: Holder::Argument(0),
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
                    .callers(serializer)
                    .into_iter()
                    .filter_map(|site| image.function_start(site)),
            );
        }
    }
    let mut matches = BTreeSet::new();
    for setter in setters {
        let sites = image.callers(setter);
        let callers: BTreeSet<_> = sites
            .iter()
            .copied()
            .filter_map(|site| image.function_start(site))
            .collect();
        for caller in callers {
            let mut loads = BTreeSet::new();
            let mut saves = 0;
            let mut pane_tag = false;
            let mut clear = false;
            flow::walk::<()>(image, caller, image.function_bounds(caller)?.1, |i, state| {
                if let Some(flow::Test {
                    lhs: Value::Loaded { from, offset: 0, size },
                    rhs: Value::Constant(tag),
                    cond,
                    ..
                }) = state.test(i)
                {
                    pane_tag |= from == Holder::Argument(0)
                        && if image.arm64 {
                            (size, tag, cond) == (8, 0, Cond::Equal)
                        } else {
                            (size, tag, cond) == (4, 1, Cond::NotEqual)
                        };
                    clear |= (from, size, tag) == (Holder::Argument(1), 8, u64::MAX);
                }
                if let Op::Load { mem, size, .. } = i.op
                    && let Value::Offset {
                        from: Holder::Argument(1),
                        offset,
                    } = state.address(mem, 0)
                {
                    loads.insert((offset as usize, size));
                }
                if sites.contains(&i.at)
                    && matches!(
                        state.argument(1),
                        Value::Loaded {
                            from: Holder::Argument(0),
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
            let [site] = image.callers(caller)[..] else { continue };
            let (start, end) = image.function_bounds(site)?;
            let mut copied = BTreeSet::new();
            flow::walk::<()>(image, start, end, |i, state| {
                if let Op::Store { mem, size, pair, .. } = i.op
                    && let Value::Stack(slot) = state.address(mem, 0)
                {
                    copied.insert((slot, size));
                    if pair.is_some() {
                        copied.insert((slot + i64::from(size), size));
                    }
                }
                if i.at == site
                    && state.argument(0) == Value::Argument(0)
                    && let Value::Stack(out) = state.argument(1)
                    && state.argument(2) == Value::Argument(2)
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

unsafe fn pane_channel(pane: *const u8) -> Option<u64> {
    // SAFETY: both callers hold a live pane. The setter checks the tag before reading the channel.
    unsafe {
        let valid = if cfg!(target_arch = "aarch64") {
            pane.cast::<u64>().read_unaligned() != 0
        } else {
            pane.cast::<u32>().read_unaligned() == 1
        };
        valid.then(|| pane.add(8).cast::<u64>().read_unaligned())
    }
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
            let Some(channel) = pane_channel(pane) else { return };
            if reply.cast::<u64>().read_unaligned() == u64::MAX {
                return;
            }
            (
                channel,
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
        Ok(()) if pending::install(image, target) => format!("no_reply_mention: hooked at {site:#x}"),
        Ok(()) => format!("no_reply_mention: hooked at {site:#x}, reply reader unavailable"),
        Err(err) => format!("no_reply_mention: {err}"),
    }
}

#[test]
fn pending_reply_changes_only_the_two_initial_flags() {
    use crate::patches::middle_click_tweaks::{MOUSE_RELEASE, MouseRelease};

    extern "C-unwind" fn original(_: *const u8, _: *mut u8, _: usize) {}
    ORIGINAL.store(original as *const () as usize, Ordering::Release);
    let handler = gateway::before(gateway::Owner::new(), EVENT, |_, raw| {
        let data: Json = serde_json::from_str(raw).unwrap();
        if data["channelId"] != "10"
            || data["messageId"] != "20"
            || data["authorId"] != "30"
            || data["showMentionToggle"] != false
            || data["shiftKey"] != true
        {
            return Verdict::Pass;
        }
        Verdict::Replace(json!({"shouldMention":false,"showMentionToggle":true}).to_string())
    });
    let pane = [1u64, 10];
    let mut reply = [2u64, 0, 0, 0, 20, 30, 1];
    let previous = MOUSE_RELEASE.replace(Some(MouseRelease {
        position: [0.0, 0.0],
        modifiers: [0, 0, 1, 0],
    }));
    begin(pane.as_ptr().cast(), reply.as_mut_ptr().cast(), 0);
    assert_eq!(reply, [2, 0, 0, 0, 20, 30, 256]);
    reply[0] = u64::MAX;
    reply[6] = 1;
    begin(pane.as_ptr().cast(), reply.as_mut_ptr().cast(), 0);
    MOUSE_RELEASE.set(previous);
    assert_eq!(reply[6], 1);
    gateway::remove(handler);
    ORIGINAL.store(0, Ordering::Release);
}

#[test]
fn locates_pending_reply_before_the_manual_toggle() {
    for env in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_mem, image)) = crate::utils::image::testing::load(env) else {
            continue;
        };
        let (site, target) = locate(&image).unwrap_or_else(|| panic!("{env}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "no_reply_mention");
        pins.address("site", site);
        pins.address("begin", target);
        let read = pending::reader(&image, target).unwrap_or_else(|| panic!("{env}: reply reader missing"));
        assert!(pending::reader(&image, read).is_none());
        pins.address("read", read);
    }
}
