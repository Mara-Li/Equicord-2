use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::locate::functions_referencing;
use crate::api::settings_model;
use crate::components::gpui;
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{self, Op, Target};

const MENUS: [(&str, &[u32], &[u32]); 3] = [
    (
        "clips-length",
        &[30_000, 60_000, 120_000],
        &[
            180_000, 240_000, 300_000, 360_000, 420_000, 600_000, 900_000, 1_200_000, 1_500_000, 1_800_000,
        ],
    ),
    ("clips-framerate", &[30, 60], &[45, 90, 120, 144, 165, 240]),
    ("clips-resolution", &[480, 720, 1080, 1440, 0], &[240, 360, 2160, 4320]),
];

struct Menu {
    site: usize,
    original: usize,
    count: usize,
    choices: Vec<u32>,
}

static BUILDER: AtomicUsize = AtomicUsize::new(0);
static MENUS_READY: OnceLock<Vec<Menu>> = OnceLock::new();

fn choices(native: &[u32], extra: &[u32]) -> Vec<u32> {
    let mut values = [native, extra].concat();
    values.sort_unstable_by_key(|&value| if value == 0 { u32::MAX } else { value });
    values.dedup();
    values
}

fn locate_menus(image: &Image) -> Result<(usize, Vec<Menu>), String> {
    let owners = functions_referencing(image, b"clips-length");
    let [start] = owners.into_iter().collect::<Vec<_>>()[..] else {
        return Err("clip length settings not unique".into());
    };
    let (_, end) = image.function_bounds(start).ok_or("missing clip settings body")?;
    let abi = arguments::abi(image).map_err(|e| e.describe("clip settings"))?;
    let first = usize::from(abi != Abi::Arm64);
    let mut menus = Vec::new();
    let mut builder = None;
    for (id, required, extra) in MENUS {
        let mut matches = Vec::new();
        flow::walk::<()>(image, start, end, |ins, state| {
            if let Op::Call(Target::Direct(target)) = ins.op
                && matches!(state.value(flow::output_register(abi)), Value::Stack(_))
                && let Value::Address(label) = state.argument(first)
                && state.argument(first + 1) == Value::Constant(id.len() as u64)
                && image.read(label, id.len()) == Some(id.as_bytes())
                && let Value::Address(options) = state.argument(first + 4)
                && let Value::Constant(count @ 1..=64) = state.argument(first + 5)
                && match state.argument(first + 7) {
                    Value::Address(_) => true,
                    Value::Static(slot) => image.slot(slot, Slots::InCode).is_some(),
                    _ => false,
                }
                && matches!(state.argument(first + 9), Value::Address(_))
            {
                matches.push((ins.at, target, options, count as usize));
            }
            ControlFlow::Continue(())
        });
        let [(site, target, original, count)] = matches[..] else {
            return Err(format!("found {} {id} dropdowns", matches.len()));
        };
        if builder.replace(target).is_some_and(|other| other != target) {
            return Err("clip dropdowns use different builders".into());
        }
        let native = image
            .read(original, count * 4)
            .ok_or("missing clip options")?
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&bytes| u32::from_le_bytes(bytes))
            .collect::<Vec<_>>();
        if !required.iter().all(|value| native.contains(value)) {
            return Err(format!("unrecognized {id} values"));
        }
        menus.push(Menu {
            site,
            original,
            count,
            choices: choices(&native, extra),
        });
    }
    let target = builder.ok_or("missing clip dropdown")?;
    let slots = if abi == Abi::Arm64 { 11 } else { 13 };
    arguments::forwards(image, target, slots).map_err(|e| e.describe("clip dropdown"))?;
    let (_, end) = image.function_bounds(target).ok_or("missing clip dropdown body")?;
    let calls = image.branches_of(target, Callees::DIRECT_AND_SLOT_CALLS);
    let mut result = None;
    let mut packed_index_and_generation = false;
    flow::walk_with_output::<()>(image, target, end, |ins, state| {
        if let Op::Load {
            mem,
            size: 4,
            pair: Some(_),
            ..
        } = ins.op
            && state.address(mem, 0) == Value::Stack(16)
        {
            packed_index_and_generation = true;
        }
        if let Op::Call(_) = ins.op
            && state.value(flow::output_register(abi)) == Value::Output
            && let Some(&(_, to)) = calls.iter().find(|&&(at, _)| at == ins.at)
        {
            result = Some(to);
        }
        ControlFlow::Continue(())
    });
    if abi == Abi::Arm64 && !packed_index_and_generation {
        return Err("missing packed clip index and generation".into());
    }
    let mut output = result.ok_or("clip dropdown return missing")?;
    for _ in 0..3 {
        output = match ops::code(image, output, output + 8).first().map(|i| i.op) {
            Some(Op::Jump(Target::Direct(to))) => to,
            Some(Op::Jump(Target::Slot(slot))) => image.slot(slot, Slots::InCode).ok_or("clip return thunk missing")?,
            _ => break,
        };
    }
    if output != gpui::locate::basics(image)?.into_any {
        return Err("clip dropdown does not return an AnyElement".into());
    }
    Ok((target, menus))
}

