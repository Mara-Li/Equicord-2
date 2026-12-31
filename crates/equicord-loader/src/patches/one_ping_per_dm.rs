use std::collections::BTreeSet;
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::locate::functions_referencing;
use super::message_alerts::current;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Operand, Reg};

const EVENT: &str = "equicord:notification-sound";
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
#[derive(Clone, Copy)]
struct Plan {
    visual: MaybeUninit<[usize; 3]>,
    capacity: usize,
    name: MaybeUninit<*const u8>,
    len: MaybeUninit<usize>,
    delay: MaybeUninit<u64>,
    volume: MaybeUninit<f32>,
    flags: MaybeUninit<[u8; 4]>,
}

fn locate(image: &Image) -> Option<(usize, usize)> {
    let alerts = functions_referencing(image, b"message alert");
    let players = functions_referencing(image, b"notification sound: playing");
    let [alert] = alerts.into_iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    let [player] = players.into_iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    let mut fields = BTreeSet::new();
    let mut missing = false;
    flow::walk::<()>(image, player, image.function_bounds(player)?.1, |i, state| {
        if let Op::Compare {
            lhs: Operand::Mem(mem),
            rhs: Operand::Imm(-1),
        } = i.op
        {
            missing |= state.address(mem, 0)
                == Value::Offset {
                    from: Holder::Argument(0),
                    offset: 24,
                };
        }
        if let Op::Load { mem, size, .. } = i.op
            && let Value::Offset {
                from: Holder::Argument(0),
                offset,
            } = state.address(mem, 0)
        {
            fields.insert((offset, size));
        }
        ControlFlow::Continue(())
    });
    if !missing
        || ![(32, 8), (40, 8), (48, 8), (56, 4)]
            .iter()
            .all(|field| fields.contains(field))
    {
        return None;
    }
    let mut routes = image
        .branches_of(alert, Callees::CODE_CALLS)
        .into_iter()
        .filter(|&(_, target)| image.callees(target, Callees::CODE_CALLS).contains(&player));
    let (site, route) = routes.next()?;
    if routes.next().is_some() || crate::utils::arguments::forwards(image, route, 4).is_err() {
        return None;
    }
    let mut plan = None;
    let mut checked = false;
    flow::walk::<()>(image, alert, image.function_bounds(alert)?.1, |i, state| {
        if i.at == site
            && matches!(state.argument(0), Value::Stack(_))
            && let Value::Stack(input) = state.argument(1)
            && matches!(
                state.argument(2),
                Value::Loaded {
                    from: Holder::Stack,
                    size: 1,
                    ..
                }
            )
            && state.argument(3) == Value::Argument(5)
        {
            plan = Some(input);
        }
        if let Some(input) = plan
            && let Op::Compare {
                lhs: Operand::Mem(mem), ..
            } = i.op
        {
            checked |= state.address(mem, 0) == Value::Stack(input + 63);
        }
        ControlFlow::Continue(())
    });
    let mut output = false;
    let mut returned = false;
    flow::walk::<()>(image, route, image.function_bounds(route)?.1, |i, state| {
        if let Op::Store { mem, size: 1, .. } = i.op {
            output |= state.address(mem, 0)
                == Value::Offset {
                    from: Holder::Argument(0),
                    offset: 24,
                };
        }
        returned |= matches!(i.op, Op::Return) && state.value(Reg(0)) == Value::Argument(0);
        ControlFlow::Continue(())
    });
    (checked && output && returned).then_some((site, route))
}

type Route = extern "C-unwind" fn(*mut u8, *const Plan, u8, usize) -> *mut u8;

