use std::collections::BTreeSet;
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use super::locate::functions_referencing;
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Branch, Callees, Image, Slots};
use crate::utils::ops::{Op, Target};

struct Effect {
    new: usize,
    into_any: usize,
}

static EFFECT: OnceLock<Effect> = OnceLock::new();

fn locate(image: &Image) -> Result<Effect, String> {
    let abi = arguments::abi(image).map_err(|e| e.describe("content warning"))?;
    let first = usize::from(abi != Abi::Arm64);
    let methods = functions_referencing(image, b"mana_gpui::components::render_effects::Effected");
    let slots = methods
        .into_iter()
        .flat_map(|method| {
            image
                .call_refs(method)
                .into_iter()
                .chain(image.through_slots(method, Branch::CallOrJump))
        })
        .flat_map(|site| image.pointer_refs(image.function_start(site).unwrap_or(site)))
        .collect::<BTreeSet<_>>();
    let mut pairs = BTreeSet::new();
    for &slot in &slots {
        let table = slot - 0x38;
        if !slots.contains(&(table + 0x28))
            || image.read_uint(table + 8, 8) != Some(0x120)
            || image.read_uint(table + 16, 8) != Some(8)
        {
            continue;
        }
        for reference in image.lea_refs(table) {
            let Some((boxed, end)) = image.function_bounds(reference) else {
                continue;
            };
            let mut size = false;
            let mut output = false;
            flow::walk_with_output::<()>(image, boxed, end, |ins, state| {
                match ins.op {
                    Op::Call(_)
                        if matches!(state.argument(0), Value::Stack(_))
                            && state.argument(1) == Value::Argument(0)
                            && state.argument(2) == Value::Constant(size_of::<Builder>() as u64) =>
                    {
                        size = true
                    }
                    Op::Load { mem, size: 8, .. }
                        if image.arm64
                            && state.address(mem, 0)
                                == (Value::Offset {
                                    from: Holder::Argument(0),
                                    offset: 0xb0,
                                }) =>
                    {
                        size = true
                    }
                    Op::Store { mem, size: 8, pair, .. }
                        if state.address(mem, i64::from(pair.is_some()) * 8)
                            == (Value::Offset {
                                from: Holder::Output,
                                offset: 24,
                            }) =>
                    {
                        output = true
                    }
                    _ => {}
                }
                ControlFlow::Continue(())
            });
            if !size || !output {
                continue;
            }
            for site in image.callers(boxed) {
                let Some((start, end)) = image.function_bounds(site) else {
                    continue;
                };
                let mut previous = None;
                let pair = flow::walk(image, start, end, |ins, state| {
                    if ins.at == site {
                        return ControlFlow::Break((previous, state.argument(first)));
                    }
                    if let Op::Call(target) = ins.op {
                        let target = match target {
                            Target::Direct(to) => Some(to),
                            Target::Slot(slot) => image.slot(slot, Slots::InCode),
                            _ => None,
                        };
                        previous = target.map(|to| (to, state.value(flow::output_register(abi))));
                    }
                    ControlFlow::Continue(())
                });
                let Some((Some((new, Value::Stack(out))), Value::Stack(child))) = pair else {
                    continue;
                };
                if out == child {
                    pairs.insert((new, boxed));
                }
            }
        }
    }
    pairs.retain(|&(new, _)| {
        let Some((_, end)) = image.function_bounds(new) else {
            return false;
        };
        let Some(&(call, copy)) = image.branches_of(new, Callees::DIRECT_AND_SLOT_CALLS).first() else {
            return false;
        };
        let mut copied = [false; 2];
        let returns = flow::walk_with_output(image, copy, copy + 32, |ins, state| {
            match ins.op {
                Op::Load { size: 16, .. } | Op::Move { .. } => {}
                Op::Store {
                    src,
                    mem,
                    pair,
                    size: 16,
                } => {
                    for (index, value) in [Some(state.operand(src)), pair.map(|reg| state.value(reg))]
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        let offset = match state.address(mem, index as i64 * 16) {
                            Value::Output => 0,
                            Value::Offset {
                                from: Holder::Output,
                                offset: 16,
                            } => 16,
                            _ => return ControlFlow::Break(false),
                        };
                        copied[offset as usize / 16] = value
                            == Value::Loaded {
                                from: Holder::Argument(0),
                                offset,
                                size: 16,
                            };
                    }
                }
                Op::Return => return ControlFlow::Break(true),
                _ => return ControlFlow::Break(false),
            }
            ControlFlow::Continue(())
        });
        if returns != Some(true) || copied != [true; 2] {
            return false;
        }
        let mut moves_child = false;
        let mut fields = BTreeSet::new();
        flow::walk_with_output::<()>(image, new, end, |ins, state| {
            if ins.at == call
                && state.argument(first) == Value::Argument(0)
                && matches!(state.value(flow::output_register(abi)), Value::Stack(_))
            {
                moves_child = true;
            }
            if let Op::Store { mem, size, .. } = ins.op
                && let Value::Offset {
                    from: Holder::Output,
                    offset,
                } = state.address(mem, 0)
            {
                fields.insert((offset, size));
            }
            ControlFlow::Continue(())
        });
        moves_child
            && [(0x70, 16), (0xa0, 4), (0xa4, 4), (0xa8, 8), (0xb0, 4), (0xb4, 1)]
                .iter()
                .all(|field| fields.contains(field))
    });
    let [(new, into_any)] = pairs.into_iter().collect::<Vec<_>>()[..] else {
        return Err("missing unique Effected builder for message rows".into());
    };
    for target in [new, into_any] {
        arguments::forwards(image, target, first + 1).map_err(|e| e.describe("message effect"))?;
    }
    Ok(Effect { new, into_any })
}