#[repr(C)]
struct Element(MaybeUninit<[usize; 4]>);

type Dropdown =
    unsafe extern "C-unwind" fn(usize, usize, usize, usize, usize, usize, u32, usize, u8, usize, u32, u32) -> Element;

unsafe extern "C-unwind" fn dropdown(
    id: usize,
    len: usize,
    title: usize,
    help: usize,
    options: usize,
    count: usize,
    current: u32,
    label: usize,
    disabled: u8,
    select: usize,
    index: u32,
    generation: u32,
) -> Element {
    let (options, count) = if settings_model::get_or("plugins.ClipsEnhancements.enabled", false)
        && let Some(menus) = MENUS_READY.get()
        && let Some(menu) = menus
            .iter()
            .find(|menu| menu.original == options && menu.count == count)
    {
        (menu.choices.as_ptr() as usize, menu.choices.len())
    } else {
        (options, count)
    };
    // SAFETY: the three calls share a verified builder. MENUS_READY owns the u32 slices for the process lifetime.
    unsafe {
        let build: Dropdown = std::mem::transmute(BUILDER.load(Ordering::Acquire));
        build(
            id, len, title, help, options, count, current, label, disabled, select, index, generation,
        )
    }
}

pub fn install(image: &Image) -> String {
    let (target, menus) = match locate_menus(image) {
        Ok(settings) => settings,
        Err(error) => return format!("ClipsEnhancements: {error}"),
    };
    if BUILDER
        .compare_exchange(0, target, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return "ClipsEnhancements: already installed".into();
    }
    for menu in &menus {
        if let Err(error) = replace_direct_call(image, menu.site, target, dropdown as *const () as usize, || Ok(())) {
            return format!("ClipsEnhancements: {error}");
        }
    }
    let _ = MENUS_READY.set(menus);
    "ClipsEnhancements: extended clip settings ready".into()
}

#[test]
fn adds_sorted_clip_options_once_and_keeps_source_last() {
    assert_eq!(choices(&[60, 30, 90], MENUS[1].2), [30, 45, 60, 90, 120, 144, 165, 240]);
    assert_eq!(
        choices(MENUS[2].1, MENUS[2].2),
        [240, 360, 480, 720, 1080, 1440, 2160, 4320, 0]
    );
    let times = choices(MENUS[0].1, MENUS[0].2);
    assert_eq!(
        times.into_iter().map(|ms| ms / 1000).collect::<Vec<_>>(),
        [30, 60, 120, 180, 240, 300, 360, 420, 600, 900, 1200, 1500, 1800]
    );
}

#[test]
fn clip_dropdown_only_substitutes_known_options_while_enabled() {
    unsafe extern "C-unwind" fn capture(
        id: usize,
        len: usize,
        title: usize,
        help: usize,
        options: usize,
        count: usize,
        current: u32,
        label: usize,
        disabled: u8,
        select: usize,
        index: u32,
        generation: u32,
    ) -> Element {
        assert_eq!([id, len, title, help, label, select], [2, 3, 4, 5, 9, 11]);
        assert_eq!((current, disabled, index, generation), (60, 1, 12, 13));
        if options != 6 {
            // SAFETY: the only other slice is owned by the installed test menu.
            assert_eq!(
                unsafe { std::slice::from_raw_parts(options as *const u32, count) },
                [30, 45, 60]
            );
        }
        Element(MaybeUninit::new([count, label, select, generation as usize]))
    }

    let _home = settings_model::tests::Home::new("clip-dropdown");
    BUILDER.store(capture as *const () as usize, Ordering::Release);
    assert!(
        MENUS_READY
            .set(vec![Menu {
                site: 0,
                original: 6,
                count: 2,
                choices: vec![30, 45, 60]
            }])
            .is_ok()
    );
    for (enabled, count, expected) in [(true, 2, 3), (true, 1, 1), (false, 2, 2)] {
        settings_model::set("plugins.ClipsEnhancements.enabled", enabled);
        // SAFETY: capture treats the forwarded arguments as numbers and never dereferences the sentinel.
        let result = unsafe { dropdown(2, 3, 4, 5, 6, count, 60, 9, 1, 11, 12, 13) };
        // SAFETY: capture initializes all four words.
        assert_eq!(unsafe { result.0.assume_init() }, [expected, 9, 11, 13]);
    }
}

#[test]
fn locates_clip_settings() {
    for var in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(var) else {
            continue;
        };
        let (builder, menus) = locate_menus(&image).unwrap_or_else(|e| panic!("{var}: {e}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "clips_enhancements");
        pins.address("dropdown", builder);
        pins.addresses("menu", menus.iter().map(|menu| menu.site));
        pins.addresses("options", menus.iter().map(|menu| menu.original));
    }
}
