use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::Call;
use crate::api::settings_model;
use crate::patches::locate::{caller_functions, functions_referencing};
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{self, Op, Target};

fn destination(image: &Image, target: usize) -> usize {
    if image.arm64
        && let Some(ins) = ops::code(image, target, target + 4).first()
        && let Op::Jump(Target::Direct(next)) = ins.op
    {
        return next;
    }
    target
}

fn speed_setter(image: &Image, target: usize, app: usize) -> bool {
    let field = |offset| Value::Loaded {
        from: Holder::Argument(0),
        offset,
        size: 8,
    };
    let mut rate_slot = false;
    flow::walk(image, target, target + 128, |ins, state| {
        if let Op::Load { mem, size: 8, .. } | Op::Jump(Target::Memory(mem)) = ins.op
            && mem.offset == 80
            && let Some(base) = mem.base
            && state.value(base) == field(72)
        {
            rate_slot = true;
        }
        match ins.op {
            Op::Jump(_) => ControlFlow::Break(
                rate_slot
                    && state.argument(0) == field(64)
                    && state.argument(1)
                        == Value::Offset {
                            from: Holder::Argument(0),
                            offset: 32,
                        }
                    && state.argument(app + 1) == Value::Argument(app as u8),
            ),
            Op::Call(_) | Op::Return => ControlFlow::Break(false),
            _ => ControlFlow::Continue(()),
        }
    }) == Some(true)
}

fn locate(image: &Image) -> Result<(Call, usize), String> {
    let abi = arguments::abi(image).map_err(|e| e.describe("video player"))?;
    let first = usize::from(!image.arm64);
    let output = flow::output_register(abi);
    let setter_app = 1 + usize::from(abi == Abi::Win64);
    let app = |i| Value::Loaded {
        from: Holder::Argument(i),
        offset: 0,
        size: 8,
    };
    let mut views = functions_referencing(image, b"speed-menu");
    for menu in views.clone() {
        views.extend(caller_functions(image, menu));
    }
    let mut snapshots = BTreeSet::new();
    for view in views {
        let Some((start, end)) = image.function_bounds(view) else {
            continue;
        };
        let calls = image.branches_of(view, Callees::DIRECT_AND_SLOT_CALLS);
        flow::walk::<()>(image, start, end, |ins, state| {
            if let Op::Call(_) = ins.op
                && let Value::Offset {
                    from: Holder::Argument(i),
                    offset: 2208,
                } = state.argument(first)
                && usize::from(i) == first
                && state.argument(first + 1) == app(i + 2)
                && let Some(&(_, target)) = calls.iter().find(|&&(site, _)| site == ins.at)
                && calls.iter().filter(|&&(_, callee)| callee == target).count() == 4
            {
                snapshots.insert(target);
            }
            ControlFlow::Continue(())
        });
    }
    let [snapshot] = snapshots.into_iter().collect::<Vec<_>>()[..] else {
        return Err("video player snapshot not unique".into());
    };
    let mut owners = caller_functions(image, snapshot);
    if image.arm64 {
        for jump in owners.clone() {
            if destination(image, jump) == snapshot {
                owners.extend(caller_functions(image, jump));
            }
        }
    }
    let stages: BTreeSet<_> = image
        .functions_at_column(b"discord-desktop-video-api/src/stage.rs", 21)
        .into_iter()
        .map(|(f, _)| f)
        .collect();
    let callee = |op| match op {
        Op::Call(Target::Direct(target)) => Some(target),
        Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
        _ => None,
    };
    let mut constructors = BTreeSet::new();
    let mut setters = BTreeSet::new();
    for owner in owners {
        let Some((start, end)) = image.function_bounds(owner) else {
            continue;
        };
        let calls = image.branches_of(owner, Callees::DIRECT_AND_SLOT_CALLS);
        let reads = calls
            .iter()
            .filter(|&&(_, t)| destination(image, t) == snapshot)
            .count();
        flow::walk::<()>(image, start, end, |ins, state| {
            let Some(target) = callee(ins.op) else {
                return ControlFlow::Continue(());
            };
            if reads == 2
                && state.argument(setter_app) == app(2)
                && speed_setter(image, destination(image, target), setter_app)
            {
                setters.insert(destination(image, target));
            }
            if state.argument(first + 2) == app(1)
                && matches!(state.value(output), Value::Stack(_))
                && matches!(state.argument(first), Value::Stack(_))
                && matches!(state.argument(first + 1), Value::Stack(_))
                && image.callers(target) == [ins.at]
                && let Some((from, to)) = image.function_bounds(target)
            {
                flow::walk::<()>(image, from, to, |ins, state| {
                    if let Some(target) = callee(ins.op)
                        && matches!(state.value(output), Value::Stack(_))
                        && matches!(state.argument(first), Value::Stack(_))
                        && state.argument(first + 1) == Value::Argument(first as u8 + 2)
                        && image
                            .callees(destination(image, target), Callees::DIRECT_AND_SLOT_CALLS)
                            .iter()
                            .any(|f| stages.contains(f))
                    {
                        constructors.insert(Call { site: ins.at, target });
                    }
                    ControlFlow::Continue(())
                });
            }
            ControlFlow::Continue(())
        });
    }
    let [ctor] = constructors.into_iter().collect::<Vec<_>>()[..] else {
        return Err("video player constructor not unique".into());
    };
    let [setter] = setters.into_iter().collect::<Vec<_>>()[..] else {
        return Err("video speed setter not unique".into());
    };
    arguments::forwards(image, destination(image, ctor.target), first + 2)
        .map_err(|e| e.describe("video player constructor"))?;
    Ok((ctor, setter))
}

