use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use iced_x86::{Mnemonic, Register};

use super::locate::{functions_referencing, x86_code};
use crate::api::settings_model;
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{Op, Operand, Reg, Target};

fn locate(image: &Image) -> Result<(usize, usize), String> {
    let abi = arguments::abi(image).map_err(|e| e.describe("invite dialog"))?;
    let dialogs = functions_referencing(image, b"create-invite");
    let mut candidates = Vec::new();
    let first = usize::from(!image.arm64);
    for (start, end) in image.functions_at_column(b"discord-desktop-guild-discovery-view/src/create_invite.rs", 52) {
        if !dialogs.contains(&start) {
            continue;
        }
        let mut age = Value::Unknown;
        flow::walk::<()>(image, start, end, |ins, state| {
            if abi == Abi::SysV && ins.writes & Reg(9).bit() != 0 {
                age = match x86_code(image, ins.at, ins.next()).as_slice() {
                    [op] if op.mnemonic() == Mnemonic::Mov && op.op0_register() == Register::R9D => {
                        crate::utils::ops::x86_reg(op.op1_register()).map_or(Value::Unknown, |reg| state.value(reg))
                    }
                    _ => Value::Unknown,
                };
            }
            let target = match ins.op {
                Op::Call(Target::Direct(at)) => Some(at),
                Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
                _ => None,
            };
            if let Some(target) = target
                && matches!(state.value(flow::output_register(abi)), Value::Stack(_))
                && matches!(state.argument(first), Value::Offset { offset: 16, .. })
                && matches!(
                    state.argument(first + 1),
                    Value::Loaded {
                        from: Holder::Argument(2),
                        size: 8,
                        ..
                    }
                )
                && matches!(
                    if abi == Abi::SysV {
                        age
                    } else {
                        state.argument(first + 4)
                    },
                    Value::Loaded {
                        from: Holder::Stack,
                        size: 4,
                        ..
                    }
                )
            {
                candidates.push((ins.at, target));
            }
            if matches!(ins.op, Op::Call(_)) {
                age = Value::Unknown;
            }
            ControlFlow::Continue(())
        });
    }
    let [(site, target)] = candidates[..] else {
        return Err(format!("found {} invite defaults builders", candidates.len()));
    };
    arguments::forwards(image, target, first + 5).map_err(|e| e.describe("invite defaults"))?;
    let (_, end) = image.function_bounds(target).ok_or("missing invite defaults builder")?;
    let mut code_writes = 0;
    let mut fields = [0; 3];
    let mut defaults = [false; 3];
    let mut saved_age = false;
    let mut outside = false;
    flow::walk_with_output::<()>(image, target, end, |ins, state| {
        if abi == Abi::SysV && ins.writes & Reg(5).bit() != 0 {
            saved_age = matches!(x86_code(image, ins.at, ins.next()).as_slice(), [op]
                if op.mnemonic() == Mnemonic::Mov && op.op0_register() == Register::EBP
                    && op.op1_register() == Register::R9D && state.value(Reg(9)) == Value::Argument(4));
        }
        if let Op::Store { src, pair, mem, size } = ins.op {
            for (src, extra) in [(Some(src), 0), (pair.map(Operand::Reg), i64::from(size))] {
                let Some(src) = src else { continue };
                let Value::Offset {
                    from: Holder::Output,
                    offset,
                } = state.address(mem, extra)
                else {
                    continue;
                };
                if offset <= 24 && offset + i64::from(size) >= 32 {
                    code_writes += 1;
                }
                let value = state.operand(src);
                let (field, valid) = match (offset, size) {
                    (56, 4) => (
                        0,
                        value == Value::Argument(4) || saved_age && src == Operand::Reg(Reg(5)),
                    ),
                    (60, 4) => (1, value == Value::Constant(0)),
                    (64, 1) => (2, value == Value::Constant(0)),
                    _ => {
                        outside |= offset < 0 || offset + i64::from(size) > 56;
                        continue;
                    }
                };
                fields[field] += 1;
                defaults[field] |= valid;
            }
        }
        ControlFlow::Continue(())
    });
    if code_writes != 2 || fields != [2; 3] || defaults != [true; 3] || outside {
        return Err(format!(
            "unexpected invite code writes {code_writes}, fields {fields:?}, defaults {defaults:?}, outside {outside}"
        ));
    }
    Ok((site, target))
}

#[repr(C)]
struct Invite {
    roles: MaybeUninit<[u64; 3]>,
    code: u64,
    saved: MaybeUninit<[u64; 3]>,
    age: u32,
    uses: u32,
    temporary: u8,
}

