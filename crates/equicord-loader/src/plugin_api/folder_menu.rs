use super::*;
use crate::patches::locate::functions_referencing;
use crate::utils::arguments;

static ROWS: AtomicUsize = AtomicUsize::new(0);
static CLICK: AtomicUsize = AtomicUsize::new(0);
pub(super) static SUBMENU: AtomicUsize = AtomicUsize::new(0);
static ID_OFFSET: AtomicUsize = AtomicUsize::new(0);

fn callbacks(image: &Image, start: usize, end: usize) -> HashSet<(usize, usize)> {
    flow::addresses(image, start, end)
        .into_iter()
        .filter_map(|(_, table)| {
            let size = image.read_uint(table + 8, 8)?;
            if !(32..=256).contains(&size) || image.read_uint(table + 16, 8)? != 8 {
                return None;
            }
            let callback = image.slot(table + 32, Slots::InCode)?;
            (image.slot(table + 40, Slots::InCode)? == callback).then_some((callback, size))
        })
        .collect()
}

pub(super) fn locate(image: &Image, leyline: &Leyline) -> Result<(usize, usize, usize, Option<usize>), String> {
    let mark = functions_referencing(image, b"SERVER_FOLDER_MARK_AS_READ");
    let settings = functions_referencing(image, b"SERVER_FOLDER_SETTINGS");
    let [rows] = mark.intersection(&settings).copied().collect::<Vec<_>>()[..] else {
        return Err("no unique folder menu".into());
    };
    let (_, end) = image.function_bounds(rows).ok_or("folder menu bounds missing")?;
    let mut grow = false;
    let mut stride = false;
    let callee = |op| match op {
        Op::Call(Target::Direct(at)) => Some(at),
        Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InCode),
        _ => None,
    };
    flow::walk::<()>(image, rows, end, |ins, state| {
        if matches!(ins.op, Op::Call(_)) {
            grow |= callee(ins.op) == Some(leyline.grow);
            stride |= state.argument(2) == Value::Constant(leyline.size as u64);
        }
        ControlFlow::Continue(())
    });
    if !grow || !stride {
        return Err("folder menu rows differ from server rows".into());
    }
    let (start, end) = image
        .only_caller(rows)
        .and_then(|at| image.function_bounds(at))
        .ok_or("no unique folder menu caller")?;
    let abi = arguments::abi(image).map_err(|err| err.describe("folder menu"))?;
    let output = flow::output_register(abi);
    let first_arg = u8::from(!image.arm64);
    flow::walk(image, start, end, |ins, state| {
        if callee(ins.op) == Some(rows)
            && matches!(state.value(output), Value::Stack(_))
            && state.argument(first_arg as usize + 1) == Value::Argument(first_arg)
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .ok_or("folder menu id missing")?;
    let field = |arg, offset, size| Value::Loaded {
        from: Holder::Argument(arg),
        offset,
        size,
    };
    let mut clicks = HashSet::new();
    for (factory, capture_size) in callbacks(image, start, end) {
        let Some((from, to)) = image.function_bounds(factory) else {
            continue;
        };
        for (click, size) in callbacks(image, from, to) {
            let captures = flow::walk(image, from, to, |ins, state| {
                if let Op::Call(_) = ins.op
                    && let Value::Stack(base) = state.argument(0)
                    && state.pointee(Value::Stack(base)) == field(first_arg + 1, 0, 16)
                    && state.pointee(Value::Stack(base + 16)) == field(first_arg + 1, 16, 8)
                    && state.pointee(Value::Stack(base + size as i64 - 8))
                        == field(first_arg, capture_size as i64 - 8, 8)
                {
                    return ControlFlow::Break(());
                }
                ControlFlow::Continue(())
            });
            if captures.is_none() {
                continue;
            }
            let Some((begin, finish)) = image.function_bounds(click) else {
                continue;
            };
            let id = field(0, size as i64 - 8, 8);
            let mut reads_row = false;
            flow::walk::<()>(image, begin, finish, |ins, state| {
                if matches!(ins.op, Op::Call(_)) {
                    reads_row |= state.argument(0) == Value::Argument(0);
                    if reads_row && state.argument(3) == id {
                        clicks.insert((click, size - 8));
                    }
                }
                ControlFlow::Continue(())
            });
        }
    }
    let [(click, offset)] = clicks.into_iter().collect::<Vec<_>>()[..] else {
        return Err("no unique folder menu click".into());
    };
    arguments::forwards(image, rows, 5 + first_arg as usize).map_err(|err| err.describe("folder menu"))?;
    arguments::forwards(image, click, 4).map_err(|err| err.describe("folder click"))?;
    let first = functions_referencing(image, b"MOVE_TO_LIST_FIRST");
    let last = functions_referencing(image, b"MOVE_TO_LIST_LAST");
    let mut submenus = HashSet::new();
    for (_, table) in flow::addresses(image, start, end) {
        if image.read_uint(table + 8, 8) != Some(16) || image.read_uint(table + 16, 8) != Some(8) {
            continue;
        }
        for offset in [24, 32] {
            let Some((from, to)) = image
                .slot(table + offset, Slots::InCode)
                .and_then(|at| image.function_bounds(at))
            else {
                continue;
            };
            let id = first_arg as usize + 1;
            flow::walk_with_output::<()>(image, from, to, |ins, state| {
                if let Some(target) = callee(ins.op)
                    && state.value(output) == Value::Output
                    && state.argument(id) == field(0, 8, 8)
                    && let Value::Returned(Some(text)) = state.argument(id + 1)
                    && state.argument(id + 2) == Value::SecondReturned(Some(text))
                    && first.contains(&target)
                    && last.contains(&target)
                {
                    submenus.insert(target);
                }
                ControlFlow::Continue(())
            });
        }
    }
    let submenu = match submenus.into_iter().collect::<Vec<_>>()[..] {
        [at] if arguments::forwards(image, at, 4 + first_arg as usize).is_ok() => Some(at),
        _ => None,
    };
    Ok((rows, click, offset, submenu))
}

pub(super) fn details(id: u64) -> MenuDetails {
    MenuDetails {
        subject: Some(("folderId", id)),
        ..MenuDetails::default()
    }
}

extern "C-unwind" fn rows(cx: usize, id: u64, a3: usize, a4: usize, collapsed: u8) -> RawVecMenuEntry {
    // SAFETY: the sole caller passes the output vector, context, folder id, two words and a flag.
    let original: extern "C-unwind" fn(usize, u64, usize, usize, u8) -> RawVecMenuEntry =
        unsafe { core::mem::transmute(ROWS.load(Ordering::Acquire)) };
    let mut out = original(cx, id, a3, a4, collapsed);
    append_leyline_items((&raw mut out) as usize, "folder-context", details(id));
    out
}

extern "C-unwind" fn submenu(closure: usize, folder: u64, id: *const u8, len: usize) -> RawVecMenuEntry {
    if let Some(out) = leyline_submenu(LeylineSubject::Folder(folder), id, len) {
        return out;
    }
    // SAFETY: locate verifies the folder id and string slice passed to the original builder.
    let original: extern "C-unwind" fn(usize, u64, *const u8, usize) -> RawVecMenuEntry =
        unsafe { core::mem::transmute(SUBMENU.load(Ordering::Acquire)) };
    original(closure, folder, id, len)
}

extern "C-unwind" fn click(closure: *const u8, a1: usize, a2: usize, a3: usize) {
    let ours = catch_unwind(AssertUnwindSafe(|| {
        let offset = ID_OFFSET.load(Ordering::Acquire);
        // SAFETY: the row factory captures the SharedString first and the folder id last.
        let (row, id) = unsafe {
            (
                read_shared_string(closure)?,
                closure.add(offset).cast::<u64>().read_unaligned(),
            )
        };
        Some(click_leyline_row(&row, LeylineSubject::Folder(id)))
    }));
    if let Ok(Some(true)) = ours {
        return;
    }
    // SAFETY: the click trampoline is published before the four-argument callback is hooked.
    let original: extern "C-unwind" fn(*const u8, usize, usize, usize) =
        unsafe { core::mem::transmute(CLICK.load(Ordering::Acquire)) };
    original(closure, a1, a2, a3)
}

pub(super) fn install(image: &Image, leyline: &Leyline) -> Result<usize, String> {
    let (builder, handler, offset, children) = locate(image, leyline)?;
    ID_OFFSET.store(offset, Ordering::Release);
    let mut hooks = vec![
        (handler, click as *const () as usize, &CLICK),
        (builder, rows as *const () as usize, &ROWS),
    ];
    if let Some(target) = children.filter(|_| leyline.submenu_flag.is_some()) {
        hooks.push((target, submenu as *const () as usize, &SUBMENU));
    }
    // SAFETY: locate checked the argument lists and the row layout against the server menu.
    unsafe { Hook::install_all(&hooks) }.map_err(|(_, err)| err)?;
    Ok(builder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_api::user_settings;

    #[test]
    fn folder_menu_keeps_signed_ids_and_their_colors() {
        let _lock = crate::api::settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        user_settings::ingest(
            "READY",
            &json!({"user_settings":{"guild_folders":[{"id":"-1","color":255}]}}),
        );
        let mut payload = json!({});
        details(u64::MAX).add_to(&mut payload);
        assert_eq!(payload, json!({"folderId":u64::MAX.to_string(),"folderColor":255}));
        user_settings::reset();
    }
}
