use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::api::settings_model;
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Cond, Op, Reg, Target};

const ENABLED: &str = "plugins.NoSystemBadge.enabled";
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C)]
struct Badges {
    capacity: usize,
    entries: *const [u32; 2],
    len: usize,
}

fn locate(image: &Image) -> Option<(usize, usize, usize)> {
    let mut pairs = BTreeSet::new();
    for update in image
        .find(b"app badge")
        .into_iter()
        .flat_map(|at| image.lea_refs(at))
        .filter_map(|site| image.function_start(site))
    {
        let mut previous = None;
        flow::walk::<()>(image, update, image.function_bounds(update)?.1, |i, state| {
            let Op::Call(target) = i.op else {
                return ControlFlow::Continue(());
            };
            let target = match target {
                Target::Direct(at) => Some(at),
                Target::Slot(slot) => image.slot(slot, Slots::InCode),
                _ => None,
            };
            let prior = previous.take();
            if let Some(target) = target
                && let Value::Stack(out) = state.argument(0)
            {
                if let Some((site, collect, dest)) = prior
                    && dest == out
                {
                    pairs.insert((site, collect, target));
                }
                if let Value::Stack(input) = state.argument(1)
                    && input != out
                {
                    previous = Some((i.at, target, out));
                }
            }
            ControlFlow::Continue(())
        });
    }

    let mut found = None;
    for (site, collect, combine) in pairs {
        let Some((_, end)) = image.function_bounds(combine) else {
            continue;
        };
        let mut empty = false;
        let mut kind = false;
        let mut stride = false;
        let mut release = false;
        let len = Value::Loaded {
            from: Holder::Argument(0),
            offset: 16,
            size: 8,
        };
        let entry_kind = Value::Loaded {
            from: Holder::Loaded {
                from: Root::Argument(0),
                offset: 8,
            },
            offset: 0,
            size: 4,
        };
        flow::walk::<()>(image, combine, end, |i, state| {
            if let Some(test) = state.test(i) {
                empty |= test.lhs == len && test.rhs == Value::Constant(0) && test.cond == Cond::Equal;
                kind |= test.lhs == entry_kind && test.rhs == Value::Constant(1);
            }
            if let Op::ShiftLeft {
                src, by: 3, size: 8, ..
            } = i.op
            {
                stride |= state.value(src) == len;
            }
            release |= matches!(i.op, Op::Call(_))
                && state.argument(1) == Value::Constant(4)
                && state.argument(2) == Value::Constant(8);
            ControlFlow::Continue(())
        });
        if !(empty && kind && stride && release) || crate::utils::arguments::forwards(image, collect, 2).is_err() {
            continue;
        }
        let mut storage = false;
        let mut length = false;
        let mut returned = false;
        flow::walk::<()>(image, collect, image.function_bounds(collect)?.1, |i, state| {
            if let Op::Store { mem, size, .. } = i.op {
                let dest = state.address(mem, 0);
                storage |= size == 16 && dest == Value::Argument(0);
                length |= size == 8
                    && dest
                        == Value::Offset {
                            from: Holder::Argument(0),
                            offset: 16,
                        };
            }
            returned |= matches!(i.op, Op::Return) && state.value(Reg(0)) == Value::Argument(0);
            ControlFlow::Continue(())
        });
        if !(storage && length && returned) {
            continue;
        }
        if found.replace((site, collect, combine)).is_some() {
            return None;
        }
    }
    found
}

type Collect = extern "C-unwind" fn(*mut Badges, usize) -> *mut Badges;

extern "C-unwind" fn collect_badges(out: *mut Badges, input: usize) -> *mut Badges {
    // SAFETY: install publishes the verified two-argument collector before redirecting its call.
    let collect: Collect = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let result = collect(out, input);
    if result == out
        && !out.is_null()
        && std::panic::catch_unwind(|| settings_model::get_or(ENABLED, false)).unwrap_or(false)
    {
        // SAFETY: the collector initialized this list of integer pairs. Phoenix still frees its storage.
        unsafe { (*out).len = 0 };
    }
    result
}

pub fn install(image: &Image) -> String {
    let Some((site, collect, _)) = locate(image) else {
        return "no_system_badge: badge collector not found".into();
    };
    match crate::utils::hook::replace_direct_call(image, site, collect, collect_badges as *const () as usize, || {
        ORIGINAL.store(collect, Ordering::Release);
        Ok(())
    }) {
        Ok(()) => format!("no_system_badge: hooked at {site:#x}"),
        Err(err) => format!("no_system_badge: {err}"),
    }
}

#[test]
fn badge_filter_preserves_storage_and_unread_counts() {
    extern "C-unwind" fn collect(out: *mut Badges, input: usize) -> *mut Badges {
        assert_eq!(input, 42);
        out
    }
    let _home = settings_model::tests::Home::new("badges");
    let saved = settings_model::value(ENABLED);
    let entries = [[1, 0], [2, 5]];
    let mut badges = Badges {
        capacity: entries.len(),
        entries: entries.as_ptr(),
        len: 2,
    };
    ORIGINAL.store(collect as *const () as usize, Ordering::Release);
    for enabled in [false, true, false] {
        settings_model::write_quiet(ENABLED, Some(enabled.into()));
        badges.len = 2;
        let out = &raw mut badges;
        assert_eq!(collect_badges(out, 42), out);
        assert_eq!(badges.len, if enabled { 0 } else { 2 });
        assert_eq!(badges.capacity, entries.len());
        assert_eq!(badges.entries, entries.as_ptr());
        assert_eq!(entries, [[1, 0], [2, 5]]);
    }
    settings_model::write_quiet(ENABLED, saved);
    ORIGINAL.store(0, Ordering::Release);
}

#[test]
fn locates_app_badge_collector() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF"] {
        let Some((_mem, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, collect, combine) = locate(&image).expect(variable);
        let mut pins = crate::utils::pins::Pins::open(&image, "no_system_badge");
        pins.address("site", site);
        pins.address("collect", collect);
        pins.address("combine", combine);
    }
}