extern "C-unwind" fn route(out: *mut u8, input: *const Plan, desktop: u8, app: usize) -> *mut u8 {
    // SAFETY: install publishes the four-argument alert router before replacing its call.
    let original: Route = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let decision = std::panic::catch_unwind(|| current::request(EVENT)?["play"].as_bool()).unwrap_or(None);
    let Some(play) = decision.filter(|_| !input.is_null() && input.is_aligned()) else {
        return original(out, input, desktop, app);
    };
    // SAFETY: the caller lends the router a 64-byte plan. Inactive fields can be uninitialized.
    let mut plan = unsafe { input.read() };
    if play == (plan.capacity != usize::MAX) {
        return original(out, input, desktop, app);
    }
    let name;
    if play {
        name = String::from("message1");
        plan.capacity = name.capacity();
        plan.name.write(name.as_ptr());
        plan.len.write(name.len());
        plan.delay.write(0);
        plan.volume.write(1.0);
    } else {
        plan.capacity = usize::MAX;
    }
    original(out, &plan, desktop, app)
}

pub fn install(image: &Image) -> String {
    let Some((site, target)) = locate(image) else {
        return "one_ping_per_dm: message sound router not found".into();
    };
    match crate::utils::hook::replace_direct_call(image, site, target, route as *const () as usize, || {
        ORIGINAL.store(target, Ordering::Release);
        Ok(())
    }) {
        Ok(()) => format!("one_ping_per_dm: hooked at {site:#x}"),
        Err(err) => format!("one_ping_per_dm: {err}"),
    }
}

#[test]
fn sound_overrides_preserve_the_visual_alert_and_original_plan() {
    use crate::api::gateway::{self, Verdict};
    use serde_json::{Value as Json, json};

    extern "C-unwind" fn original(out: *mut u8, input: *const Plan, desktop: u8, app: usize) -> *mut u8 {
        assert_eq!(desktop, 1);
        // SAFETY: the fixture initializes the visual fields and keeps each active sound alive through the call.
        unsafe {
            let plan = &*input;
            assert_eq!(plan.visual.assume_init(), [1, 2, 3]);
            assert_eq!(plan.flags.assume_init(), [0, 1, 0, 1]);
            if app == 0 {
                assert_eq!(plan.capacity, usize::MAX);
            } else {
                assert_ne!(plan.capacity, usize::MAX);
                let name = std::slice::from_raw_parts(plan.name.assume_init(), plan.len.assume_init());
                if app == 1 {
                    assert_eq!(name, b"message1");
                    assert_eq!(plan.volume.assume_init(), 1.0);
                    assert_eq!(plan.delay.assume_init(), 0);
                } else {
                    assert_eq!(name, b"custom");
                    assert_eq!(plan.volume.assume_init(), 0.5);
                    assert_eq!(plan.delay.assume_init(), 42);
                }
            }
        }
        out
    }
    let handler = gateway::before(gateway::Owner::new(), EVENT, |_, raw| {
        let data: Json = serde_json::from_str(raw).unwrap();
        Verdict::Replace(json!({"play":data["messageId"]=="20"}).to_string())
    });
    ORIGINAL.store(original as *const () as usize, Ordering::Release);
    let mut plan = Plan {
        visual: MaybeUninit::new([1, 2, 3]),
        capacity: usize::MAX,
        name: MaybeUninit::uninit(),
        len: MaybeUninit::uninit(),
        delay: MaybeUninit::uninit(),
        volume: MaybeUninit::uninit(),
        flags: MaybeUninit::new([0, 1, 0, 1]),
    };
    let mut output = 0;
    let out = &raw mut output;
    assert_eq!(route(out, &plan, 1, 0), out);
    let _force = current::Scope::enter(10, 20);
    assert_eq!(route(out, &plan, 1, 1), out);
    assert_eq!(plan.capacity, usize::MAX);
    plan.capacity = 6;
    plan.name.write(b"custom".as_ptr());
    plan.len.write(6);
    plan.delay.write(42);
    plan.volume.write(0.5);
    assert_eq!(route(out, &plan, 1, 2), out);
    let _mute = current::Scope::enter(10, 21);
    assert_eq!(route(out, &plan, 1, 0), out);
    assert_eq!(plan.capacity, 6);
    ORIGINAL.store(0, Ordering::Release);
    gateway::remove(handler);
}

#[test]
fn locates_the_message_sound_router() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF"] {
        let Some((_mem, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, target) = locate(&image).expect(variable);
        let mut pins = crate::utils::pins::Pins::open(&image, "one_ping_per_dm");
        pins.address("site", site);
        pins.address("route", target);
    }
}