#[repr(C)]
struct Player([std::mem::MaybeUninit<usize>; 10]);

type Create = extern "C-unwind" fn(usize, usize) -> Player;
type SetSpeed = extern "C-unwind" fn(&mut Player, f64, usize);

static CREATE: AtomicUsize = AtomicUsize::new(0);
static SET_SPEED: AtomicUsize = AtomicUsize::new(0);

extern "C-unwind" fn create(source: usize, app: usize) -> Player {
    // SAFETY: The original takes a source and app and returns an 80-byte player through the hidden output pointer.
    let original: Create = unsafe { std::mem::transmute(CREATE.load(Ordering::Acquire)) };
    let mut player = original(source, app);
    if super::enabled()
        && let Some(rate) =
            settings_model::value("plugins.MediaPlaybackSpeed.defaultVideoSpeed").and_then(|v| v.as_f64())
        && rate != 1.0
        && super::SPEEDS.iter().any(|&v| f64::from(v) == rate)
    {
        // SAFETY: The rate setter borrows the newly initialized player and its app for this call only.
        let set_speed: SetSpeed = unsafe { std::mem::transmute(SET_SPEED.load(Ordering::Acquire)) };
        set_speed(&mut player, rate, app);
    }
    player
}

pub(super) fn install(image: &Image) -> Result<(), String> {
    let (call, setter) = locate(image)?;
    replace_direct_call(image, call.site, call.target, create as *const () as usize, || {
        CREATE.store(call.target, Ordering::Release);
        SET_SPEED.store(setter, Ordering::Release);
        Ok(())
    })
}

#[test]
fn applies_only_a_configured_video_rate_to_new_players() {
    use crate::api::settings_model::tests::{LOCK, swap_store};

    static RATE: AtomicUsize = AtomicUsize::new(0);
    extern "C-unwind" fn original(source: usize, app: usize) -> Player {
        assert_eq!((source, app), (19, 73));
        RATE.store(0, Ordering::Relaxed);
        Player([std::mem::MaybeUninit::new(0); 10])
    }
    extern "C-unwind" fn change(_: &mut Player, rate: f64, app: usize) {
        assert_eq!(app, 73);
        assert_eq!(RATE.swap(rate.to_bits() as usize, Ordering::Relaxed), 0);
    }

    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut previous = std::collections::BTreeMap::new();
    swap_store(&mut previous);
    CREATE.store(original as *const () as usize, Ordering::Release);
    SET_SPEED.store(change as *const () as usize, Ordering::Release);
    super::READY.store(true, Ordering::Release);
    for (enabled, rate, expected) in [
        (false, 2.0, 0.0_f64),
        (true, 1.0, 0.0),
        (true, 0.0, 0.0),
        (true, 1.33, 0.0),
        (true, 4.0, 0.0),
        (true, 0.25, 0.25),
        (true, 1.75, 1.75),
        (true, 3.5, 3.5),
    ] {
        swap_store(&mut std::collections::BTreeMap::from([
            ("plugins.MediaPlaybackSpeed.enabled".into(), enabled.into()),
            ("plugins.MediaPlaybackSpeed.defaultVideoSpeed".into(), rate.into()),
        ]));
        create(19, 73);
        assert_eq!(RATE.load(Ordering::Relaxed), expected.to_bits() as usize);
    }
    super::READY.store(false, Ordering::Release);
    swap_store(&mut previous);
}

#[test]
fn locates_default_video_speed() {
    use crate::utils::pins::Pins;
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (create, speed) = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
        let abi = arguments::abi(&image).unwrap();
        assert!(!speed_setter(
            &image,
            destination(&image, create.target),
            1 + usize::from(abi == Abi::Win64)
        ));
        let mut pins = Pins::open(&image, "video_default");
        pins.address("create_site", create.site);
        pins.address("create", create.target);
        pins.address("set_speed", speed);
    }
}
