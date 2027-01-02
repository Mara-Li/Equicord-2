use std::collections::BTreeSet;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Target};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub(super) fn install(image: &Image, card_user: usize) -> Result<(), String> {
    let (_, sites, target) = locate(image, card_user)?;
    for site in sites {
        crate::utils::hook::replace_direct_call(image, site, target, open as *const () as usize, || {
            ORIGINAL.store(target, Ordering::Release);
            Ok(())
        })?;
    }
    Ok(())
}

pub(crate) fn dispatch(user: u64) -> bool {
    if !crate::plugins::is_enabled("ViewIcons", false, false) {
        return false;
    }
    let card = super::view_icon_action(user, false, "avatar");
    let sidebar = super::view_icon_action(user, true, "avatar");
    let action = match (card, sidebar) {
        (Some(a), Some(b)) if a != b => return false,
        (Some(url), _) | (_, Some(url)) => url,
        _ => return false,
    };
    action.starts_with("https://cdn.discordapp.com/")
        && crate::bridge::try_dispatch_event(
            "equicord:extension-click",
            serde_json::json!({
                "slot": "profile_section", "owner": "ViewIcons", "id": "ViewIcons",
                "userId": user.to_string(), "action": action,
            }),
        )
}

extern "C-unwind" fn open(user: u64, a: usize, b: usize, window: usize, app: usize) -> usize {
    if dispatch(user) {
        return 0;
    }
    // SAFETY: Both verified callbacks pass the same five arguments to the saved target.
    let original: extern "C-unwind" fn(u64, usize, usize, usize, usize) -> usize =
        unsafe { core::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    original(user, a, b, window, app)
}

#[test]
fn profile_picture_falls_back_to_the_native_action() {
    extern "C-unwind" fn original(user: u64, a: usize, b: usize, window: usize, app: usize) -> usize {
        assert_eq!((user, a, b, window, app), (17, 2, 3, 4, 5));
        41
    }
    let before = ORIGINAL.swap(original as *const () as usize, Ordering::AcqRel);
    let result = open(17, 2, 3, 4, 5);
    ORIGINAL.store(before, Ordering::Release);
    assert_eq!(result, 41);
}

fn locate(image: &Image, card_user: usize) -> Result<(usize, [usize; 2], usize), String> {
    let banner = super::function_using(image, b"profile-banner-host")?;
    let (_, end) = image.function_bounds(banner).ok_or("profile banner has no bounds")?;
    let refs = flow::addresses(image, banner, end);
    let mut labels = refs
        .iter()
        .filter(|(_, addr)| image.read(*addr, 20) == Some(b"VIEW_PROFILE_PICTURE"));
    let (Some(&(label, _)), None) = (labels.next(), labels.next()) else {
        return Err("profile picture label is not unique".into());
    };
    let face = refs
        .iter()
        .find_map(|&(at, addr)| (at > label && image.read(addr, 19) == Some(b"profile-avatar-face")).then_some(at))
        .ok_or("profile picture has no avatar face")?;
    let mut tables = BTreeSet::new();
    let user = Value::Loaded {
        from: Holder::Argument(1),
        offset: card_user as i64,
        size: 8,
    };
    flow::walk::<()>(image, banner, end, |ins, state| {
        if !(label..face).contains(&ins.at) || !matches!(ins.op, Op::Call(_)) {
            return ControlFlow::Continue(());
        }
        if let Value::Stack(arg) = state.argument(0)
            && let Some(&(_, table)) = refs.iter().find(|(at, _)| ins.at < *at && *at < face)
            && let Some(size @ 24..=4096) = image.read_uint(table + 8, 8)
            && image.read_uint(table + 16, 8) == Some(8)
            && state.pointee(Value::Stack(arg + size as i64 - 8)) == user
            && let Some(once) = image.slot(table + 24, Slots::InCode)
            && let Some(shared) = image.slot(table + 32, Slots::InCode)
            && image.slot(table + 40, Slots::InCode) == Some(shared)
            && once != shared
        {
            tables.insert((table, size, once, shared));
        }
        ControlFlow::Continue(())
    });
    let [(table, size, once, shared)] = tables.into_iter().collect::<Vec<_>>()[..] else {
        return Err("profile picture callback is not unique".into());
    };
    let mut actions = [(0, 0); 2];
    for (action, callback) in actions.iter_mut().zip([once, shared]) {
        let (_, end) = image
            .function_bounds(callback)
            .ok_or("profile picture callback has no bounds")?;
        let field = |back| Value::Loaded {
            from: Holder::Argument(0),
            offset: size as i64 - back,
            size: 8,
        };
        let mut calls = BTreeSet::new();
        flow::walk::<()>(image, callback, end, |ins, state| {
            if let Op::Call(Target::Direct(target)) = ins.op
                && state.argument(0) == field(8)
                && state.argument(1) == field(24)
                && state.argument(2) == field(16)
                && state.argument(3) == Value::Argument(1)
                && state.argument(4) == Value::Argument(2)
            {
                calls.insert((ins.at, target));
            }
            ControlFlow::Continue(())
        });
        let [call] = calls.into_iter().collect::<Vec<_>>()[..] else {
            return Err("profile picture action is not unique".into());
        };
        *action = call;
    }
    let [(once, target), (shared, other)] = actions;
    if target != other || once == shared {
        return Err("profile picture callbacks disagree".into());
    }
    crate::utils::arguments::forwards(image, target, 5).map_err(|e| e.describe("profile picture"))?;
    Ok((table, [once, shared], target))
}

#[test]
fn locates_the_profile_picture_action() {
    use crate::utils::image::testing::load;
    use crate::utils::pins::Pins;

    let Some((_mem, image)) = load("EQUICORD_TEST_PE") else {
        return;
    };
    let bodies = super::locate_profile_bodies(&image).unwrap();
    let (table, sites, target) = locate(&image, bodies.card_user).unwrap();
    let mut pins = Pins::open(&image, "profile_picture");
    pins.address("callback", table);
    pins.address("action", target);
    pins.address("once", sites[0]);
    pins.address("shared", sites[1]);
    assert!(locate(&image, bodies.card_user + 8).is_err());
}
