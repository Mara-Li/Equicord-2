use std::ops::ControlFlow;

use serde_json::json;

use super::{BASICS, CONTROLS, Div, EntityLookup, Gpui, INPUTS, SharedString};
use crate::patches::locate::functions_referencing;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image, Slots};
use crate::utils::ops::{Op, Target};

#[derive(Debug, PartialEq)]
pub(super) struct Editor {
    pub render: usize,
    pub caller: usize,
    pub body: usize,
    pub save: usize,
    pub field: usize,
    pub timer: usize,
}

fn fields(image: &Image, start: usize, lookup: EntityLookup, render: bool) -> Option<(usize, usize)> {
    let (_, end) = image.function_bounds(start)?;
    let model = u8::from(render && !image.arm64);
    let context = model + if render { 2 } else { 1 };
    let mut handles = Vec::new();
    let mut reads = Vec::new();
    let mut checks = Vec::new();
    let mut timers = Vec::new();
    let load = |value| match value {
        Value::Loaded {
            from: Holder::Argument(n),
            offset,
            size,
        } if n == model => Some((offset, size)),
        _ => None,
    };
    flow::walk::<()>(image, start, end, |ins, state| {
        if let Op::Load { mem, size, .. } = ins.op
            && let Some(read) = load(state.load(mem, 0, size))
        {
            reads.push(read);
        }
        if let Some(test) = state.test(ins)
            && let Some((at, _)) = load(test.lhs)
        {
            checks.push((at, test.rhs));
        }
        let dest = match ins.op {
            Op::Call(Target::Direct(dest)) => Some(dest),
            Op::Call(Target::Slot(slot)) => image.slot(slot, Slots::InImage),
            _ => None,
        };
        let Some(dest) = dest else {
            return ControlFlow::Continue(());
        };
        if dest == lookup.function {
            let map = Value::Offset {
                from: Holder::Loaded {
                    from: Root::Argument(context),
                    offset: 0,
                },
                offset: lookup.entities as i64,
            };
            if state.argument(0) == map
                && let Some((field, 4)) = load(state.argument(1))
                && load(state.argument(2)) == Some((field + 4, 4))
            {
                handles.push(field);
            }
        } else if render
            && let Some((at, 1 | 4)) = load(state.argument(usize::from(!image.arm64)))
            && let Some((start, end)) = image.function_bounds(dest)
            && flow::addresses(image, start, end).iter().any(|&(_, addr)| {
                let key = b"CUSTOM_STATUS_DONT_CLEAR";
                image.read(addr, key.len()) == Some(key)
            })
        {
            timers.push(at);
        }
        ControlFlow::Continue(())
    });
    let &field = handles.first()?;
    let expected = if render { 2 } else { 1 };
    if handles.len() != expected
        || handles.iter().any(|&at| at != field)
        || !checks.contains(&(0, Value::Constant(2)))
        || !checks.contains(&(16, Value::Constant(0)))
        || !reads.contains(&(24, 8))
    {
        return None;
    }
    let timer = if render {
        let [timer] = timers[..] else { return None };
        timer
    } else {
        if !reads.contains(&(8, 8)) || !reads.contains(&(32, 1)) {
            return None;
        }
        let &(timer, _) = reads
            .iter()
            .find(|&&(at, size)| at > field && size == 1 && reads.contains(&(at + 1, 1)))?;
        timer
    };
    (field >= 40 && timer > field + 32).then_some((field as usize, timer as usize))
}

pub(super) fn locate(image: &Image, lookup: EntityLookup, child: usize) -> Result<Editor, String> {
    let renders = functions_referencing(image, b"cs-save");
    let inputs = functions_referencing(image, b"custom-status-input");
    let mut candidates = renders.intersection(&inputs);
    let (&render, None) = (candidates.next().ok_or("status editor missing")?, candidates.next()) else {
        return Err("ambiguous status editor".into());
    };
    let caller = image.only_caller(render).ok_or("status editor caller not unique")?;
    arguments::forwards(image, render, if image.arm64 { 3 } else { 4 }).map_err(|err| err.describe("status editor"))?;
    let (_, end) = image.function_bounds(render).ok_or("status editor has no bounds")?;
    let labels = flow::addresses(image, render, end);
    let at = |name: &[u8]| {
        labels
            .iter()
            .find(|(_, addr)| image.read(*addr, name.len()) == Some(name))
            .map(|&(site, _)| site)
    };
    let input = at(b"cs-input").ok_or("status input missing")?;
    let button = at(b"cs-save").ok_or("status save missing")?;
    let rows: Vec<_> = image
        .branches_of(render, Callees::DIRECT_AND_SLOT_CALLS)
        .into_iter()
        .filter(|&(site, target)| target == child && (input..button).contains(&site))
        .collect();
    let [_, (body, _)] = rows[..] else {
        return Err(format!("status body has {} rows", rows.len()));
    };
    let (field, timer) = fields(image, render, lookup, true).ok_or("status fields missing")?;
    let mut saves: Vec<_> = functions_referencing(image, b"custom-status")
        .into_iter()
        .flat_map(|close| image.callers(close))
        .filter_map(|site| image.function_start(site))
        .filter(|&start| {
            image
                .callees(start, Callees::DIRECT_AND_SLOT_CALLS)
                .contains(&lookup.function)
        })
        .filter(|&start| fields(image, start, lookup, false) == Some((field, timer)))
        .collect();
    saves.sort_unstable();
    saves.dedup();
    let [save] = saves[..] else {
        return Err(format!("{} matching status saves", saves.len()));
    };
    Ok(Editor {
        render,
        caller,
        body,
        save,
        field,
        timer,
    })
}

