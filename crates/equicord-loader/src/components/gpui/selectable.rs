use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use super::{Div, Gpui};
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Operand, Target};

pub(super) static CHILD: OnceLock<usize> = OnceLock::new();

pub(super) fn locate(image: &Image) -> Option<usize> {
    let mut candidates = BTreeSet::new();
    for (start, end) in image.functions_in_file(b"mana-gpui/src/components/selectable.rs") {
        if image.branches(start, end, Callees::CALLS).len() != 1 {
            continue;
        }
        let mut empty = None;
        let mut element = None;
        let mut halves = [false; 2];
        flow::walk::<()>(image, start, end, |ins, state| {
            match ins.op {
                Op::Store {
                    mem,
                    size: 8,
                    src: Operand::Imm(0),
                    ..
                } => {
                    if let Value::Stack(at) = state.address(mem, 0) {
                        empty = Some(at);
                    }
                }
                Op::Call(Target::Direct(_)) if state.argument(1) == Value::Argument(1) => {
                    if let Value::Stack(out) = state.argument(0)
                        && empty == Some(out + 32)
                    {
                        element = Some(out);
                    }
                }
                Op::Store {
                    mem,
                    size: 16,
                    src: Operand::Reg(src),
                    ..
                } => {
                    if let Some(out) = element
                        && let Value::Offset {
                            from: Holder::Argument(0),
                            offset: dest @ (40 | 56),
                        } = state.address(mem, 0)
                        && let Value::Loaded {
                            from: Holder::Stack,
                            offset,
                            ..
                        } = state.value(src)
                        && offset == out + dest - 40
                    {
                        halves[((dest - 40) / 16) as usize] = true;
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
        if halves != [true, true] {
            continue;
        }
        for site in image.call_refs(start) {
            let Some((_, limit)) = image.function_bounds(site) else {
                continue;
            };
            let Some(&(_, child)) = image.branches(site, limit.min(site + 64), Callees::CALLS).get(1) else {
                continue;
            };
            let Some((_, stop)) = image.function_bounds(child) else {
                continue;
            };
            let mut calls = Vec::new();
            let mut into_any = None;
            flow::walk::<()>(image, child, stop, |ins, state| {
                if let Op::Call(Target::Direct(callee)) = ins.op {
                    into_any.get_or_insert(callee);
                    calls.push((state.argument(0), state.argument(1), state.argument(2)));
                }
                ControlFlow::Continue(())
            });
            if !matches!(
                calls.as_slice(),
                [
                    (Value::Stack(_), Value::Argument(2), _),
                    (Value::Argument(1), Value::Stack(_), _),
                    (Value::Argument(0), Value::Argument(1), Value::Constant(n))
                ]
                if *n == size_of::<Div>() as u64
            ) || arguments::forwards(image, child, 3).is_err()
            {
                continue;
            }
            let Some((convert, end)) = into_any.and_then(|at| image.function_bounds(at)) else {
                continue;
            };
            let copied = flow::walk(image, convert, end, |ins, state| {
                if let Op::Copy { src, count, size, .. } = ins.op
                    && state.value(src) == Value::Argument(1)
                    && let Value::Constant(words) = state.value(count)
                {
                    return ControlFlow::Break(words.checked_mul(u64::from(size)));
                }
                ControlFlow::Continue(())
            });
            if copied == Some(Some(72)) {
                candidates.insert(child);
            }
        }
    }
    let mut matches = candidates.into_iter();
    let child = matches.next()?;
    matches.next().is_none().then_some(child)
}

impl Gpui {
    pub(crate) fn selectable(&self, block: Div) -> Div {
        let Some(&child) = CHILD.get() else { return block };
        let mut wrapper = [0u64; 9];
        self.into_any(block, wrapper[5..].as_mut_ptr().cast());
        let mut parent = self.div();
        let mut out = Div([0; 0x88]);
        // SAFETY: Phoenix moves the optional selection state and child AnyElement into the parent Div.
        unsafe {
            let append: extern "C-unwind" fn(*mut Div, *mut Div, *mut u64) = std::mem::transmute(child);
            append(&mut out, &mut parent, wrapper.as_mut_ptr());
        }
        out
    }
}

#[test]
fn locates_selectable_child() {
    let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
    };
    let mut pins = crate::utils::pins::Pins::open(&image, "gpui.selectable");
    pins.address("child", locate(&image).unwrap());
}
