use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::patches::locate::functions_referencing;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Operand};

const EVENT: &str = "equicord:notification-title";
const CONTENT_SIZE: u64 = 176;
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn locate(image: &Image) -> Option<(usize, usize)> {
    let formatters = functions_referencing(image, b"NOTIFICATION_BODY_ATTACHMENT");
    let stickers = functions_referencing(image, b"STICKER_NOTIFICATION_BODY");
    let mut both = formatters.intersection(&stickers);
    let &formatter = both.next()?;
    if both.next().is_some() || crate::utils::arguments::forwards(image, formatter, 5).is_err() {
        return None;
    }
    let output_reg = flow::output_register(crate::utils::arguments::abi(image).ok()?);
    let mut absent = false;
    let mut content = false;
    flow::walk_with_output::<()>(image, formatter, image.function_bounds(formatter)?.1, |i, state| {
        if let Op::Store { mem, size: 8, src, .. } = i.op {
            absent |= state.address(mem, 0) == Value::Output && state.operand(src) == Value::Constant(u64::MAX);
        }
        content |= matches!(i.op, Op::Call(_))
            && state.argument(0) == Value::Output
            && matches!(state.argument(1), Value::Stack(_))
            && state.argument(2) == Value::Constant(CONTENT_SIZE);
        ControlFlow::Continue(())
    });
    if !absent || (!image.arm64 && !content) {
        return None;
    }
    let mut sites = functions_referencing(image, b"MISSED_CALL_NOTIFICATION")
        .into_iter()
        .flat_map(|dispatch| image.branches_of(dispatch, Callees::CODE_CALLS))
        .filter_map(|(site, target)| (target == formatter).then_some(site));
    let site = sites.next()?;
    if sites.next().is_some() {
        return None;
    }
    let (start, end) = image.function_bounds(site)?;
    let mut output = None;
    let mut capacity = None;
    let mut checked = false;
    let mut copied = [false; CONTENT_SIZE as usize / 16];
    flow::walk(image, start, end, |i, state| {
        if i.at == site
            && let Value::Stack(out) = state.value(output_reg)
        {
            output = Some(out);
        } else if let Some(out) = output {
            if image.arm64 {
                if let Op::Load { dst, mem, size: 8, .. } = i.op
                    && state.address(mem, 0) == Value::Stack(out)
                {
                    capacity = Some((i.at + 4, dst));
                }
                if let Op::Compare {
                    lhs: Operand::Reg(reg),
                    rhs: Operand::Imm(-1),
                } = i.op
                {
                    checked |= capacity == Some((i.at, reg));
                }
                if checked
                    && let Op::Load {
                        mem, size: 16, pair, ..
                    } = i.op
                {
                    for extra in [0, 16].into_iter().take(1 + usize::from(pair.is_some())) {
                        if let Value::Stack(at) = state.address(mem, extra)
                            && (at - out) % 16 == 0
                            && let Some(chunk) = copied.get_mut(((at - out) / 16) as usize)
                        {
                            *chunk = true;
                        }
                    }
                }
                if matches!(i.op, Op::Call(_)) {
                    return ControlFlow::Break(copied.iter().all(|&chunk| chunk));
                }
                return ControlFlow::Continue(());
            }
            let out = Value::Stack(out);
            match i.op {
                Op::Compare {
                    lhs: Operand::Mem(mem),
                    rhs: Operand::Imm(-1),
                } => checked = state.address(mem, 0) == out,
                Op::Call(_) => {
                    return ControlFlow::Break(
                        checked && state.argument(1) == out && state.argument(2) == Value::Constant(CONTENT_SIZE),
                    );
                }
                _ => {}
            }
        }
        ControlFlow::Continue(())
    })?
    .then_some((site, formatter))
}

type Format = extern "C-unwind" fn(*mut [usize; 3], usize, usize, usize, u32) -> *mut [usize; 3];

