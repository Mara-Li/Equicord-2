use std::collections::HashSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Hook, Image, OUTSIDE_CODE_CALLS, unwrap_tail};
use crate::api::settings_model;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::ops::Op;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub(super) fn locate(image: &Image, message: usize) -> Result<usize, String> {
    let output = flow::output_register(arguments::abi(image).map_err(|e| e.describe("quick reactions"))?);
    let mut callers = image.call_refs(message).into_iter().filter_map(|site| {
        let (start, _) = image.function_bounds(site)?;
        Some(
            image
                .branches(start, site, OUTSIDE_CODE_CALLS)
                .into_iter()
                .map(|(_, target)| target)
                .collect::<HashSet<_>>(),
        )
    });
    let Some(mut common) = callers.next() else {
        return Err("message menu callers missing".into());
    };
    for targets in callers {
        common.retain(|target| targets.contains(target));
    }
    let mut matches = HashSet::new();
    for header in common {
        let Some((start, end)) = image.function_bounds(header) else {
            continue;
        };
        if end - start > 0x400 {
            continue;
        }
        for wrapper in image.callees(header, OUTSIDE_CODE_CALLS) {
            let wrapper = unwrap_tail(image, wrapper);
            let Some((start, end)) = image.function_bounds(wrapper) else {
                continue;
            };
            if end - start > 0x100 {
                continue;
            }
            let calls = image.branches(start, end, OUTSIDE_CODE_CALLS);
            let [(_, _), (site, collect)] = calls[..] else { continue };
            let takes_four = flow::walk_with_output(image, start, end, |ins, state| {
                if ins.at == site
                    && state.value(output) == Value::Output
                    && let Value::Stack(at) = state.argument(usize::from(!image.arm64))
                    && state.pointee(Value::Stack(at + 32)) == Value::Constant(4)
                {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            });
            if takes_four.is_none() || image.only_caller(collect) != Some(site) {
                continue;
            }
            let Some((start, end)) = image.function_bounds(collect) else {
                continue;
            };
            let mut limit = false;
            let mut stride = false;
            flow::walk_with_output::<()>(image, start, end, |ins, state| {
                match ins.op {
                    Op::Load { mem, size: 8, .. } => {
                        limit |= state.load(mem, 0, 8)
                            == Value::Loaded {
                                from: Holder::Argument(0),
                                offset: 32,
                                size: 8,
                            }
                    }
                    Op::Add { imm: 120, .. } => stride = true,
                    _ => {}
                }
                ControlFlow::Continue(())
            });
            if limit && stride {
                matches.insert(collect);
            }
        }
    }
    if matches.len() != 1 {
        return Err(format!("found {} quick reaction collectors", matches.len()));
    }
    Ok(matches.into_iter().next().unwrap())
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn entry() {
    core::arch::naked_asm!("mov x1, x0", "mov x0, x8", "b {}", sym collect);
}

#[cfg(not(target_arch = "aarch64"))]
use self::collect as entry;

fn update_limit(limit: &mut usize) {
    if *limit != 4 {
        return;
    }
    settings_model::with_read(|settings| {
        if settings
            .get("plugins.MoreQuickReactions.enabled")
            .and_then(|v| v.as_bool())
            != Some(true)
        {
            return;
        }
        let number = |key: &str, default: usize| {
            settings
                .get(key)
                .and_then(|v| v.as_f64())
                .map_or(default, |n| n as usize)
        };
        *limit = number("plugins.MoreQuickReactions.reactionCount", 5).min(42);
        if settings
            .get("plugins.MoreQuickReactions.scroll")
            .and_then(|v| v.as_bool())
            == Some(false)
        {
            let columns = number("plugins.MoreQuickReactions.columns", 4).clamp(1, 12);
            let rows = number("plugins.MoreQuickReactions.rows", 2).clamp(1, 16);
            *limit = (*limit).min(columns * rows);
        }
    });
}

unsafe extern "C-unwind" fn collect(out: usize, iter: *mut usize) -> usize {
    let original = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the only caller passes a fresh Take<IntoIter> with the count after the four iterator words.
    update_limit(unsafe { &mut *iter.add(4) });
    #[cfg(target_arch = "aarch64")]
    unsafe {
        crate::utils::arm64::call_sret(original, out as *mut u8, [iter as usize, 0, 0, 0, 0, 0, 0, 0]);
        out
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let call: extern "C-unwind" fn(usize, *mut usize) -> usize = unsafe { std::mem::transmute(original) };
        call(out, iter)
    }
}

pub(super) fn install(image: &Image, message: usize) -> Result<(), String> {
    let target = locate(image, message)?;
    let hook = unsafe { Hook::install(target, entry as *const () as usize, &ORIGINAL) }?;
    std::mem::forget(hook);
    Ok(())
}

#[test]
fn quick_reaction_count_respects_the_visible_grid_without_scrolling() {
    use serde_json::json;
    let _home = settings_model::tests::Home::new("quick-reactions");
    let mut previous = Default::default();
    settings_model::tests::swap_store(&mut previous);
    let count = |mut n| {
        update_limit(&mut n);
        n
    };
    assert_eq!(count(4), 4);
    settings_model::set("plugins.MoreQuickReactions.enabled", true);
    assert_eq!(count(4), 5);
    assert_eq!(count(3), 3);
    settings_model::put("plugins.MoreQuickReactions.reactionCount", json!(500));
    assert_eq!(count(4), 42);
    settings_model::set("plugins.MoreQuickReactions.scroll", false);
    settings_model::put("plugins.MoreQuickReactions.columns", json!(3));
    assert_eq!(count(4), 6);
    settings_model::put("plugins.MoreQuickReactions.reactionCount", json!(0));
    assert_eq!(count(4), 0);
    settings_model::set("plugins.MoreQuickReactions.enabled", false);
    assert_eq!(count(4), 4);
    settings_model::tests::swap_store(&mut previous);
}
