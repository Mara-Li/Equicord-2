// The chat input keeps its text in a RichTextState entity the chat pane owns. The chat bar's hook on the
// composer builder hands each pane here after it is drawn, and the text is read out of its editor. Phoenix's
// typing call reads the same editor, which is where its offsets come from. Edits go through the replace call
// Phoenix's Paste as Plain Text makes, inside an update of the editor on the main thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::api::{gateway, state};
use crate::patches::locate::functions_referencing;
use crate::patches::open_channel;
use crate::plugin_api::{extensions, notifications};
use crate::plugins::natives;
use crate::utils::flow::{self, Holder};
use crate::utils::image::{Image, Slots};
use crate::utils::ops::{self, Mem, Op, Operand, Target};

const EDITOR_TYPE: &str = "mana_gpui::components::rich_text::state::RichTextState";
const PASTE_PLAIN_ID: &[u8] = b"paste-as-plain-text";
const TEXT_LIMIT: usize = 32 << 10;
const MOST_CHANNELS: usize = 512;
const MOST_PANES: usize = 8;
const MOST_EDITS: usize = 16;

#[derive(Debug)]
pub(super) struct Fields {
    editor: usize,
    lookup: usize,
    entities: usize,
    text: usize,
}

#[derive(Debug)]
struct Edits {
    replace: usize,
    paste_plain: bool,
    marked_tag: usize,
    marked: usize,
    selection: usize,
}

#[derive(Clone)]
struct Draft {
    text: String,
    timestamp: u64,
}

#[derive(Clone, Copy)]
struct Pane {
    view: [u64; 4],
    channel: u64,
    handle: [u64; 4],
    selection: [usize; 2],
    seen: Instant,
}

enum Edit {
    Insert(String, Option<u64>),
    Set(String),
    Replace {
        channel: u64,
        draft: String,
        start: usize,
        end: usize,
        caret: Option<usize>,
        text: String,
    },
}

pub(super) static FIELDS: OnceLock<Fields> = OnceLock::new();
static EDITS: OnceLock<Edits> = OnceLock::new();
static DRAFTS: LazyLock<Mutex<HashMap<u64, Draft>>> = LazyLock::new(Mutex::default);
static PANES: LazyLock<Mutex<HashMap<u64, Pane>>> = LazyLock::new(Mutex::default);
static WAITING: AtomicUsize = AtomicUsize::new(0);

fn loaded(value: flow::Value, holder: Holder) -> Option<(i64, u8)> {
    match value {
        flow::Value::Loaded { from, offset, size } if from == holder => Some((offset, size)),
        _ => None,
    }
}

fn locate(image: &Image) -> Result<Fields, String> {
    let mut entries: Vec<usize> = image
        .functions_at_column(b"ops/typing.rs", 14)
        .into_iter()
        .map(|(start, _)| start)
        .collect();
    entries.dedup();
    let [entry] = entries[..] else {
        return Err(format!("typing entry not unique ({} matches)", entries.len()));
    };
    let named = functions_referencing(image, EDITOR_TYPE.as_bytes());
    let mut callers = image.callers(entry);
    if image.arm64 {
        for site in std::mem::take(&mut callers) {
            if image.function_bounds(site) == Some((site, site + 4)) {
                callers.extend(image.callers(site));
            } else {
                callers.push(site);
            }
        }
    }
    let mut found: Vec<Fields> = callers
        .into_iter()
        .filter_map(|site| image.function_start(site))
        .filter(|caller| named.contains(caller))
        .filter_map(|caller| {
            // `lookup(app + entities, [pane + editor], [pane + editor + 4])` finds the RichTextState, and the text's
            // pointer and length are the first two words loaded out of it.
            let (start, end) = image.function_bounds(caller)?;
            let mut entities = None;
            let mut call: Option<(usize, usize, usize)> = None;
            let mut text = None;
            flow::walk(image, start, end, |insn, state| {
                match (insn.op, call) {
                    (Op::Add { src, imm, .. }, None)
                        if loaded(state.value(src), Holder::Argument(1)) == Some((0, 8)) =>
                    {
                        entities = Some(imm as usize);
                    }
                    (Op::Call(target), None) => {
                        let target = match target {
                            Target::Direct(at) => Some(at),
                            Target::Slot(slot) => image.slot(slot, Slots::InImage),
                            Target::Register(_) | Target::Memory(_) => None,
                        };
                        if let (Some(target), Some((editor, 4)), Some((high, 4)), Some(entities)) = (
                            target,
                            loaded(state.argument(1), Holder::Argument(0)),
                            loaded(state.argument(2), Holder::Argument(0)),
                            entities,
                        ) && high == editor + 4
                        {
                            call = Some((target, editor as usize, entities));
                        }
                    }
                    (Op::Load { mem, size: 8, pair, .. }, Some((lookup, ..))) => {
                        let Some((offset, 8)) = loaded(state.load(mem, 0, 8), Holder::Returned(Some(lookup))) else {
                            return ControlFlow::Continue(());
                        };
                        if text == Some(offset - 8) {
                            return ControlFlow::Break(());
                        }
                        text = Some(offset);
                        if pair.is_some() {
                            return ControlFlow::Break(());
                        }
                    }
                    _ => {}
                }
                ControlFlow::Continue(())
            })?;
            let (lookup, editor, entities) = call?;
            Some(Fields {
                editor,
                lookup,
                entities,
                text: text? as usize,
            })
        })
        .collect();
    if found.len() != 1 {
        return Err(format!("the chat pane's typing call is in {} functions", found.len()));
    }
    Ok(found.remove(0))
}

