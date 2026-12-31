pub(crate) fn replace(original: &str, prefix: &str) -> Option<String> {
    if prefix.is_empty() || prefix.contains('\0') {
        return None;
    }
    for base in [
        "Discord",
        "Discord Canary",
        "Discord PTB",
        "Discord Development",
        "Discord Phoenix",
    ] {
        if let Some(rest) = original.strip_prefix(base)
            && (rest.is_empty() || rest.starts_with(" | ") || rest.starts_with(" - "))
        {
            return Some(format!("{prefix}{rest}"));
        }
    }
    None
}

#[cfg(all(target_arch = "x86_64", any(test, target_os = "linux")))]
pub(crate) mod linux {
    use std::ops::ControlFlow;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::api::settings_model;
    use crate::patches::locate::functions_referencing;
    use crate::utils::flow::{self, Value};
    use crate::utils::image::{Image, Slots};
    use crate::utils::ops::Op;

    static X11: AtomicUsize = AtomicUsize::new(0);
    static WAYLAND: AtomicUsize = AtomicUsize::new(0);

    type SetTitle = extern "C-unwind" fn(usize, *const u8, usize);

    fn locate(image: &Image) -> Result<[usize; 2], String> {
        let names = functions_referencing(image, b"X11 ChangeProperty8 on WM_NAME failed.");
        let utf8 = functions_referencing(image, b"X11 ChangeProperty8 on _NET_WM_NAME failed.");
        let mut common = names.intersection(&utf8);
        let (Some(&x11), None) = (common.next(), common.next()) else {
            return Err("X11 title setter not unique".into());
        };
        let (_, end) = image.function_bounds(x11).ok_or("missing X11 title bounds")?;
        let write = flow::walk(image, x11, end, |insn, state| {
            if matches!(insn.op, Op::Call(_))
                && state.argument(4) == Value::Constant(39)
                && state.argument(5) == Value::Constant(31)
                && state.argument(6) == Value::Constant(8)
                && state.argument(8) == Value::Argument(1)
                && state.argument(9) == Value::Argument(2)
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        write.ok_or("unrecognized X11 title arguments")?;
        let tables = |file: &[u8]| {
            image
                .functions_in_file(file)
                .into_iter()
                .flat_map(|(start, end)| flow::addresses(image, start, end))
                .map(|(_, at)| at)
                .filter(|&at| {
                    image.read_uint(at + 16, 8) == Some(8)
                        && image
                            .read_uint(at + 8, 8)
                            .is_some_and(|size| size > 0 && size.is_multiple_of(8))
                        && image.slot(at, Slots::InCode).is_some()
                        && image.slot(at + 24, Slots::InCode).is_some()
                })
                .collect::<std::collections::BTreeSet<_>>()
        };
        let refs = image.pointer_refs(x11);
        let mut offsets = tables(b"gpui_platform_linux/src/linux/x11/client.rs")
            .into_iter()
            .flat_map(|table| refs.iter().filter_map(move |at| at.checked_sub(table)))
            .filter(|offset| (24..768).contains(offset) && offset.is_multiple_of(8));
        let (Some(slot), None) = (offsets.next(), offsets.next()) else {
            return Err("X11 title slot not unique".into());
        };
        let windows = image.functions_in_file(b"gpui_platform_linux/src/linux/wayland/window.rs");
        let mut candidates = tables(b"gpui_platform_linux/src/linux/wayland/client.rs")
            .into_iter()
            .filter_map(|table| image.slot(table + slot, Slots::InCode))
            .filter(|&target| {
                let Some(&(_, end)) = windows.iter().find(|&&(start, _)| start == target) else {
                    return false;
                };
                let mut copy = None;
                flow::walk(image, target, end, |insn, state| {
                    if let Op::Call(callee) = insn.op
                        && matches!(state.argument(0), Value::Loaded { .. })
                        && state.argument(1) == Value::Argument(1)
                        && state.argument(2) == Value::Argument(2)
                        && copy.replace(callee) == Some(callee)
                    {
                        return ControlFlow::Break(());
                    }
                    ControlFlow::Continue(())
                })
                .is_some()
            });
        let (Some(wayland), None) = (candidates.next(), candidates.next()) else {
            return Err("Wayland title setter not unique".into());
        };
        for target in [x11, wayland] {
            crate::utils::arguments::forwards(image, target, 3).map_err(|err| err.describe("window title"))?;
        }
        Ok([x11, wayland])
    }

    extern "C-unwind" fn set_title<const IS_WAYLAND: bool>(window: usize, bytes: *const u8, len: usize) {
        let slot = if IS_WAYLAND { &WAYLAND } else { &X11 };
        // SAFETY: Both checked setters borrow the title bytes for this call. Each hook publishes its own trampoline first.
        let original: SetTitle = unsafe { std::mem::transmute(slot.load(Ordering::Acquire)) };
        if !bytes.is_null() && (1..=16384).contains(&len)
            && settings_model::get_or("plugins.Title.enabled", false)
            // SAFETY: The setter forwards this pointer and byte count to the platform together.
            && let Ok(title) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(bytes, len) })
            && let Some(next) = super::replace(title, settings_model::value("plugins.Title.title")
                .as_ref().and_then(|v| v.as_str()).unwrap_or("Equicord"))
        {
            return original(window, next.as_ptr(), next.len());
        }
        original(window, bytes, len);
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn install(image: &Image) -> String {
        let [x11, wayland] = match locate(image) {
            Ok(found) => found,
            Err(err) => return format!("title: {err}"),
        };
        let mut status = Vec::new();
        for (name, target, detour, slot) in [
            ("X11", x11, set_title::<false> as SetTitle, &X11),
            ("Wayland", wayland, set_title::<true> as SetTitle, &WAYLAND),
        ] {
            // SAFETY: The platform vtables and string arguments were verified by locate.
            match unsafe { crate::utils::hook::Hook::install(target, detour as usize, slot) } {
                Ok(hook) => {
                    std::mem::forget(hook);
                    status.push(format!("{name} at {:#x}", target - image.base));
                }
                Err(err) => status.push(format!("{name} hook failed: {err}")),
            }
        }
        format!("title: {}", status.join(", "))
    }

    #[test]
    fn locates_linux_window_titles() {
        use crate::utils::pins::{Address, Pins};
        let Some((_memory, image)) = crate::utils::image::testing::load("EQUICORD_TEST_ELF") else {
            return;
        };
        let [x11, wayland] = locate(&image).unwrap();
        let mut pins = Pins::open(&image, "title");
        pins.pin("x11", Address(x11 - image.base));
        pins.pin("wayland", Address(wayland - image.base));
    }

    #[test]
    fn linux_window_titles_keep_the_channel_and_respect_empty_prefixes() {
        extern "C-unwind" fn capture(expected: usize, bytes: *const u8, len: usize) {
            // SAFETY: The fixture passes the expected string and the setter borrows the actual title.
            unsafe {
                assert_eq!(
                    &*(expected as *const &str),
                    &std::str::from_utf8(std::slice::from_raw_parts(bytes, len)).unwrap()
                );
            }
        }
        let _lock = settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        let enabled = "plugins.Title.enabled";
        let title = "plugins.Title.title";
        let old_enabled = settings_model::value(enabled);
        let old_title = settings_model::value(title);
        X11.store(capture as *const () as usize, Ordering::Release);
        WAYLAND.store(capture as *const () as usize, Ordering::Release);
        for (active, prefix, text, expected) in [
            (true, "Test 🔔", "Discord Phoenix | #chat", "Test 🔔 | #chat"),
            (true, "Test", "Discord - A", "Test - A"),
            (true, "", "Discord", "Discord"),
            (true, "Test", "Discordian", "Discordian"),
            (false, "Test", "Discord", "Discord"),
        ] {
            settings_model::write_quiet(enabled, Some(active.into()));
            settings_model::write_quiet(title, Some(prefix.into()));
            for setter in [set_title::<true> as SetTitle, set_title::<false>] {
                setter(&expected as *const &str as usize, text.as_ptr(), text.len());
            }
        }
        settings_model::write_quiet(enabled, old_enabled);
        settings_model::write_quiet(title, old_title);
        X11.store(0, Ordering::Release);
        WAYLAND.store(0, Ordering::Release);
    }
}
