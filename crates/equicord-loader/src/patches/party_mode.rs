use std::ffi::c_void;
use std::mem::offset_of;
use std::ops::ControlFlow;
use std::sync::OnceLock;

use super::locate::functions_referencing;
use crate::plugin_api::notifications;
use crate::plugins::natives;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Cond, Op};

static SETTINGS: OnceLock<Settings> = OnceLock::new();

struct Settings {
    read: usize,
    write: usize,
    refresh: usize,
}

#[repr(C)]
#[derive(Default, Debug, PartialEq)]
struct Party {
    confetti_locations: [u8; 4],
    combo_threshold: u32,
    shake_intensity: f32,
    confetti_size: u32,
    confetti_count: u32,
    visible: u8,
    enabled: u8,
    combos: u8,
    sounds: u8,
    shake: u8,
    shake_locations: [u8; 3],
    confetti: u8,
    warning_seen: u8,
}

fn locate(image: &Image) -> Option<Settings> {
    let fields = [
        ("settingsVisible", offset_of!(Party, visible)),
        ("enabled", offset_of!(Party, enabled)),
        ("combosEnabled", offset_of!(Party, combos)),
        ("combosRequiredCount", offset_of!(Party, combo_threshold)),
        ("comboSoundsEnabled", offset_of!(Party, sounds)),
        ("screenshakeEnabled", offset_of!(Party, shake)),
        ("screenshakeEnabledLocations", offset_of!(Party, shake_locations)),
        ("shakeIntensity", offset_of!(Party, shake_intensity)),
        ("confettiEnabled", offset_of!(Party, confetti)),
        ("confettiEnabledLocations", offset_of!(Party, confetti_locations)),
        ("confettiSize", offset_of!(Party, confetti_size)),
        ("confettiCount", offset_of!(Party, confetti_count)),
        ("warningSeen", offset_of!(Party, warning_seen)),
    ];
    let mut serializers = Vec::new();
    for start in functions_referencing(image, b"combosRequiredCount") {
        let mut next = fields.iter();
        let mut field = next.next();
        flow::walk::<()>(image, start, image.function_bounds(start)?.1, |i, state| {
            if matches!(i.op, Op::Call(_))
                && let Some(&(key, offset)) = field
                && let Value::Address(name) = state.argument(1)
                && state.argument(2) == Value::Constant(key.len() as u64)
                && image.read(name, key.len()) == Some(key.as_bytes())
                && state.argument(3)
                    == if offset == 0 {
                        Value::Argument(0)
                    } else {
                        Value::Offset {
                            from: Holder::Argument(0),
                            offset: offset as i64,
                        }
                    }
            {
                field = next.next();
            }
            ControlFlow::Continue(())
        });
        if field.is_none() {
            serializers.push(start);
        }
    }
    let [serialize] = serializers[..] else { return None };
    let mut readers = Vec::new();
    for (start, _) in image.functions_in_file(b"discord-desktop-user-settings/src/nav/party_mode/settings_store.rs") {
        let calls = image.branches_of(start, Callees::CODE_CALLS);
        let [(_, read), (_, merge), (_, write), ..] = calls[..] else {
            continue;
        };
        if !image.callees(write, Callees::CODE_CALLS).contains(&serialize) {
            continue;
        }
        let Some(refresh) = image.callers(write).into_iter().find_map(|site| {
            let caller = image.function_start(site)?;
            let sequence = image.branches_of(caller, Callees::CODE_CALLS);
            let [(_, get), _, (_, apply), (save, _), (_, notify), ..] = sequence[..] else {
                return None;
            };
            (get == read && apply == merge && save == site && calls.iter().any(|&(_, f)| f == notify)).then_some(notify)
        }) else {
            continue;
        };
        let mut stores = Vec::new();
        let mut cached = false;
        flow::walk_with_output::<()>(image, read, image.function_bounds(read)?.1, |i, state| {
            if let Some(test) = state.test(i)
                && test.cond == Cond::NotEqual
                && test.rhs == Value::Constant(2)
                && matches!(
                    test.lhs,
                    Value::Loaded {
                        from: Holder::Returned(_),
                        size: 1,
                        ..
                    }
                )
            {
                cached = true;
            }
            if let Op::Store { mem, size, .. } = i.op {
                match state.address(mem, 0) {
                    Value::Output => stores.push((0, size)),
                    Value::Offset {
                        from: Holder::Output,
                        offset,
                    } => stores.push((offset, size)),
                    _ => {}
                }
            }
            ControlFlow::Continue(())
        });
        if cached && stores == [(0, 1), (1, 16), (16, 16)] {
            readers.push(Settings { read, write, refresh });
        }
    }
    let [settings] = <[Settings; 1]>::try_from(readers).ok()?;
    arguments::forwards(image, settings.read, if image.arm64 { 1 } else { 2 }).ok()?;
    arguments::forwards(image, settings.write, 2).ok()?;
    arguments::forwards_leaf(image, settings.refresh, 1).ok()?;
    Some(settings)
}