static EDITOR: std::sync::OnceLock<Editor> = std::sync::OnceLock::new();
thread_local! {
    static DRAFT: std::cell::Cell<Option<String>> = const { std::cell::Cell::new(None) };
}

pub(super) fn install(image: &Image, lookup: EntityLookup) -> Result<(), String> {
    let child = BASICS.get().ok_or("missing row builder")?.div_child;
    let editor = locate(image, lookup, child)?;
    let (site, render) = (editor.caller, editor.render);
    replace_direct_call(image, editor.body, child, body as *const () as usize, || Ok(()))?;
    replace_direct_call(image, site, render, entry as *const () as usize, || {
        EDITOR.set(editor).map_err(|_| "status editor already installed")
    })
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn entry() {
    core::arch::naked_asm!("mov x3, x8", "b {}", sym render);
}

#[cfg(not(target_arch = "aarch64"))]
unsafe extern "C-unwind" fn entry(out: usize, model: usize, window: usize, cx: usize) -> usize {
    // SAFETY: the render call passes the output first on x86-64.
    unsafe { render(model, window, cx, out) }
}

#[cfg(target_arch = "aarch64")]
type ResultWords = crate::utils::arm64::Pair;
#[cfg(not(target_arch = "aarch64"))]
type ResultWords = usize;

unsafe extern "C-unwind" fn render(model: usize, window: usize, cx: usize, out: usize) -> ResultWords {
    let editor = EDITOR.get().unwrap();
    let snapshot = if let Some(inputs) = INPUTS.get()
        && crate::plugins::is_enabled("StatusPresets", false, false)
        && CONTROLS.get().is_some()
    {
        // SAFETY: both editor reads and Save use this FieldState and App map. The editor owns them until render returns.
        unsafe { editor.snapshot(model as *const u8, cx as *const usize, inputs.lookup, inputs.value_at) }
    } else {
        None
    };
    struct Previous(Option<String>);
    impl Drop for Previous {
        fn drop(&mut self) {
            DRAFT.set(self.0.take());
        }
    }
    let _previous = Previous(DRAFT.replace(snapshot));
    // SAFETY: locate checked the render arguments and the original call's output register.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        {
            crate::utils::arm64::call_sret(editor.render, out as *mut u8, [model, window, cx, 0, 0, 0, 0, 0])
        }
        #[cfg(not(target_arch = "aarch64"))]
        {
            let original: extern "C-unwind" fn(usize, usize, usize, usize) -> usize =
                std::mem::transmute(editor.render);
            original(out, model, window, cx)
        }
    }
}

unsafe extern "C-unwind" fn body(parent: *mut Div, child: *mut Div) -> Div {
    // SAFETY: the replaced Div::child call moves both Divs and returns a Div through the platform's hidden output pointer.
    let row = unsafe { Gpui.child(parent.read(), child.read()) };
    let Some(value) = DRAFT.take() else { return row };
    Gpui.button_for_icon_owned(row, "equicord-keep-status", &value, "Keep", 1, 1, None, |value| {
        if crate::plugins::is_enabled("StatusPresets", false, false) {
            crate::bridge::ui_action("StatusPresets", "StatusPresets", "keepDraft", Some(value.to_owned()));
        }
    })
}

impl Editor {
    unsafe fn snapshot(
        &self,
        model: *const u8,
        cx: *const usize,
        map: EntityLookup,
        value_at: usize,
    ) -> Option<String> {
        // SAFETY: locate verified the entity handle and timer reads. The modal input locator checked the string offset.
        unsafe {
            let [generation, slot] = model.add(self.field).cast::<[u32; 2]>().read();
            let lookup: extern "C" fn(usize, u32, u32) -> *const u8 = std::mem::transmute(map.function);
            let state = lookup(cx.read() + map.entities, generation, slot);
            if state.is_null() {
                return None;
            }
            let bytes = SharedString::bytes_at(state.add(value_at), 4096).ok()?;
            draft(model, model.add(self.timer).read(), std::str::from_utf8(bytes).ok()?)
        }
    }
}

