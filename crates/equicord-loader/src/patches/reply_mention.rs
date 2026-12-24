// Every reply the chat pane opens goes through one function, which takes the pending reply with the state of its
// mention toggle and whether the reply bar shows that toggle. A click on the toggle and a draft that comes back
// change the store without it, so what the user chose stays.

use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::{Value as Json, json};

use crate::api::gateway::{self, Verdict};
use crate::patches::locate::functions_referencing;
use crate::plugin_api::extensions;
use crate::plugins::natives;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook::Hook;
use crate::utils::image::{Image, Survivors, choose};
use crate::utils::ops::{Op, Operand};

const EVENT: &str = "equicord:reply-before";
const ARGUMENTS: usize = 3;

static ASKING: AtomicBool = AtomicBool::new(false);
static TRAMPOLINE: AtomicUsize = AtomicUsize::new(0);
static LAYOUT: OnceLock<Layout> = OnceLock::new();

type Entry = extern "C-unwind" fn(*const u8, *mut u8, usize);

/// Where the fields of a pending reply are.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reply {
    message: usize,
    author: usize,
    mention: usize,
    show_toggle: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    reply: Reply,
    /// What the first word of the reply holds when the pane closes its reply instead.
    none: i64,
    /// The pane's `Option<ChannelId>`, a tag that is 1 and the id in the next word.
    channel: usize,
}

#[derive(Debug)]
struct Found {
    entry: usize,
    layout: Layout,
}

/// Phoenix saves the pending reply as JSON, one call per field with its name and its address.
fn reply_saved_by(image: &Image, (start, end): (usize, usize)) -> Result<Reply, String> {
    let (mut message, mut author, mut mention, mut show_toggle) = (None, None, None, None);
    flow::walk(image, start, end, |insn, state| {
        if let Op::Call(_) = insn.op
            && let (Value::Address(name), Value::Constant(length)) = (state.argument(1), state.argument(2))
            && let Value::Offset {
                from: Holder::Argument(0),
                offset,
            } = state.argument(3)
        {
            let field = match image.read(name, length as usize) {
                Some(b"message_id") => &mut message,
                Some(b"author_id") => &mut author,
                Some(b"should_mention") => &mut mention,
                Some(b"show_mention_toggle") => &mut show_toggle,
                _ => return ControlFlow::Continue(()),
            };
            *field = usize::try_from(offset).ok();
        }
        ControlFlow::<()>::Continue(())
    });
    match (message, author, mention, show_toggle) {
        (Some(message), Some(author), Some(mention), Some(show_toggle)) => Ok(Reply {
            message,
            author,
            mention,
            show_toggle,
        }),
        _ => Err("does not save the fields of a reply".to_owned()),
    }
}