type Build = extern "C-unwind" fn(usize, u64, u64, MaybeUninit<u64>, u32) -> Invite;
static BUILD: OnceLock<Build> = OnceLock::new();

extern "C-unwind" fn build(state: usize, channel: u64, kind: u64, target: MaybeUninit<u64>, age: u32) -> Invite {
    let mut invite = BUILD.get().unwrap()(state, channel, kind, target, age);
    if kind != 0 || invite.code != u64::MAX || (invite.age, invite.uses, invite.temporary) != (604800, 0, 0) {
        return invite;
    }
    settings_model::with_read(|settings| {
        if !settings
            .get("plugins.InviteDefaults.enabled")
            .is_some_and(|value| value == true)
        {
            return;
        }
        let number = |key: &str| settings.get(key).map_or(Some(0), serde_json::Value::as_u64);
        if let Some(age @ (0 | 1800 | 3600 | 21600 | 43200 | 86400 | 604800)) =
            number("plugins.InviteDefaults.inviteDuration")
        {
            invite.age = age as u32;
        }
        if let Some(uses @ (0 | 1 | 5 | 10 | 25 | 50 | 100)) = number("plugins.InviteDefaults.maxUses") {
            invite.uses = uses as u32;
        }
        invite.temporary = u8::from(
            settings
                .get("plugins.InviteDefaults.temporaryMembership")
                .is_some_and(|value| value == true),
        );
    });
    invite
}

pub fn install(image: &Image) -> String {
    let result = locate(image).and_then(|(site, target)| {
        crate::utils::hook::replace_direct_call(image, site, target, build as *const () as usize, || {
            // SAFETY: locate checks the five inputs and the output fields on both builder paths.
            let original = unsafe { std::mem::transmute::<usize, Build>(target) };
            BUILD.set(original).map_err(|_| "invite defaults already installed")
        })
    });
    match result {
        Ok(()) => {
            crate::plugins::natives::register("inviteDefaults", |_| Ok(true.into()));
            "InviteDefaults: ready".into()
        }
        Err(error) => format!("InviteDefaults: {error}"),
    }
}

#[test]
fn invite_defaults_only_apply_to_a_new_ordinary_invite() {
    extern "C-unwind" fn original(_: usize, code: u64, _: u64, _: MaybeUninit<u64>, age: u32) -> Invite {
        Invite {
            roles: MaybeUninit::uninit(),
            code,
            saved: MaybeUninit::uninit(),
            age,
            uses: 0,
            temporary: 0,
        }
    }

    let _lock = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    BUILD.set(original).unwrap();
    let values = |code, kind, age| {
        let invite = build(0, code, kind, MaybeUninit::uninit(), age);
        (invite.age, invite.uses, invite.temporary)
    };
    let fresh = u64::MAX;
    settings_model::set("plugins.InviteDefaults.enabled", false);
    assert_eq!(values(fresh, 0, 604800), (604800, 0, 0));
    settings_model::set("plugins.InviteDefaults.enabled", true);
    settings_model::put("plugins.InviteDefaults.inviteDuration", 3600.into());
    settings_model::put("plugins.InviteDefaults.maxUses", 5.into());
    settings_model::set("plugins.InviteDefaults.temporaryMembership", true);
    assert_eq!(values(fresh, 0, 604800), (3600, 5, 1));
    assert_eq!(values(fresh, 1, 604800), (604800, 0, 0));
    assert_eq!(values(fresh, 2, 604800), (604800, 0, 0));
    assert_eq!(values(8, 0, 604800), (604800, 0, 0));
    assert_eq!(values(fresh, 0, 86400), (86400, 0, 0));
    for key in ["inviteDuration", "maxUses", "temporaryMembership"] {
        settings_model::remove(&format!("plugins.InviteDefaults.{key}"));
    }
    assert_eq!(values(fresh, 0, 604800), (0, 0, 0));
    settings_model::put("plugins.InviteDefaults.inviteDuration", "unknown".into());
    settings_model::put("plugins.InviteDefaults.maxUses", 9.into());
    assert_eq!(values(fresh, 0, 604800), (604800, 0, 0));
    settings_model::remove("plugins.InviteDefaults.inviteDuration");
    settings_model::remove("plugins.InviteDefaults.maxUses");
    settings_model::remove("plugins.InviteDefaults.enabled");
}

#[test]
fn locates_invite_defaults() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let (site, target) = locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "invite_defaults");
        pins.address("dialog", site);
        pins.address("settings", target);
    }
}