unsafe fn draft(model: *const u8, timer: u8, text: &str) -> Option<String> {
    let clear_after = match timer {
        0 => json!("TODAY"),
        1 => json!(14_400_000),
        2 => json!(3_600_000),
        3 => json!(1_800_000),
        4 => serde_json::Value::Null,
        _ => return None,
    };
    let text = text.trim();
    let emoji = model.cast::<usize>();
    // SAFETY: the editor owns the optional emoji and its Arc name. Save reads the payload only for tags 0 and 1.
    let info = unsafe {
        match emoji.read() {
            tag @ (0 | 1) => {
                let id = if tag == 1 {
                    Some(std::num::NonZeroUsize::new(emoji.add(1).read())?.to_string())
                } else {
                    None
                };
                let arc = emoji.add(2).read();
                let name = if arc == 0 && id.is_some() {
                    ""
                } else {
                    if !crate::utils::sys::is_plausible_ptr(arc) {
                        return None;
                    }
                    let name = [usize::from(crate::api::ARC_TAG), arc, emoji.add(3).read()];
                    std::str::from_utf8(SharedString::bytes_at(name.as_ptr().cast(), 256).ok()?).ok()?
                };
                if id.is_none() && name.is_empty() {
                    return None;
                }
                json!({"id":id, "name":name, "animated":tag==1 && model.add(32).read()==1})
            }
            2 if !text.is_empty() => serde_json::Value::Null,
            _ => return None,
        }
    };
    Some(json!({"text":text,"emojiInfo":info,"clearAfter":clear_after}).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_snapshot_copies_the_current_field_and_skips_missing_handles() {
        extern "C" fn lookup(map: usize, generation: u32, slot: u32) -> *const u8 {
            if (generation, slot) == (7, 3) {
                map as *const u8
            } else {
                std::ptr::null()
            }
        }
        let editor = Editor {
            render: 0,
            caller: 0,
            body: 0,
            save: 0,
            field: 40,
            timer: 48,
        };
        let mut model = [2u64, 0, 0, 0, 0, 7 | (3 << 32), 3];
        let map = EntityLookup {
            function: lookup as *const () as usize,
            entities: 8,
        };
        #[repr(C)]
        struct App(u64, u64, SharedString);
        let mut app = App(0, 0, SharedString::new("Before"));
        let snapshot = |model: &[u64; 7], app: &App| {
            let cx = std::ptr::from_ref(app) as usize;
            // SAFETY: the mock lookup returns the field at app + 8, with the string another 8 bytes in.
            unsafe { editor.snapshot(model.as_ptr().cast(), &cx, map, 8) }
        };
        let before = snapshot(&model, &app).unwrap();
        app.2 = SharedString::new("After");
        assert!(snapshot(&model, &app).unwrap().contains("After"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&before).unwrap(),
            json!({"text":"Before","clearAfter":1_800_000,"emojiInfo":null})
        );
        model[5] = 0;
        assert!(snapshot(&model, &app).is_none());
    }

    #[test]
    fn status_drafts_keep_emoji_and_clear_times() {
        let mut name = [0u64; 3];
        let mut model = [2usize, 0, 0, 0, 0];
        let read = |model: &[usize; 5], timer, text| {
            // SAFETY: the fixture holds the whole emoji and keeps the name buffer alive through the call.
            let value = unsafe { draft(model.as_ptr().cast(), timer, text) }?;
            serde_json::from_str::<serde_json::Value>(&value).ok()
        };
        for (timer, expected) in [
            json!("TODAY"),
            json!(14_400_000),
            json!(3_600_000),
            json!(1_800_000),
            json!(null),
        ]
        .into_iter()
        .enumerate()
        {
            let value = read(&model, timer as u8, "  Lunch  ").unwrap();
            assert_eq!(value, json!({"text":"Lunch","emojiInfo":null,"clearAfter":expected}));
        }
        assert!(read(&model, 0, " ").is_none());
        assert!(read(&model, 5, "Lunch").is_none());
        name[2] = u32::from_ne_bytes(*"🌙".as_bytes().first_chunk().unwrap()) as u64;
        model = [0, 0, name.as_ptr() as usize, 4, 0];
        assert_eq!(
            read(&model, 0, "").unwrap()["emojiInfo"],
            json!({"id":null,"name":"🌙","animated":false})
        );
        name[2] = u32::from_ne_bytes(*b"wave") as u64;
        model = [1, 123456789012345678, name.as_ptr() as usize, 4, 1];
        assert_eq!(
            read(&model, 1, "Hello").unwrap()["emojiInfo"],
            json!({"id":"123456789012345678","name":"wave","animated":true})
        );
        model[3] = 257;
        assert!(read(&model, 0, "Hello").is_none());
        model[0] = 3;
        assert!(read(&model, 0, "Hello").is_none());
    }
}