pub fn install(image: &Image) -> String {
    match locate(image) {
        Ok(effect) => {
            let _ = EFFECT.set(effect);
            "ContentWarning: native blur".into()
        }
        Err(err) => format!("ContentWarning: {err}"),
    }
}

pub(crate) fn blur(child: [u64; 4]) -> Option<[u64; 4]> {
    Some(wrap(EFFECT.get()?, child))
}

#[repr(C)]
struct Builder {
    fields: MaybeUninit<[u32; 41]>,
    radius: f32,
    tail: MaybeUninit<[u64; 2]>,
}

#[repr(C)]
struct Element([u64; 4]);

fn wrap(effect: &Effect, mut child: [u64; 4]) -> [u64; 4] {
    // SAFETY: the checked builder moves the child, then the boxer consumes the 184-byte result once.
    unsafe {
        let new: extern "C-unwind" fn(*mut u64) -> Builder = std::mem::transmute(effect.new);
        let into_any: extern "C-unwind" fn(*mut Builder) -> Element = std::mem::transmute(effect.into_any);
        let mut builder = new(child.as_mut_ptr());
        builder.radius = 5.0;
        into_any(&mut builder).0
    }
}

#[test]
fn wraps_only_the_original_message_with_five_pixels_of_blur() {
    extern "C-unwind" fn new(child: *mut u64) -> Builder {
        let mut builder = Builder {
            fields: MaybeUninit::zeroed(),
            radius: 0.,
            tail: MaybeUninit::zeroed(),
        };
        // SAFETY: wrap supplies four words and the child begins at byte 112.
        unsafe {
            builder
                .fields
                .as_mut_ptr()
                .cast::<u32>()
                .add(28)
                .copy_from_nonoverlapping(child.cast::<u32>(), 8)
        };
        builder
    }
    extern "C-unwind" fn into_any(builder: *mut Builder) -> Element {
        // SAFETY: the test constructor initializes the whole builder, including the child.
        unsafe {
            let params = std::slice::from_raw_parts(builder.cast::<f32>().add(36), 10);
            assert_eq!(params, [0., 0., 0., 0., 0., 5., 0., 0., 0., 0.]);
            Element(builder.cast::<u64>().add(14).cast::<[u64; 4]>().read())
        }
    }
    assert_eq!(size_of::<Builder>(), 0xb8);
    assert_eq!(std::mem::offset_of!(Builder, radius), 0xa4);
    let effect = Effect {
        new: new as *const () as usize,
        into_any: into_any as *const () as usize,
    };
    let row = [1, 2, 3, 4];
    assert_eq!(wrap(&effect, row), row);
}

#[test]
fn locates_content_warning_effect() {
    for var in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(var) else {
            continue;
        };
        let effect = locate(&image).unwrap_or_else(|e| panic!("{var}: {e}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "content_warning");
        pins.address("new", effect.new);
        pins.address("into_any", effect.into_any);
    }
}
