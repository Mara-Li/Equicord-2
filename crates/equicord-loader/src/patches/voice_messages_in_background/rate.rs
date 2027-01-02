use std::cell::Cell;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use crate::api::settings_model;
use crate::patches::locate::follow_tail_branches;
use crate::patches::media_playback_speed::SPEEDS;
use crate::utils::arguments;
use crate::utils::flow::{self, Value};
use crate::utils::image::{Callees, Image};

pub(super) struct Rate {
    pub change: usize,
    pub site: usize,
    pub next: usize,
}

pub(super) static RATE: OnceLock<Rate> = OnceLock::new();

thread_local! {
    static REQUESTED: Cell<Option<f32>> = const { Cell::new(None) };
}

impl Rate {
    pub fn locate(image: &Image, read: usize, toggle: usize) -> Option<Self> {
        let caller = image.only_caller(toggle)?;
        let (start, end) = image.function_bounds(caller)?;
        let mut context = None;
        let mut actions = Vec::new();
        flow::walk::<()>(image, start, end, |ins, state| {
            if state.argument(0) == Value::Argument(1)
                && let Value::Stack(slot) = state.argument(1)
                && let Some(target) = super::callee(image, ins.op)
            {
                if ins.at == caller {
                    context = Some(slot);
                } else {
                    actions.push((slot, target));
                }
            }
            ControlFlow::Continue(())
        });
        let context = context?;
        let stock = [0.75f32, 1., 1.5, 2.]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut matches = Vec::new();
        for (slot, change) in actions {
            if slot != context {
                continue;
            }
            let calls = image.branches_of(change, Callees::CALLS);
            for pair in calls.windows(2) {
                if pair[0].1 != read {
                    continue;
                }
                let (site, next) = pair[1];
                let body = follow_tail_branches(image, next);
                if flow::addresses(image, body, body + 80)
                    .iter()
                    .any(|&(_, table)| image.read(table, stock.len()) == Some(&stock))
                    && arguments::forwards_leaf(image, body, 1).is_ok()
                    && arguments::forwards(image, change, 2).is_ok()
                {
                    matches.push(Self { change, site, next });
                }
            }
        }
        let [rate] = <[_; 1]>::try_from(matches).ok()?;
        Some(rate)
    }

    pub unsafe fn apply(&self, player: *mut u8, cx: usize, rate: f32) {
        // SAFETY: the speed button and play button receive the same player and context.
        let change: extern "C-unwind" fn(*mut u8, usize) = unsafe { std::mem::transmute(self.change) };
        REQUESTED.set(Some(rate));
        change(player, cx);
        REQUESTED.set(None);
    }
}

pub(super) extern "C-unwind" fn next(current: f32) -> f32 {
    if let Some(requested) = REQUESTED.take() {
        return requested;
    }
    if settings_model::get("plugins.MediaPlaybackSpeed.enabled")
        && let Some(i) = SPEEDS.iter().position(|&speed| speed == current)
    {
        return SPEEDS[(i + 1) % SPEEDS.len()];
    }
    // SAFETY: this is the original f32 speed cycle called between reading and saving the rate.
    let original: extern "C-unwind" fn(f32) -> f32 = unsafe { std::mem::transmute(RATE.get().unwrap().next) };
    original(current)
}

#[test]
fn voice_restore_rate_only_changes_one_click() {
    use crate::api::settings_model::tests::{LOCK, swap_store};

    extern "C-unwind" fn original(current: f32) -> f32 {
        current + 0.5
    }
    extern "C-unwind" fn change(_: *mut u8, cx: usize) {
        assert_eq!(cx, 73);
        assert_eq!(next(1.), 1.25);
        assert_eq!(next(1.), 1.5);
    }
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut previous = std::collections::BTreeMap::new();
    swap_store(&mut previous);
    let rate = RATE.get_or_init(|| Rate {
        change: change as *const () as usize,
        site: 0,
        next: original as *const () as usize,
    });
    // SAFETY: the test handler ignores the player and calls the local speed cycle.
    unsafe { rate.apply(std::ptr::null_mut(), 73, 1.25) };
    assert_eq!(next(1.), 1.5);
    swap_store(&mut std::collections::BTreeMap::from([(
        "plugins.MediaPlaybackSpeed.enabled".into(),
        true.into(),
    )]));
    assert_eq!(next(1.), 1.25);
    assert_eq!(next(2.75), 3.);
    assert_eq!(next(3.5), 0.25);
    swap_store(&mut previous);
}