extern "C-unwind" fn format(
    out: *mut [usize; 3],
    state: usize,
    message: usize,
    context: usize,
    flags: u32,
) -> *mut [usize; 3] {
    // SAFETY: install saves the verified five-argument formatter before replacing its call.
    let original: Format = unsafe { std::mem::transmute(crate::plugin_api::sret_target!(ORIGINAL)) };
    let result = original(out, state, message, context, flags);
    let _ = std::panic::catch_unwind(|| {
        if out.is_null() || (cfg!(target_arch = "x86_64") && result != out) {
            return;
        }
        // SAFETY: only the first word is initialized when the formatter returns None.
        let capacity = unsafe { out.cast::<usize>().read() };
        if capacity > isize::MAX as usize {
            return;
        }
        // SAFETY: a present result begins with a complete Phoenix String header.
        let [_, ptr, len] = unsafe { out.read() };
        if ptr == 0 || len > capacity {
            return;
        }
        let Some(data) = super::message_alerts::current::request(EVENT) else {
            return;
        };
        let Some(title) = data["title"].as_str().filter(|s| !s.is_empty() && !s.contains('\0')) else {
            return;
        };
        // SAFETY: the first field of the initialized content is the owned title, before the caller moves it.
        unsafe { crate::patches::gateway::replace_phoenix_string(out, title) };
    });
    result
}

pub(crate) fn install(image: &Image) -> String {
    let Some((site, formatter)) = locate(image) else {
        return "notification_title: message formatter not found".into();
    };
    match crate::utils::hook::replace_direct_call(
        image,
        site,
        formatter,
        crate::plugin_api::sret_entry!(format),
        || {
            ORIGINAL.store(formatter, Ordering::Release);
            Ok(())
        },
    ) {
        Ok(()) => format!("notification_title: hooked at {site:#x}"),
        Err(err) => format!("notification_title: {err}"),
    }
}

#[test]
fn notification_title_only_uses_the_current_message_alert() {
    use super::message_alerts::current::Scope;
    use crate::api::gateway::{self, Verdict};
    use serde_json::{Value as Json, json};

    extern "C-unwind" fn original(
        out: *mut [usize; 3],
        state: usize,
        message: usize,
        context: usize,
        flags: u32,
    ) -> *mut [usize; 3] {
        assert_eq!((state, message, context, flags), (1, 2, 3, 4));
        out
    }
    let (send, receive) = std::sync::mpsc::channel();
    let handler = gateway::before(gateway::Owner::new(), EVENT, move |_, data| {
        send.send(serde_json::from_str::<Json>(data).unwrap()).unwrap();
        Verdict::Pass
    });
    ORIGINAL.store(crate::plugin_api::sret_entry!(original), Ordering::Release);
    let mut title = [0, 1, 0];
    let out = &raw mut title;
    assert_eq!(format(out, 1, 2, 3, 4), out);
    {
        let _outer = Scope::enter(10, 20);
        {
            let _inner = Scope::enter(30, 40);
            format(&mut [usize::MAX, 0, 0], 1, 2, 3, 4);
            format(&mut [0, 0, 0], 1, 2, 3, 4);
            format(&mut [0, 1, 2], 1, 2, 3, 4);
            format(out, 1, 2, 3, 4);
        }
        format(out, 1, 2, 3, 4);
    }
    format(out, 1, 2, 3, 4);
    ORIGINAL.store(0, Ordering::Release);
    gateway::remove(handler);
    assert_eq!(title, [0, 1, 0]);
    assert_eq!(
        receive.try_iter().collect::<Vec<_>>(),
        [
            json!({"channelId":"30","messageId":"40"}),
            json!({"channelId":"10","messageId":"20"})
        ]
    );
}

#[test]
fn locates_notification_title_formatter() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_mem, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, formatter) = locate(&image).expect(variable);
        let mut pins = crate::utils::pins::Pins::open(&image, "notification_title");
        pins.address("site", site);
        pins.address("format", formatter);
    }
}