#[cfg(any(target_arch = "aarch64", test))]
pub(super) fn arm64_fields(image: &Image, caller: usize, render: usize) -> Result<Fields, String> {
    use crate::utils::flow::{Root, Value};

    crate::utils::arguments::forwards(image, caller, 8).map_err(|err| err.describe("composer render caller"))?;
    let (_, end) = image.function_bounds(caller).ok_or("composer caller bounds missing")?;
    flow::walk_with_output(image, caller, end, |insn, state| {
        if matches!(insn.op, Op::Call(Target::Direct(target)) if target == render)
            && state.argument(0) == Value::Argument(0)
            && state.argument(1) == Value::Argument(1)
            && state.argument(4) == Value::Argument(4)
            && state.value(ops::Reg(8)) == Value::Output
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .ok_or("composer caller does not forward the pane, channel, context and output")?;

    let fields = locate(image)?;
    let (_, end) = image.function_bounds(render).ok_or("composer render bounds missing")?;
    let entities = Value::Offset {
        from: Holder::Loaded {
            from: Root::Argument(4),
            offset: 0,
        },
        offset: fields.entities as i64,
    };
    flow::walk_with_output(image, render, end, |insn, state| {
        if matches!(insn.op, Op::Call(Target::Direct(target)) if target == fields.lookup)
            && state.argument(0) == entities
            && loaded(state.argument(1), Holder::Argument(0)) == Some((fields.editor as i64, 4))
            && loaded(state.argument(2), Holder::Argument(0)) == Some((fields.editor as i64 + 4, 4))
        {
            return ControlFlow::Break(());
        }
        ControlFlow::Continue(())
    })
    .ok_or("composer render does not look up the typing editor")?;
    Ok(fields)
}

fn locate_edits(image: &Image, text: usize) -> Result<Edits, String> {
    let sites: Vec<usize> = image
        .find(PASTE_PLAIN_ID)
        .into_iter()
        .flat_map(|at| image.lea_refs(at))
        .collect();
    let [site] = sites[..] else {
        return Err(format!("paste-as-plain-text id not unique ({} matches)", sites.len()));
    };
    let menu = image
        .function_start(site)
        .ok_or("the paste-as-plain-text id is in no function")?;
    // The menu takes the handler's address just before the row's id, the ELF out of its GOT.
    let handler = if image.arm64 {
        flow::addresses(image, menu, site)
            .into_iter()
            .map(|(_, target)| target)
            .rfind(|&target| image.function_start(target) == Some(target))
    } else {
        ops::code(image, menu, site)
            .into_iter()
            .filter_map(|insn| match insn.op {
                Op::Address { target, .. } => Some(target),
                Op::Load {
                    mem: Mem { base: None, offset, .. },
                    size: 8,
                    ..
                } => image.read_uint(offset as usize, 8),
                _ => None,
            })
            .rfind(|&target| image.function_start(target) == Some(target))
    }
    .ok_or("no handler before the paste-as-plain-text id")?;
    // It replaces the marked range when the tag is set and the selection otherwise, `(state, start, end, ...)`.
    let (start, end) = image
        .function_bounds(handler)
        .ok_or("the paste handler has no bounds")?;
    let mut fields = Vec::new();
    let mut tag = None;
    let mut indices = HashMap::new();
    let mut range = [None; 2];
    let edits = flow::walk(image, start, end, |insn, state| {
        use flow::Value::{Argument, Constant};
        if image.arm64 && !matches!(insn.op, Op::Call(_)) {
            indices.retain(|reg: &ops::Reg, _| insn.writes & reg.bit() == 0);
            for (i, slot) in range.iter_mut().enumerate() {
                if insn.writes & ops::Reg(i as u8 + 1).bit() != 0 {
                    *slot = None;
                }
            }
        }
        match insn.op {
            Op::Select { dst, yes, no } if image.arm64 => {
                if let Some(test) = state.test(insn)
                    && test.cond == ops::Cond::NotEqual
                    && !test.and
                    && test.rhs == Constant(0)
                    && let Some((offset, 4)) = loaded(test.lhs, Holder::Argument(0))
                    && offset >= 0
                    && let (Constant(marked), Constant(selection)) = (state.operand(yes), state.operand(no))
                {
                    indices.insert(dst, (offset as usize, marked as usize, selection as usize));
                }
            }
            Op::LoadIndexed {
                dst,
                base: Some(base),
                index,
                shift: 0,
                offset: 0,
                size: 8,
                ..
            } if image.arm64 && matches!(dst.0, 1 | 2) && state.value(base) == Argument(0) => {
                range[dst.0 as usize - 1] = indices.get(&index).copied();
            }
            Op::Add { src, imm, .. } if !image.arm64 && state.value(src) == Argument(0) => fields.push(imm as usize),
            Op::Compare {
                lhs: Operand::Mem(mem),
                rhs: Operand::Imm(0),
            } => {
                if let Some((offset, _)) = loaded(state.load(mem, 0, 1), Holder::Argument(0)) {
                    tag = Some(offset as usize);
                }
            }
            Op::Call(Target::Direct(replace)) => {
                if image.arm64 {
                    if let [
                        Some((first, marked, selection)),
                        Some((last, marked_end, selection_end)),
                    ] = range
                        && first == last
                        && marked_end < text
                        && text < selection
                        && state.argument(5) == Constant(0)
                        && state.argument(6) == Constant(1)
                        && state.argument(7) == Argument(1)
                    {
                        tag = Some(first);
                        fields.extend([marked, marked_end, selection, selection_end]);
                    }
                    indices.clear();
                    range = [None; 2];
                } else {
                    fields.sort_unstable();
                }
                if state.argument(0) == Argument(0)
                    && let Some(marked_tag) = tag
                    && let [marked, marked_end, selection, selection_end] = fields[..]
                    && marked == marked_tag + 8
                    && marked_end == marked + 8
                    && selection.checked_add(8) == Some(selection_end)
                {
                    return ControlFlow::Break(Edits {
                        replace,
                        paste_plain: false,
                        marked_tag,
                        marked,
                        selection,
                    });
                }
                fields.clear();
                tag = None;
            }
            Op::Call(_) | Op::Jump(_) | Op::Return if image.arm64 => {
                indices.clear();
                range = [None; 2];
            }
            _ => {}
        }
        ControlFlow::Continue(())
    })
    .ok_or("Paste as Plain Text does not pick a range and replace it")?;
    if image.arm64 {
        crate::utils::arguments::forwards(image, edits.replace, 8).map_err(|err| err.describe("editor replace"))?;
    }
    let (start, end) = image
        .function_bounds(edits.replace)
        .ok_or("the replace call has no bounds")?;
    let mut loads = Vec::new();
    flow::walk(image, start, end, |insn, state| {
        if let Op::Load { mem, pair, size: 8, .. } = insn.op
            && let Some((offset, 8)) = loaded(state.load(mem, 0, 8), Holder::Argument(0))
        {
            loads.push(offset as usize);
            if pair.is_some() {
                loads.push((offset + 8) as usize);
            }
        }
        if loads.len() >= 2 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    if loads != [text, text + 8] {
        return Err(format!(
            "replace at {:#x} loads {loads:#x?} first, not the text at {text:#x}",
            edits.replace - image.base
        ));
    }
    let entry = if image.read(image.base, 2) == Some(b"MZ") {
        80
    } else {
        72
    };
    let paste_plain = crate::patches::edit_attachments::paste_handler(image, entry).is_ok_and(|paste| {
        image
            .callees(paste, crate::utils::image::Callees::CALLS)
            .contains(&edits.replace)
    });
    Ok(Edits { paste_plain, ..edits })
}

/// # Safety
///
/// `pane` is the ChatPaneView and `cx` its Context the composer builder was called with, on the main thread.
unsafe fn editor(pane: usize, cx: &usize) -> Option<([u64; 4], &[u8], [usize; 2])> {
    let fields = FIELDS.get()?;
    // SAFETY: the caller's promise. The lookup takes the App's entity map and the two halves of the editor's id,
    // and returns null for a released or leased entity. The text is a String at the located offset, checked before
    // it is read, and the editor is not changed while it is drawn.
    unsafe {
        let app = *cx;
        let handle = ((pane + fields.editor) as *const [u64; 4]).read_unaligned();
        let state = editor_state(fields, app, handle[0]);
        if state.is_null() {
            return None;
        }
        let [pointer, len] = (state.add(fields.text) as *const [usize; 2]).read_unaligned();
        if len > TEXT_LIMIT || pointer == 0 {
            return None;
        }
        let selection = EDITS
            .get()
            .filter(|edits| state.add(edits.marked_tag).read() == 0)
            .map(|edits| (state.add(edits.selection) as *const [usize; 2]).read_unaligned())
            .filter(|[start, end]| start <= end && *end <= len)
            .unwrap_or_default();
        Some((handle, std::slice::from_raw_parts(pointer as *const u8, len), selection))
    }
}

#[cfg(any(
    all(any(windows, target_os = "linux"), target_arch = "x86_64"),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub(crate) unsafe fn counts(pane: usize, cx: usize) -> Option<(usize, usize)> {
    let (_, bytes, selection) = unsafe { editor(pane, &*(cx as *const usize)) }?;
    let text = std::str::from_utf8(bytes).ok()?;
    Some((text.encode_utf16().count(), selection_length(text, selection)))
}

pub(crate) unsafe fn remember(pane: usize, channel: u64, cx: usize) {
    if channel == 0 {
        return;
    }
    let Some((handle, bytes, selection)) = (unsafe { editor(pane, &*(cx as *const usize)) }) else {
        return;
    };
    let previous = {
        let mut panes = PANES.lock().unwrap_or_else(|error| error.into_inner());
        if panes.len() >= MOST_PANES && !panes.contains_key(&handle[0]) {
            panes.clear();
        }
        let seen = Instant::now();
        panes.insert(
            handle[0],
            Pane {
                // SAFETY: the live pane Context begins with App followed by the entity handle.
                view: unsafe { (cx as *const u64).add(1).cast::<[u64; 4]>().read_unaligned() },
                channel,
                handle,
                selection,
                seen,
            },
        )
    };
    let switched = previous.as_ref().is_none_or(|pane| pane.channel != channel);
    let mut drafts = DRAFTS.lock().unwrap_or_else(|error| error.into_inner());
    let changed = drafts
        .get(&channel)
        .map_or(!bytes.is_empty(), |draft| draft.text.as_bytes() != bytes);
    if !changed && !switched {
        if previous.is_some_and(|pane| {
            pane.selection != selection && (pane.selection[0] != pane.selection[1] || selection[0] != selection[1])
        }) {
            let Some(draft) = drafts.get(&channel) else { return };
            let selected = selection_length(&draft.text, selection);
            let length = draft.text.encode_utf16().count();
            drop(drafts);
            let data = json!({ "channelId": channel.to_string(), "selected": selected, "length": length });
            gateway::emit("equicord:draft-selection", &data.to_string());
        }
        return;
    }
    if changed && !drafts.contains_key(&channel) && drafts.len() >= MOST_CHANNELS {
        drafts.retain(|_, draft| !draft.text.is_empty());
        if drafts.len() >= MOST_CHANNELS {
            return;
        }
    }
    let text = String::from_utf8_lossy(bytes).into_owned();
    let selected = selection_length(&text, selection);
    let mut data = json!({ "channelId": channel.to_string(), "draft": text, "selected": selected });
    if let Some(pane) = previous.filter(|pane| pane.channel == channel)
        && let Some(range) = inserted_range(
            drafts.get(&channel).map_or("", |draft| &draft.text),
            pane.selection,
            &text,
            selection,
        )
    {
        data["inserted"] = json!(range);
    }
    if changed {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        drafts.insert(channel, Draft { text, timestamp });
    }
    drop(drafts);
    gateway::emit("equicord:draft-change", &data.to_string());
}

fn inserted_range(old: &str, [from, to]: [usize; 2], text: &str, [start, end]: [usize; 2]) -> Option<[usize; 2]> {
    if start != end
        || from >= end
        || from > to
        || old.get(..from)? != text.get(..from)?
        || old.get(to..)? != text.get(end..)?
    {
        return None;
    }
    let offset = text[..from].encode_utf16().count();
    Some([offset, offset + text[from..end].encode_utf16().count()])
}

fn selection_length(text: &str, [start, end]: [usize; 2]) -> usize {
    text.get(start..end).map_or(0, |part| part.encode_utf16().count())
}

/// # Safety
///
/// `app` is the App, on the main thread.
unsafe fn editor_state(fields: &Fields, app: usize, id: u64) -> *mut u8 {
    // SAFETY: the caller's promise. The lookup takes the App's entity map and the two halves of the editor's id,
    // and returns null for a released or leased entity.
    unsafe {
        let lookup: extern "C-unwind" fn(usize, u32, u32) -> *mut u8 = std::mem::transmute(fields.lookup);
        lookup(app + fields.entities, id as u32, (id >> 32) as u32)
    }
}

pub(crate) fn clear_account() {
    PANES.lock().unwrap_or_else(|e| e.into_inner()).clear();
    DRAFTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

fn drafts() -> HashMap<u64, Draft> {
    let Some(user) = state::query("me", "", "")["id"]
        .as_str()
        .and_then(|id| id.parse::<u64>().ok())
    else {
        return HashMap::new();
    };
    let folder = |variable| {
        std::env::var_os(variable)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
    };
    let roots = if let Some(root) = folder("LIBDISCORD_ROAMING_DIR") {
        vec![Some(root)]
    } else {
        vec![
            #[cfg(windows)]
            folder("APPDATA").map(|appdata| appdata.join("DiscordPhoenix")),
            #[cfg(target_os = "linux")]
            folder("XDG_DATA_HOME")
                .or_else(|| Some(folder("HOME")?.join(".local/share")))
                .map(|data| data.join("discord-phoenix")),
            #[cfg(target_os = "macos")]
            folder("HOME").map(|home| home.join("Library/Application Support/discord-phoenix")),
            crate::phoenix_home(),
        ]
    };
    let saved = roots.into_iter().flatten().find_map(|root| {
        std::fs::read_to_string(root.join("accounts").join(user.to_string()).join("drafts.json")).ok()
    });
    let live = DRAFTS.lock().unwrap_or_else(|error| error.into_inner());
    merge_drafts(saved.as_deref().unwrap_or_default(), &live)
}

fn merge_drafts(saved: &str, live: &HashMap<u64, Draft>) -> HashMap<u64, Draft> {
    let mut drafts = HashMap::new();
    if let Ok(Value::Object(saved)) = serde_json::from_str(saved) {
        drafts.extend(saved.into_iter().filter_map(|(key, draft)| {
            let channel = key.strip_suffix(":0")?.parse().ok()?;
            let text = draft["draft"].as_str()?.to_owned();
            Some((
                channel,
                Draft {
                    text,
                    timestamp: draft["timestamp_ms"].as_u64()?,
                },
            ))
        }));
    }
    for (channel, draft) in live {
        if drafts
            .get(channel)
            .is_none_or(|saved| saved.text != draft.text && saved.timestamp <= draft.timestamp)
        {
            drafts.insert(*channel, draft.clone());
        }
    }
    drafts
}

type Replace = extern "C-unwind" fn(*mut u8, usize, usize, *const u8, usize, u8, u8, *mut [u64; 5]);

fn is_link(text: &str) -> bool {
    text.len() <= TEXT_LIMIT
        && !text.chars().any(char::is_whitespace)
        && text.parse::<ureq::http::Uri>().is_ok_and(|url| {
            matches!(url.scheme_str(), Some("http" | "https")) && url.host().is_some_and(|host| !host.is_empty())
        })
}

pub(crate) unsafe fn paste_link(state: *mut u8, item: *const [usize; 3], cx: *const [u64; 5], editing: bool) -> bool {
    let Some(edits) = EDITS.get().filter(|edits| edits.paste_plain) else {
        return false;
    };
    // SAFETY: the paste handler borrows the editor, clipboard item and context used by the located replace call.
    unsafe {
        if (*item)[2] != 1 || state.add(edits.marked_tag).read() != 0 {
            return false;
        }
        if !editing && !PANES.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(*cx)[1]) {
            return false;
        }
        let [start, end] = state.add(edits.selection).cast::<[usize; 2]>().read_unaligned();
        if start >= end {
            return false;
        }
        let Some(text) = crate::components::gpui::Gpui::clipboard_item_text(&*item).filter(|text| is_link(text)) else {
            return false;
        };
        let replace: Replace = std::mem::transmute(edits.replace);
        replace(state, start, end, text.as_ptr(), text.len(), 0, 1, cx.cast_mut());
    }
    true
}

fn image_path(dir: &Path, extension: &str, name: &str) -> Result<PathBuf, String> {
    let nonce = getrandom::u64().map_err(|e| e.to_string())?;
    let id = format!("image-{nonce:016x}");
    let stem = name.split('.').next().unwrap_or_default().trim().to_ascii_uppercase();
    if name.len() > 180
        || name != natives::sanitize_download_filename(name)
        || Path::new(name).extension().and_then(|s| s.to_str()) != Some(extension)
        || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|n| matches!(n, "¹" | "²" | "³") || n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    {
        return Ok(dir.join(format!("{id}.{extension}")));
    }
    let folder = dir.join(id);
    std::fs::create_dir(&folder).map_err(|e| e.to_string())?;
    Ok(folder.join(name))
}

fn expire_images(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_prefix("image-"))
        else {
            continue;
        };
        if id.len() != 16 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let folder = path.extension().is_none() && entry.file_type().is_ok_and(|kind| kind.is_dir());
        let image = if folder {
            let Ok(mut files) = std::fs::read_dir(&path) else {
                continue;
            };
            let (Some(Ok(file)), None) = (files.next(), files.next()) else {
                continue;
            };
            file.path()
        } else {
            path.clone()
        };
        if matches!(image.extension().and_then(|s| s.to_str()), Some("png" | "gif"))
            && let Ok(meta) = image.symlink_metadata()
            && meta.is_file()
            && let Ok(modified) = meta.modified()
            && modified.elapsed().is_ok_and(|age| age.as_secs() > 7 * 86400)
        {
            let _ = std::fs::remove_file(image);
            if folder {
                let _ = std::fs::remove_dir(path);
            }
        }
    }
}

pub(crate) fn attach_image(channel: u64, bytes: &[u8], name: &str) -> Result<(), String> {
    use std::io::Write;
    if channel == 0 || channel != extensions::live_context().channel_id {
        return Err("Open the original chat or save the image instead.".into());
    }
    let extension = match image::guess_format(bytes) {
        Ok(image::ImageFormat::Png) => "png",
        Ok(image::ImageFormat::Gif) => "gif",
        _ => return Err("Expected a PNG or GIF.".into()),
    };
    let dir = crate::home().join("cache").join("composer-images");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // Phoenix reads staged files asynchronously. Expire only our generated images.
    expire_images(&dir);
    let path = image_path(&dir, extension, name)?;
    let filename = path.to_str().ok_or("Invalid cache path")?.to_owned();
    let mut file = std::fs::File::create_new(&path).map_err(|e| e.to_string())?;
    let result = (|| {
        file.write_all(bytes).map_err(|e| e.to_string())?;
        drop(file);
        let (done, wait) = std::sync::mpsc::channel();
        if !notifications::run_on_app(move |app| {
            update_pane(app, channel, |pane, cx| {
                // SAFETY: update leases the current pane and its Context for the call.
                let added = unsafe { crate::patches::auto_zipper::add_generated(pane, cx, &filename) };
                let _ = done.send(added);
            });
        }) {
            return Err("The chat window is not ready.".to_owned());
        }
        if wait.recv() != Ok(true) {
            return Err("Composer no longer available. Save the image instead.".to_owned());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&path);
        if let Some(parent) = path.parent().filter(|p| *p != dir) {
            let _ = std::fs::remove_dir(parent);
        }
    }
    result
}

fn latest_pane(channel: u64, fallback: bool) -> Option<Pane> {
    PANES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|pane| fallback || pane.channel == channel)
        .max_by_key(|pane| (pane.channel == channel, pane.seen))
        .copied()
}

// Runs `run` on the open chat's ChatPaneView and its Context. Call it at the top of the app thread, as from run_on_app.
pub(crate) fn update_pane(app: *mut c_void, channel: u64, run: impl FnMut(*mut c_void, *mut c_void)) {
    let Some(fields) = FIELDS.get() else { return };
    let Some(Pane { view, .. }) = latest_pane(channel, false) else {
        return;
    };
    if channel != extensions::live_context().channel_id || open_channel::update_entity().is_none() {
        return;
    }
    // SAFETY: the same entity map lookup as for the editor, on the app thread.
    if unsafe { editor_state(fields, app as usize, view[0]) }.is_null() {
        return;
    }
    open_channel::update(app, view, "discord_desktop_chat::chat::pane::ChatPaneView", run);
}

fn main_input() -> Option<(u64, [u64; 4])> {
    let channel = super::chat_buttons::MAIN_CHANNEL.load(Ordering::Relaxed);
    if channel == 0 {
        return None;
    }
    latest_pane(channel, false).map(|pane| (channel, pane.handle))
}

fn draft_match(draft: &str, needle: &str, position: Option<&Value>) -> Option<(usize, Option<usize>)> {
    let Some(position) = position else {
        return Some((draft.rfind(needle)?, None));
    };
    let byte = |index: u64| {
        let mut offset = 0;
        for (i, ch) in draft.char_indices() {
            if offset == index {
                return Some(i);
            }
            offset += ch.len_utf16() as u64;
        }
        (offset == index).then_some(draft.len())
    };
    let start = byte(position["start"].as_u64()?)?;
    let caret = byte(position["caret"].as_u64()?)?;
    (draft[start..].starts_with(needle) && (start..=start + needle.len()).contains(&caret))
        .then_some((start, Some(caret)))
}

fn edit(args: &Value, edit: impl FnOnce(String) -> Edit) -> Result<Value, String> {
    let text = args[0]
        .as_str()
        .filter(|text| text.len() <= TEXT_LIMIT)
        .ok_or("the text is not a string of at most 32 KiB")?;
    let edit = edit(text.to_owned());
    let handle = if let Edit::Insert(_, Some(expected)) = &edit {
        let Some((_, handle)) = main_input().filter(|(channel, _)| channel == expected) else {
            return Ok(Value::Null);
        };
        handle
    } else {
        let channel = extensions::live_context().channel_id;
        latest_pane(channel, !matches!(edit, Edit::Replace { .. }))
            .map(|pane| pane.handle)
            .ok_or("no chat input was drawn yet")?
    };
    if WAITING.fetch_add(1, Ordering::AcqRel) >= MOST_EDITS {
        WAITING.fetch_sub(1, Ordering::AcqRel);
        return Err("too many chat input edits are waiting".to_owned());
    }
    let queued = notifications::run_on_app(move |app| {
        WAITING.fetch_sub(1, Ordering::AcqRel);
        let (Some(fields), Some(edits), Some(_)) = (FIELDS.get(), EDITS.get(), open_channel::update_entity()) else {
            return;
        };
        // SAFETY: run_on_app runs this on the main thread with the App.
        if unsafe { editor_state(fields, app as usize, handle[0]) }.is_null() {
            return crate::log("composer: the chat input closed before an edit ran");
        }
        open_channel::update(app, handle, EDITOR_TYPE, |state, cx| {
            let state = state.cast::<u8>();
            // SAFETY: The update leases RichTextState with its Context. Paste as Plain Text uses these ranges and flags.
            unsafe {
                let (text, start, end) = match &edit {
                    Edit::Set(text) => (text, 0, usize::MAX),
                    Edit::Replace {
                        channel,
                        draft,
                        start,
                        end,
                        caret,
                        text,
                    } => {
                        if extensions::live_context().channel_id != *channel
                            || caret.is_some_and(|pos| {
                                state.add(edits.marked_tag).read() != 0
                                    || state.add(edits.selection).cast::<[usize; 2]>().read_unaligned() != [pos, pos]
                            })
                        {
                            return;
                        }
                        let [ptr, len] = (state.add(fields.text) as *const [usize; 2]).read_unaligned();
                        if ptr == 0
                            || len != draft.len()
                            || std::slice::from_raw_parts(ptr as *const u8, len) != draft.as_bytes()
                        {
                            return;
                        }
                        (text, *start, *end)
                    }
                    Edit::Insert(text, channel) => {
                        if channel.is_some_and(|id| main_input() != Some((id, handle))) {
                            return;
                        }
                        let range = match state.add(edits.marked_tag).read() {
                            0 => edits.selection,
                            _ => edits.marked,
                        };
                        let [start, end] = (state.add(range) as *const [usize; 2]).read_unaligned();
                        (text, start, end)
                    }
                };
                let replace: Replace = std::mem::transmute(edits.replace);
                replace(state, start, end, text.as_ptr(), text.len(), 0, 1, cx.cast());
            }
        });
    });
    if !queued {
        WAITING.fetch_sub(1, Ordering::AcqRel);
        return Err("nothing runs on the main thread yet".to_owned());
    }
    Ok(Value::Null)
}

fn editor_update(image: &Image, editor: usize, update: usize) -> bool {
    use flow::Value;

    if crate::utils::arguments::forwards(image, update, 6).is_err() {
        return false;
    }
    functions_referencing(image, EDITOR_TYPE.as_bytes()).into_iter().any(|start| {
        let Some((_, end)) = image.function_bounds(start) else { return false };
        flow::walk(image, start, end, |ins, state| {
            if matches!(ins.op, Op::Call(Target::Direct(at)) if at == update)
                && matches!(state.argument(1), Value::Offset { from: Holder::Argument(_), offset } if offset == editor as i64)
                && let Value::Address(name) = state.argument(2)
                && image.read(name, EDITOR_TYPE.len()) == Some(EDITOR_TYPE.as_bytes())
                && state.argument(3) == Value::Constant(EDITOR_TYPE.len() as u64)
                && matches!(state.argument(4), Value::Stack(_))
                && matches!(state.argument(5), Value::Address(_))
            {
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        }).is_some()
    })
}

pub fn install(image: &Image) -> String {
    natives::register("getDraft", |args| {
        let channel: u64 = args[0]
            .as_str()
            .and_then(|id| id.parse().ok())
            .ok_or("getDraft expects a channel id")?;
        Ok(json!(drafts().get(&channel).map_or("", |draft| draft.text.as_str())))
    });
    natives::register("getDrafts", |_| {
        Ok(drafts()
            .iter()
            .filter(|(_, draft)| !draft.text.is_empty())
            .map(|(channel, draft)| {
                json!({ "channelId": channel.to_string(), "draft": draft.text, "timestamp": draft.timestamp })
            })
            .collect())
    });
    let fields = if image.arm64 {
        let Some(fields) = FIELDS.get() else {
            return "composer: saved drafts only, chat input unavailable".to_owned();
        };
        fields
    } else {
        match locate(image) {
            Ok(fields) => FIELDS.get_or_init(|| fields),
            Err(error) => return format!("composer: drafts only from drafts.json, {error}"),
        }
    };
    let edits = match (locate_edits(image, fields.text), open_channel::update_entity()) {
        (Ok(edits), _) if image.arm64 && !edits.paste_plain => "paste does not call replace".to_owned(),
        (Ok(_), None) if !image.arm64 => "no edits, update_entity was not found".to_owned(),
        (Ok(edits), update) => {
            let edits = EDITS.get_or_init(|| edits);
            let Some(update) = update else {
                return "composer: live and saved drafts, update_entity unavailable".to_owned();
            };
            if image.arm64 && !editor_update(image, fields.editor, update) {
                return "composer: live and saved drafts, editor update not found".to_owned();
            }
            natives::register("getComposerChannelId", |_| {
                Ok(json!(main_input().map(|(id, _)| id.to_string())))
            });
            natives::register("insertText", |args| {
                let channel = args
                    .get(1)
                    .map(|id| id.as_str().and_then(|s| s.parse().ok()).ok_or("invalid channel id"))
                    .transpose()?;
                edit(args, |text| Edit::Insert(text, channel))
            });
            natives::register("setDraft", |args| edit(args, Edit::Set));
            natives::register("replaceLastInDraft", |args| {
                let channel = args[1]
                    .as_str()
                    .and_then(|id| id.parse::<u64>().ok())
                    .ok_or("missing channel")?;
                if channel == 0 || channel != extensions::live_context().channel_id {
                    return Ok(Value::Null);
                }
                let draft = args[2]
                    .as_str()
                    .filter(|s| s.len() <= TEXT_LIMIT)
                    .ok_or("invalid draft")?;
                let needle = args[3]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing text to replace")?;
                let Some((start, caret)) = draft_match(draft, needle, args.get(4)) else {
                    return Ok(Value::Null);
                };
                edit(args, |text| Edit::Replace {
                    channel,
                    draft: draft.to_owned(),
                    start,
                    end: start + needle.len(),
                    caret,
                    text,
                })
            });
            format!("edits through {:#x}", edits.replace - image.base)
        }
        (Err(error), _) => format!("no edits, {error}"),
    };
    format!(
        "composer: reads the editor at pane+{:#x}, text at +{:#x}, {edits}",
        fields.editor, fields.text
    )
}

#[cfg(test)]
mod tests {
    use crate::utils::pins::{Offset, Pins};

    #[test]
    fn live_drafts_survive_reconnects_but_not_account_changes() {
        use crate::api::state;

        let _guard = crate::api::settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        state::reset();
        state::ingest("READY", r#"{"user":{"id":"100"}}"#);
        super::DRAFTS.lock().unwrap().insert(
            1,
            super::Draft {
                text: "private".into(),
                timestamp: 1,
            },
        );
        state::ingest("READY", r#"{"user":{"id":"100"}}"#);
        assert_eq!(super::DRAFTS.lock().unwrap()[&1].text, "private");
        state::ingest("READY", r#"{"user":{"id":"200"}}"#);
        let empty = super::DRAFTS.lock().unwrap().is_empty();
        state::reset();
        assert!(empty);
    }

    #[test]
    fn a_cleared_input_overrides_its_saved_draft_and_keeps_unopened_channels() {
        let saved = r#"{
            "1:0":{"draft":"old","timestamp_ms":10},
            "2:0":{"draft":"unopened","timestamp_ms":20},
            "3:1":{"draft":"edit","timestamp_ms":30}
        }"#;
        let live = [(
            1,
            super::Draft {
                text: String::new(),
                timestamp: 11,
            },
        )]
        .into();
        let drafts = super::merge_drafts(saved, &live);
        assert!(drafts[&1].text.is_empty());
        assert_eq!(drafts[&2].text, "unopened");
        assert!(!drafts.contains_key(&3));
    }

    #[test]
    fn plain_paste_accepts_only_standalone_web_links() {
        for text in ["https://example.org/a(b)?x=1#part", "http://localhost:8080/path"] {
            assert!(super::is_link(text), "{text}");
        }
        for text in [
            "https://",
            "look https://example.org",
            "https://a.org\nhttps://b.org",
            "[link](https://example.org)",
            "file:///local",
        ] {
            assert!(!super::is_link(text), "{text}");
        }
    }

    #[test]
    fn a_targeted_insert_never_falls_back_to_a_different_pane() {
        use super::{Edit, PANES, Pane, edit, main_input};
        use crate::plugin_api::chat_buttons::MAIN_CHANNEL;
        use serde_json::json;
        use std::sync::atomic::Ordering;
        use std::time::Instant;

        let old = MAIN_CHANNEL.swap(12, Ordering::Relaxed);
        let pane = Pane {
            view: [1; 4],
            channel: 12,
            handle: [2; 4],
            selection: [0; 2],
            seen: Instant::now(),
        };
        let previous = PANES.lock().unwrap().insert(2, pane);
        assert_eq!(main_input(), Some((12, [2; 4])));
        MAIN_CHANNEL.store(13, Ordering::Relaxed);
        assert!(main_input().is_none());
        assert_eq!(
            edit(&json!(["test"]), |text| Edit::Insert(text, Some(12))),
            Ok(serde_json::Value::Null)
        );
        let mut panes = PANES.lock().unwrap();
        panes.remove(&2);
        if let Some(previous) = previous {
            panes.insert(2, previous);
        }
        MAIN_CHANNEL.store(old, Ordering::Relaxed);
    }

    #[test]
    fn staged_images_keep_unique_paths_and_expire_only_generated_files() {
        use super::{expire_images, image_path};
        use std::fs;

        let dir = crate::api::settings_model::tests::Home::new("staged-images");
        fs::create_dir_all(&*dir).unwrap();
        let first = image_path(&dir, "png", "Quote - Alice.png").unwrap();
        let second = image_path(&dir, "png", "Quote - Alice.png").unwrap();
        assert_ne!(first, second);
        assert_eq!(first.file_name().unwrap(), "Quote - Alice.png");
        assert_eq!(second.file_name(), first.file_name());
        assert_eq!(first.parent().unwrap().parent(), Some(&*dir));
        for name in [
            "",
            "../quote.png",
            r"dir\quote.png",
            "foo:bar.png",
            "wrong.gif",
            "NUL.png",
        ] {
            let path = image_path(&dir, "png", name).unwrap();
            assert_eq!(path.parent(), Some(&*dir));
            assert!(path.file_name().unwrap().to_str().unwrap().starts_with("image-"));
        }
        let old = image_path(&dir, "gif", "").unwrap();
        let other = dir.join("other.png");
        for path in [&first, &old, &other] {
            let file = fs::File::create_new(path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH).unwrap();
        }
        fs::write(&second, "new").unwrap();
        expire_images(&dir);
        assert!(!old.exists());
        assert!(!first.parent().unwrap().exists());
        assert!(second.exists());
        assert!(other.exists());
    }

    #[test]
    fn draft_replacements_target_the_typed_occurrence() {
        use super::draft_match;
        use serde_json::json;

        let draft = "🦀brb brb";
        assert_eq!(draft_match(draft, "brb", None), Some((8, None)));
        let at = |start: u64, caret: u64| draft_match(draft, "brb", Some(&json!({ "start": start, "caret": caret })));
        assert_eq!(at(2, 5), Some((4, Some(7))));
        assert_eq!(at(6, 9), Some((8, Some(11))));
        assert_eq!(at(1, 5), None);
        assert_eq!(at(2, 6), None);
        assert_eq!(at(3, 5), None);
        assert_eq!(at(6, 10), None);
    }

    #[test]
    fn draft_insertions_match_the_previous_selection_in_utf16() {
        use super::inserted_range;

        assert_eq!(inserted_range("", [0, 0], "a", [1, 1]), Some([0, 1]));
        assert_eq!(inserted_range("a🦀b", [5, 5], "a🦀é🦀b", [11, 11]), Some([3, 6]));
        assert_eq!(inserted_range("word", [1, 3], "wed", [2, 2]), Some([1, 2]));
        assert_eq!(inserted_range("word", [1, 3], "wd", [1, 1]), None);
        assert_eq!(inserted_range("word", [4, 4], "wore", [4, 4]), None);
        assert_eq!(inserted_range("ab", [1, 1], "axc", [2, 2]), None);
        assert_eq!(inserted_range("ab", [1, 1], "axb", [1, 2]), None);
        assert_eq!(inserted_range("a🦀", [2, 2], "a🦀!", [6, 6]), None);
    }

    #[test]
    fn selection_uses_javascript_string_lengths() {
        let text = "a🦀é";
        assert_eq!(super::selection_length(text, [1, 5]), 2);
        assert_eq!(super::selection_length(text, [1, 7]), 3);
        assert_eq!(super::selection_length(text, [2, 5]), 0);
        assert_eq!(super::selection_length(text, [5, 5]), 0);
        assert_eq!(super::selection_length(text, [0, 8]), 0);
    }

    #[test]
    fn locates_the_chat_input() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let fields = super::locate(&image).unwrap_or_else(|error| panic!("{variable}: {error}"));
            let mut pins = Pins::open(&image, "composer");
            pins.pin("pane_editor_offset", Offset(fields.editor));
            pins.address("entity_lookup", fields.lookup);
            pins.pin("app_entities_offset", Offset(fields.entities));
            pins.pin("editor_text_offset", Offset(fields.text));
            let edits = super::locate_edits(&image, fields.text).unwrap_or_else(|error| panic!("{variable}: {error}"));
            assert!(edits.paste_plain, "{variable}: paste does not call replace");
            if image.arm64 {
                assert!(super::locate_edits(&image, fields.text + 8).is_err());
                let update = super::open_channel::locate_update(&image).unwrap();
                assert!(super::editor_update(&image, fields.editor, update));
                assert!(!super::editor_update(&image, fields.editor + 8, update));
            }
            pins.address("editor_replace", edits.replace);
            pins.pin("editor_marked_tag_offset", Offset(edits.marked_tag));
            pins.pin("editor_marked_offset", Offset(edits.marked));
            pins.pin("editor_selection_offset", Offset(edits.selection));
        }
    }
}
