use super::*;
use crate::api::settings_model;
use crate::patches::locate::functions_referencing;
use crate::utils::hook;
use crate::utils::ops::{Operand, Target};

struct Layout {
    site: usize,
    icons: usize,
    div: usize,
    participant: usize,
    user: usize,
}

static LAYOUT: OnceLock<Layout> = OnceLock::new();

fn locate(image: &Image) -> Result<Layout, String> {
    let builders = functions_referencing(image, b"voice-user-icons");
    let rows = functions_referencing(image, b"voice-user-name-box");
    let mut layouts = Vec::new();
    for &render in rows.intersection(&functions_referencing(image, b"voice-user-trigger-")) {
        let Some((_, end)) = image.function_bounds(render) else {
            continue;
        };
        let mut user = None;
        let mut row_id = None;
        let mut context = None;
        flow::walk::<()>(image, render, end, |ins, state| {
            let Op::Call(Target::Direct(callee)) = ins.op else {
                return ControlFlow::Continue(());
            };
            if let Value::Address(label) = state.argument(3)
                && image.read(label, 14) == Some(b"voice-speaking")
                && let Value::Loaded {
                    from: Holder::Argument(4),
                    offset,
                    size: 8,
                } = state.argument(2)
            {
                user = Some(offset);
            }
            if let Value::Stack(id) = state.argument(2)
                && let Value::Address(label) = state.pointee(Value::Stack(id + 24))
                && image.read(label, 6) == Some(b"vu-row")
            {
                row_id = Some(state.pointee(Value::Stack(id + 8)));
            }
            if builders.contains(&callee)
                && let Value::Stack(args) = state.argument(2)
                && matches!(state.pointee(Value::Stack(args)), Value::Stack(_))
            {
                context = Some((
                    ins.at,
                    callee,
                    (8..=48)
                        .step_by(8)
                        .find(|offset| state.pointee(Value::Stack(args + offset)) == Value::Argument(4)),
                ));
            }
            ControlFlow::Continue(())
        });
        let (Some(user), Some((site, icons, Some(participant)))) = (user, context) else {
            continue;
        };
        if row_id
            != Some(Value::Loaded {
                from: Holder::Argument(4),
                offset: user,
                size: 8,
            })
            || user < 0
        {
            continue;
        }
        let Some((_, end)) = image.function_bounds(icons) else {
            continue;
        };
        let mut div = None;
        let mut copied_back = false;
        let mut flag = false;
        let mut passed = false;
        flow::walk::<()>(image, icons, end, |ins, state| {
            match ins.op {
                Op::Compare {
                    lhs: Operand::Mem(mem),
                    rhs: Operand::Imm(0),
                } => {
                    flag |= matches!(
                        state.address(mem, 0),
                        Value::Loaded {
                            from: Holder::Argument(2),
                            offset: 0,
                            size: 8
                        }
                    );
                }
                Op::Call(_) => {
                    passed |= matches!(state.argument(4), Value::Loaded { from: Holder::Argument(2), offset, .. } if offset == participant);
                    if state.argument(2) == Value::Constant(size_of::<Div>() as u64) {
                        if let Value::Offset {
                            from: Holder::Argument(1),
                            offset,
                        } = state.argument(1)
                        {
                            div = Some(offset);
                        }
                        copied_back |= matches!(state.argument(0), Value::Offset { from: Holder::Argument(1), offset } if Some(offset) == div);
                    }
                    if let Some(div) = div
                        && div >= 0
                        && (div as usize).is_multiple_of(align_of::<Div>())
                        && copied_back
                        && flag
                        && passed
                        && state.argument(0) == Value::Argument(0)
                        && state.argument(1) == Value::Argument(1)
                        && matches!(state.argument(2), Value::Constant(size) if size >= div as u64 + size_of::<Div>() as u64)
                    {
                        layouts.push(Layout {
                            site,
                            icons,
                            div: div as usize,
                            participant: participant as usize,
                            user: user as usize,
                        });
                    }
                }
                _ => {}
            }
            ControlFlow::Continue(())
        });
    }
    let [layout] = <[_; 1]>::try_from(layouts).map_err(|_| "voice user icons not unique")?;
    arguments::forwards(image, layout.icons, 3).map_err(|e| e.describe("voice user icons"))?;
    Ok(layout)
}

extern "C-unwind" fn icons_detour(out: *mut u8, row: *mut u8, args: *const u8) -> *mut u8 {
    let layout = LAYOUT.get().unwrap();
    // SAFETY: the patched call passes the destination, row and borrowed icon context.
    let icons: extern "C-unwind" fn(*mut u8, *mut u8, *const u8) -> *mut u8 = unsafe { transmute(layout.icons) };
    // SAFETY: the native builder tests this flag before reading the participant in the same context.
    let user = unsafe {
        let hidden = args.cast::<*const u8>().read_unaligned();
        if hidden.read() != 0 {
            return icons(out, row, args);
        }
        let participant = args.add(layout.participant).cast::<*const u8>().read_unaligned();
        participant.add(layout.user).cast::<u64>().read_unaligned()
    };
    let buttons = shown(Row::Voice { user });
    if buttons.is_empty() {
        return icons(out, row, args);
    }
    let right = settings_model::value("plugins.VoiceButtons.buttonPosition").is_some_and(|value| value == "right");
    let g = Gpui;
    let mut strip = g.style(g.flex(g.div()), |style| {
        style.flex_shrink(0.0);
        style.px::<2>(style.layout.gap, 4.0);
        style.px::<1>(style.layout.padding + 8, 4.0);
        if right {
            style.px::<1>(style.layout.padding + 24, 4.0);
        }
    });
    for (index, button) in buttons.iter().enumerate() {
        strip = g.child(strip, row_item(&g, user, index, button));
    }
    let target = if right {
        icons(out, row, args);
        out
    } else {
        row
    };
    // SAFETY: the builder moves this Div from row to out. Only the live side is modified.
    unsafe {
        let div = target.add(layout.div).cast::<Div>();
        div.write(g.child(div.read(), strip));
    }
    if right { target } else { icons(out, row, args) }
}

pub(super) fn install(image: &Image) -> Result<usize, String> {
    let layout = locate(image)?;
    let site = layout.site;
    hook::replace_direct_call(image, site, layout.icons, icons_detour as *const () as usize, || {
        LAYOUT.set(layout).map_err(|_| "voice user icons already installed")
    })?;
    Ok(site)
}

#[test]
fn locates_voice_user_icons() {
    use crate::utils::pins::{Offset, Pins};
    let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_PE") else {
        return;
    };
    let layout = locate(&image).unwrap();
    let mut pins = Pins::open(&image, "voice_buttons");
    pins.address("site", layout.site);
    pins.address("icons", layout.icons);
    pins.pin("div_offset", Some(Offset(layout.div)));
    pins.pin("participant_offset", Some(Offset(layout.participant)));
    pins.pin("user_offset", Some(Offset(layout.user)));
}
