use std::ops::ControlFlow;

use super::locate::OUTSIDE_DIRECT_AND_SLOT_CALLS;
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Callees, Image, Survivors, choose};
use crate::utils::ops::{self, Op, Reg};

pub(crate) fn verify_append(image: &Image, append: usize) -> Result<usize, String> {
    arguments::forwards(image, append, 2).map_err(|e| e.describe("Leyline child"))?;
    let (start, end) = image
        .function_bounds(append)
        .ok_or("missing Leyline child builder bounds")?;
    let [(make, make_mut), (push, _), ..] = image.branches(start, end, Callees::CODE_CALLS)[..] else {
        return Err("missing Leyline child append".into());
    };
    let entry = match image.calls_in(make_mut, make_mut + 5)[..] {
        [(at, target)] if at == make_mut => target,
        _ => make_mut,
    };
    if !image
        .functions_at_column(b"leyline/src/box_pool.rs", 47)
        .iter()
        .any(|&(at, _)| at == entry)
    {
        return Err("child builder does not use the Leyline box pool".into());
    }
    let returned = if image.arm64 { entry } else { make_mut };
    let mut parent = None;
    let mut appended = false;
    flow::walk(image, start, end, |insn, state| {
        if insn.at == make && state.pointee(state.argument(0)) == Value::Argument(0) {
            parent = Some(state.argument(0));
        }
        if insn.at == push
            && state.argument(0) == Value::Returned(Some(returned))
            && let Value::Stack(child) = state.argument(1)
            && state.pointee(Value::Stack(child)) == Value::Constant(0)
            && state.pointee(Value::Stack(child + 8)) == Value::Argument(1)
        {
            appended = true;
        }
        if appended
            && let Op::Load {
                dst: Reg(0),
                mem,
                size: 8,
                ..
            } = insn.op
            && Some(state.address(mem, 0)) == parent
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .ok_or("Leyline builder does not return the parent after appending a box")?;
    Ok(entry)
}

pub(crate) fn locate_drop_slow(image: &Image, make_mut: usize) -> Result<usize, String> {
    let targets = image
        .callees(make_mut, OUTSIDE_DIRECT_AND_SLOT_CALLS)
        .into_iter()
        .filter(|&at| {
            image.function_bounds(at).is_some_and(|(start, end)| {
                (0x30..0x80).contains(&(end - start))
                    && !image.callees(at, OUTSIDE_DIRECT_AND_SLOT_CALLS).is_empty()
                    && ops::code(image, start, end).iter().any(|insn| insn.op == Op::Return)
            })
        });
    choose(targets, Survivors::Agree, Ok).named("Leyline Rc drop_slow")
}

#[test]
fn profile_tabs_release_a_shared_box_on_its_last_reference() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static DROPS: AtomicUsize = AtomicUsize::new(0);
    extern "C-unwind" fn release(_: *mut usize) {
        DROPS.fetch_add(1, Ordering::Relaxed);
    }
    let mut strong = 2usize;
    let node = (&raw mut strong) as usize;
    let slow = release as *const () as usize;
    // SAFETY: the test substitutes the count and a callback that never reads the payload.
    unsafe {
        drop_node(slow, node);
        assert_eq!(strong, 1);
        assert_eq!(DROPS.load(Ordering::Relaxed), 0);
        drop_node(slow, node);
    }
    assert_eq!(strong, 0);
    assert_eq!(DROPS.load(Ordering::Relaxed), 1);
}

pub(crate) unsafe fn drop_node(drop_slow: usize, mut node: usize) {
    if node == 0 {
        return;
    }
    // SAFETY: `node` is an owned leyline `Rc` box whose strong count sits at offset 0; when it reaches 0,
    // `drop_slow(&mut node)` runs its drop glue and releases the box.
    unsafe {
        let strong = node as *mut usize;
        let next = strong.read().saturating_sub(1);
        strong.write(next);
        if next == 0 {
            let slow: extern "C-unwind" fn(*mut usize) = std::mem::transmute(drop_slow);
            slow(&mut node);
        }
    }
}
