use std::cell::Cell;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook::{Hook, replace_direct_call};
use crate::utils::image::Image;
use crate::utils::ops::{Cond, Op, Operand, Target};

static BUILDER: AtomicUsize = AtomicUsize::new(0);
static PALETTE: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static USER: Cell<u64> = const { Cell::new(0) };
}

fn locate(image: &Image, user: usize, fields: (usize, usize)) -> Option<(usize, usize, usize)> {
    let modal = super::function_using(image, b"restricted-profile-gate").ok()?;
    let banner = super::function_using(image, b"profile-banner-host").ok()?;
    let mut builds = Vec::new();
    let mut inputs = Vec::new();
    flow::walk_with_output::<()>(image, modal, image.function_bounds(modal)?.1, |i, state| {
        if let Op::Call(Target::Direct(target)) = i.op
            && let Value::Stack(out) = state.argument(0)
            && let Value::Argument(card) = state.argument(1)
        {
            if target == banner {
                inputs.push((state.argument(2), card));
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
    arguments::forwards(image, builder, 4).ok()?;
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
            Op::Call(Target::Direct(target)) => {
                call = match (state.argument(0), state.argument(1)) {
                    (Value::Stack(out), Value::Stack(_)) => Some((out, i.at, target)),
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
        let Some((start, end)) = image.function_bounds(target) else {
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
                            size: 1,
                        },
                    rhs: Value::Constant(0),
                    cond: Cond::Equal,
                    ..
                }) = state.test(i)
            {
                absent = Some(skip);
            }
            if Some(i.at) == absent
                && let Op::Store {
                    mem,
                    size: 1,
                    src: Operand::Imm(2),
                    ..
                } = i.op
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
    arguments::forwards(image, target, 6).ok()?;
    Some((builder, site, target))
}

extern "C-unwind" fn build(out: *mut u8, card: usize, a: usize, cx: usize) -> *mut u8 {
    type Build = extern "C-unwind" fn(*mut u8, usize, usize, usize) -> *mut u8;
    // SAFETY: The verified four-argument builder trampoline is published before entry.
    let original: Build = unsafe { std::mem::transmute(BUILDER.load(Ordering::Acquire)) };
    let previous = USER.replace(super::card_user(card));
    let result = original(out, card, a, cx);
    USER.set(previous);
    result
}

extern "C-unwind" fn palette(out: *mut u8, colors: *const u32, base: u32, a: u8, b: u8, c: u8) -> *mut u8 {
    type Palette = extern "C-unwind" fn(*mut u8, *const u32, u32, u8, u8, u8) -> *mut u8;
    // SAFETY: The call replacement saves the verified six-argument palette selector.
    let original: Palette = unsafe { std::mem::transmute(PALETTE.load(Ordering::Acquire)) };
    if crate::api::state::hide_profile_theme(USER.get()) {
        return original(out, [0u32; 3].as_ptr(), base, a, b, c);
    }
    original(out, colors, base, a, b, c)
}

pub(super) fn install(image: &Image, user: usize, fields: (usize, usize)) -> Result<(), String> {
    let (builder, site, target) = locate(image, user, fields).ok_or("profile palette not found")?;
    // SAFETY: The builder reads the located card user and writes both profile color fields.
    unsafe { Hook::install(builder, build as *const () as usize, &BUILDER)? };
    replace_direct_call(image, site, target, palette as *const () as usize, || {
        PALETTE.store(target, Ordering::Release);
        Ok(())
    })
}

#[test]
fn no_profile_themes_uses_the_profile_palette() {
    use crate::utils::image::Callees;

    let Some((_mem, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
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
