use std::cell::Cell;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook::{Hook, replace_direct_call};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Cond, Op, Target};

static BUILDER: AtomicUsize = AtomicUsize::new(0);
static PALETTE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static USER: Cell<u64> = const { Cell::new(0) };
}

fn locate(image: &Image, user: usize, fields: (usize, usize)) -> Option<(usize, usize, usize)> {
    let modal = super::function_using(image, b"restricted-profile-gate").ok()?;
    let banner = super::function_using(image, b"profile-banner-host").ok()?;
    let output = flow::output_register(arguments::abi(image).ok()?);
    let first = usize::from(!image.arm64);
    let mut builds = Vec::new();
    let mut inputs = Vec::new();
    flow::walk_with_output::<()>(image, modal, image.function_bounds(modal)?.1, |i, state| {
        if let Op::Call(Target::Direct(target)) = i.op
            && let Value::Stack(out) = state.value(output)
            && let Value::Argument(card) = state.argument(first)
        {
            if target == banner {
                inputs.push((state.argument(first + 1), card));
            } else {
                builds.push((Value::Stack(out), card, target));
            }
        }
        ControlFlow::Continue(())
    });
    builds.retain(|&(out, card, _)| inputs.contains(&(out, card)));
    let &[(_, _, builder)] = builds.as_slice() else {
        return None;
    };
    arguments::forwards(image, builder, first + 3).ok()?;
    let mut reads_user = false;
    let mut rgb = false;
    let mut mode = false;
    let mut call = None;
    let mut candidates = Vec::new();
    flow::walk_with_output::<()>(image, builder, image.function_bounds(builder)?.1, |i, state| {
        match i.op {
            Op::Load { mem, size: 8, .. } => {
                reads_user |= state.address(mem, 0)
                    == Value::Offset {
                        from: Holder::Argument(0),
                        offset: user as i64,
                    };
            }
            Op::Store { mem, size, .. } => {
                if let Value::Offset {
                    from: Holder::Output,
                    offset,
                } = state.address(mem, 0)
                {
                    rgb |= size == 8 && offset == fields.0 as i64;
                    mode |= size == 1 && offset == fields.1 as i64;
                }
            }
            Op::Call(target) => {
                let target = match target {
                    Target::Direct(addr) => Some(addr),
                    Target::Slot(slot) => image.slot(slot, Slots::InCode),
                    _ => None,
                };
                call = match (state.value(output), state.argument(first), target) {
                    (Value::Stack(out), Value::Stack(_), Some(target)) => Some((out, i.at, target)),
                    _ => None,
                };
            }
            Op::Load { mem, size: 1, .. } => {
                if let Value::Stack(at) = state.address(mem, 0)
                    && let Some((out, site, target)) = call
                    && at == out + 11
                    && (site..site + 16).contains(&i.at)
                {
                    candidates.push((site, target));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    });
    if !reads_user || !rgb || !mode {
        return None;
    }
    candidates.retain(|&(_, target)| {
        let selector = if image.arm64 {
            crate::patches::locate::follow_tail_branches(image, target)
        } else {
            target
        };
        let Some((start, end)) = image.function_bounds(selector) else {
            return false;
        };
        let mut absent = None;
        flow::walk_with_output(image, start, end, |i, state| {
            if let Op::Branch(skip) = i.op
                && let Some(flow::Test {
                    lhs:
                        Value::Loaded {
                            from: Holder::Argument(0),
                            offset: 0,
                            size,
                        },
                    rhs: Value::Constant(tag),
                    cond: Cond::Equal,
                    and,
                    ..
                }) = state.test(i)
                && (size, tag, and) == if image.arm64 { (4, 1, true) } else { (1, 0, false) }
            {
                absent = skip.checked_add(if image.arm64 { 4 } else { 0 });
            }
            if Some(i.at) == absent
                && let Op::Store { mem, size: 1, src, .. } = i.op
                && state.operand(src) == Value::Constant(2)
                && state.address(mem, 0)
                    == (Value::Offset {
                        from: Holder::Output,
                        offset: 11,
                    })
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        })
        .is_some()
    });
    let &[(site, target)] = candidates.as_slice() else {
        return None;
    };
    arguments::forwards(image, target, first + 5).ok()?;
    Some((builder, site, target))
}

extern "C-unwind" fn build(out: *mut u8, card: usize, a: usize, cx: usize) -> *mut u8 {
    type Build = extern "C-unwind" fn(*mut u8, usize, usize, usize) -> *mut u8;
    // SAFETY: The verified four-argument builder trampoline is published before entry.
    let original: Build = unsafe { std::mem::transmute(sret_target!(BUILDER)) };
    let previous = USER.replace(super::card_user(card));
    let result = original(out, card, a, cx);
    USER.set(previous);
    result
}

extern "C-unwind" fn palette(out: *mut u8, colors: *const u32, base: u32, a: u8, b: u8, c: u8) -> *mut u8 {
    type Palette = extern "C-unwind" fn(*mut u8, *const u32, u32, u8, u8, u8) -> *mut u8;
    // SAFETY: The call replacement saves the verified six-argument palette selector.
    let original: Palette = unsafe { std::mem::transmute(sret_target!(PALETTE)) };
    if crate::api::state::hide_profile_theme(USER.get()) {
        return original(out, [0u32; 3].as_ptr(), base, a, b, c);
    }
    original(out, colors, base, a, b, c)
}

pub(super) fn install(image: &Image, bodies: &super::ProfileBodies) {
    let Some(fields) = super::theme_fields(image, bodies.popout_any) else {
        return;
    };
    #[cfg(target_arch = "x86_64")]
    let _ = super::THEME_FIELDS.set(fields);
    let Some((builder, site, target)) = locate(image, bodies.card_user, fields) else {
        crate::log("NoProfileThemes: profile palette not found");
        return;
    };
    // SAFETY: The builder reads the located card user and writes both profile color fields.
    let hook = unsafe { Hook::install(builder, sret_entry!(build), &BUILDER) };
    if let Err(err) = hook.and_then(|_| {
        replace_direct_call(image, site, target, sret_entry!(palette), || {
            PALETTE.store(target, Ordering::Release);
            Ok(())
        })
    }) {
        crate::log(&format!("NoProfileThemes: {err}"));
    }
}

#[test]
fn no_profile_themes_uses_the_profile_palette() {
    use crate::utils::image::Callees;

    for env in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_mem, image)) = crate::utils::image::testing::load(env) else {
            continue;
        };
        let bodies = super::locate_profile_bodies(&image).unwrap();
        let fields = super::theme_fields(&image, bodies.popout_any).unwrap();
        let (builder, site, target) = locate(&image, bodies.card_user, fields).unwrap();
        let popout = super::function_using(&image, b"profile popout shown").unwrap();
        assert!(
            image
                .callees(popout, Callees::CALLS)
                .into_iter()
                .any(|child| image.callees(child, Callees::CALLS).contains(&builder))
        );
        let mut pins = crate::utils::pins::Pins::open(&image, "no_profile_themes");
        pins.address("builder", builder);
        pins.address("call", site);
        pins.address("palette", target);
        assert!(locate(&image, bodies.card_user, (fields.0 + 1, fields.1)).is_none());
    }
}