/// The pane checks that it has a channel, then whether it got a reply, and takes the flags out of it.
fn opened_by(image: &Image, (start, end): (usize, usize), reply: Reply) -> Result<Layout, String> {
    let (mut channel, mut none, mut mention, mut show_toggle) = (None, None, false, false);
    flow::walk(image, start, end, |insn, state| {
        match insn.op {
            Op::Compare {
                lhs,
                rhs: Operand::Imm(imm),
            } => {
                let compared = match lhs {
                    Operand::Mem(mem) => state.load(mem, 0, 8),
                    lhs => state.operand(lhs),
                };
                match compared {
                    Value::Loaded {
                        from: Holder::Argument(0),
                        offset,
                        ..
                    } if imm == 1 && channel.is_none() => channel = usize::try_from(offset).ok(),
                    Value::Loaded {
                        from: Holder::Argument(1),
                        offset: 0,
                        ..
                    } if none.is_none() => none = Some(imm),
                    _ => {}
                }
            }
            Op::Load { mem, size: 1, .. } => {
                if let Value::Loaded {
                    from: Holder::Argument(1),
                    offset,
                    ..
                } = state.load(mem, 0, 1)
                {
                    mention |= offset == reply.mention as i64;
                    show_toggle |= offset == reply.show_toggle as i64;
                }
            }
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    match (channel, none) {
        (Some(channel), Some(none)) if mention && show_toggle => Ok(Layout { reply, none, channel }),
        _ => Err("does not take a reply for the pane's channel".to_owned()),
    }
}

fn functions_calling(image: &Image, target: usize) -> Vec<(usize, usize)> {
    let mut functions: Vec<_> = image
        .callers(target)
        .into_iter()
        .filter_map(|site| image.function_bounds(site))
        .collect();
    functions.sort_unstable();
    functions.dedup();
    functions
}

fn locate(image: &Image) -> Result<Found, String> {
    let named = functions_referencing(image, b"show_mention_toggle");
    let (save, reply) = choose(named, Survivors::One, |function| {
        let bounds = image.function_bounds(function).ok_or("has no bounds")?;
        Ok((function, reply_saved_by(image, bounds)?))
    })
    .named("saved reply")?;
    let openers = functions_calling(image, save)
        .into_iter()
        .flat_map(|(store, _)| functions_calling(image, store));
    let (entry, layout) = choose(openers, Survivors::One, |bounds| {
        Ok((bounds.0, opened_by(image, bounds, reply)?))
    })
    .named("opened reply")?;
    Ok(Found { entry, layout })
}

/// # Safety
///
/// `pane` is the chat pane and `reply` the pending reply it was called with, laid out as `layout` says.
unsafe fn ask(layout: &Layout, pane: *const u8, reply: *mut u8) {
    let Reply {
        message,
        author,
        mention,
        show_toggle,
    } = layout.reply;
    // SAFETY: the caller's promise.
    let (channel, message, author, flags) = unsafe {
        if reply.cast::<i64>().read() == layout.none || pane.add(layout.channel).cast::<u32>().read() != 1 {
            return;
        }
        (
            pane.add(layout.channel + 8).cast::<u64>().read(),
            reply.add(message).cast::<u64>().read(),
            reply.add(author).cast::<u64>().read(),
            [reply.add(mention).read(), reply.add(show_toggle).read()],
        )
    };
    let ids = [channel, message, author];
    if !ids.into_iter().all(extensions::is_snowflake) || flags.iter().any(|&flag| flag > 1) {
        return;
    }
    let data = json!({
        "channel_id": channel.to_string(),
        "message_id": message.to_string(),
        "author_id": author.to_string(),
        "mention": flags[0] == 1,
        "show_toggle": flags[1] == 1,
    });
    let Some(Verdict::Replace(answer)) = gateway::local(EVENT, data.to_string()) else {
        return;
    };
    let Ok(answer) = serde_json::from_str::<Json>(&answer) else {
        return;
    };
    for (at, name) in [(mention, "mention"), (show_toggle, "show_toggle")] {
        if let Some(flag) = answer[name].as_bool() {
            // SAFETY: the caller's promise. The pane owns the reply and has not read the flag yet.
            unsafe { reply.add(at).write(flag.into()) };
        }
    }
}

extern "C-unwind" fn detour(pane: *const u8, reply: *mut u8, cx: usize) {
    if ASKING.load(Ordering::Relaxed)
        && let Some(layout) = LAYOUT.get()
    {
        // SAFETY: Phoenix calls this with its pane and a reply, and the locator read the layout out of this function.
        let asked = std::panic::catch_unwind(|| unsafe { ask(layout, pane, reply) });
        if asked.is_err() {
            crate::log("reply_mention: asking the plugins panicked, the reply opens as Phoenix made it");
        }
    }
    // SAFETY: set before the entry is patched.
    let original: Entry = unsafe { std::mem::transmute(TRAMPOLINE.load(Ordering::Acquire)) };
    original(pane, reply, cx);
}

pub fn install(image: &Image) -> String {
    let Found { entry, layout } = match locate(image) {
        Ok(found) => found,
        Err(err) => return format!("reply_mention: {err}"),
    };
    if let Err(refusal) = arguments::forwards(image, entry, ARGUMENTS) {
        return refusal.describe("reply_mention: entry");
    }
    LAYOUT.get_or_init(|| layout);
    // SAFETY: entry starts the function the locator read the layout from, and the detour forwards every argument
    // it takes.
    if let Err(err) = unsafe { Hook::install(entry, detour as *const () as usize, &TRAMPOLINE) } {
        return format!("reply_mention: hook failed: {err}");
    }
    natives::register("askBeforeReply", |args| {
        let enabled = args[0].as_bool().ok_or("askBeforeReply expects a boolean")?;
        ASKING.store(enabled, Ordering::Relaxed);
        Ok(Json::Null)
    });
    format!("reply_mention: hooked at {entry:#x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::{Offset, Pins};

    #[test]
    fn locates_where_the_pane_opens_a_reply() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let Found { entry, layout } = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
            assert_eq!(arguments::forwards(&image, entry, ARGUMENTS), Ok(()), "{variable}");
            let mut pins = Pins::open(&image, "reply_mention");
            pins.address("entry", entry);
            pins.pin("message_offset", Offset(layout.reply.message));
            pins.pin("author_offset", Offset(layout.reply.author));
            pins.pin("mention_offset", Offset(layout.reply.mention));
            pins.pin("show_toggle_offset", Offset(layout.reply.show_toggle));
            pins.pin("pane_channel_offset", Offset(layout.channel));
            assert_eq!(layout.none, -1, "{variable}");
        }
    }
}