impl Party {
    fn apply(&mut self, enabled: Option<bool>, level: Option<u64>) {
        if let Some(enabled) = enabled {
            self.visible = u8::from(enabled);
            self.enabled = u8::from(enabled);
        }
        let Some(level) = level else { return };
        (
            self.combo_threshold,
            self.shake_locations,
            self.shake_intensity,
            self.confetti_size,
            self.confetti_count,
        ) = match level {
            1 => (1, [1; 3], 1.0, 12, 8),
            2 => (1, [1; 3], 20.0, 25, 15),
            _ => (5, [1, 0, 0], 1.0, 16, 5),
        };
    }
}

pub fn install(image: &Image) -> String {
    let Some(settings) = locate(image) else {
        return "PartyMode: settings actions not found".into();
    };
    let _ = SETTINGS.set(settings);
    natives::register("setPartyMode", |args| {
        let enabled = args[0].as_bool();
        let level = args[1].as_u64().filter(|&n| n <= 2);
        if enabled.is_none() && level.is_none() {
            return Err("Expected Party Mode state or intensity".into());
        }
        Ok(serde_json::Value::Bool(notifications::run_on_app(move |app| {
            let Some(settings) = SETTINGS.get() else { return };
            // SAFETY: both native update paths pass the app and the same 32-byte settings copy to the writer.
            unsafe {
                let read: extern "C-unwind" fn(*mut c_void) -> Party = std::mem::transmute(settings.read);
                let write: extern "C-unwind" fn(&Party, *mut c_void) = std::mem::transmute(settings.write);
                let refresh: extern "C-unwind" fn(*mut c_void) = std::mem::transmute(settings.refresh);
                let mut party = read(app);
                party.apply(enabled, level);
                write(&party, app);
                refresh(app);
            }
        })))
    });
    "PartyMode: ready".into()
}

#[test]
fn party_mode_changes_only_the_preset_fields_while_enabled() {
    assert_eq!(size_of::<Party>(), 32);
    let original = Party {
        confetti_locations: [0, 1, 0, 1],
        combos: 1,
        sounds: 0,
        shake: 1,
        confetti: 1,
        warning_seen: 1,
        ..Party::default()
    };
    let mut current = Party { ..original };
    current.apply(Some(true), Some(0));
    for (level, combo_threshold, shake_locations, shake_intensity, confetti_size, confetti_count) in [
        (0, 5, [1, 0, 0], 1.0, 16, 5),
        (1, 1, [1; 3], 1.0, 12, 8),
        (2, 1, [1; 3], 20.0, 25, 15),
    ] {
        current.apply(None, Some(level));
        assert_eq!(
            current,
            Party {
                visible: 1,
                enabled: 1,
                combo_threshold,
                shake_locations,
                shake_intensity,
                confetti_size,
                confetti_count,
                ..original
            }
        );
    }
    current.apply(Some(false), None);
    assert_eq!((current.visible, current.enabled, current.confetti_count), (0, 0, 15));
}

#[test]
fn party_mode_locates_settings_reader() {
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let found = locate(&image).unwrap_or_else(|| panic!("{variable}: missing PartyMode settings actions"));
        let mut pins = crate::utils::pins::Pins::open(&image, "party_mode");
        pins.address("read", found.read);
        pins.address("write", found.write);
        pins.address("refresh", found.refresh);
    }
}
