use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{PoisonError, RwLock};

use serde_json::Value as Json;

use crate::plugin_api::extensions;
use crate::plugins::natives;
use crate::utils::arguments::{self, Abi};
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Image, Survivors, choose};
use crate::utils::ops::{Op, Operand, Target};

const FILE: &[u8] = b"discord-desktop-guild-settings/src/nav/settings/channel.rs";
/// What Phoenix's channel lookup writes first when the store does not have the channel.
const NO_CHANNEL: u64 = 2;
/// The strong and weak counts in front of the text of an `Arc<str>`.
const ARC_DATA: usize = size_of::<[usize; 2]>();

static READ_CHANNEL: AtomicUsize = AtomicUsize::new(0);
static NAME: AtomicUsize = AtomicUsize::new(0);
static NAMES: RwLock<Option<HashMap<u64, Box<str>>>> = RwLock::new(None);
static LAST_LOGGED: AtomicU64 = AtomicU64::new(0);
static NO_MEMORY: AtomicBool = AtomicBool::new(false);

/// Phoenix's channel, which its lookup returns by value.
#[repr(C)]
struct Channel([usize; 24]);

type ReadChannel = extern "C-unwind" fn(*const c_void, u64) -> Channel;

/// The name to show for a channel, `None` for the one Phoenix has.
type Change = (u64, Option<Box<str>>);

#[derive(Debug, PartialEq)]
struct Layout {
    read_channel: usize,
    /// Where the `Option<Arc<str>>` of the name is in the channel.
    name: usize,
}

#[derive(Debug)]
struct Found {
    layout: Layout,
    sites: Vec<usize>,
}

/// The settings look the channel up, copy it unless it is missing, and take its name first.
fn channel_read_by(image: &Image, abi: Abi, (start, end): (usize, usize)) -> Result<Layout, String> {
    let output = flow::output_register(abi);
    let mut calls: BTreeMap<i64, usize> = BTreeMap::new();
    let mut tested: Option<(i64, usize)> = None;
    let mut copied: Option<(i64, usize)> = None;
    let mut name: Option<i64> = None;
    let read_size = size_of::<Channel>() as i64;
    flow::walk(image, start, end, |insn, state| {
        if let (Some((channel, read_channel)), Op::Load { pair, mem, size: 8, .. }) = (copied, insn.op)
            && let Value::Stack(at) = state.address(mem, 0)
            && (0..read_size).contains(&(at - channel))
        {
            let at = at - channel;
            if pair.is_some() && name.is_none() || name.is_some_and(|name| at == name + 8) {
                return ControlFlow::Break(Layout {
                    read_channel,
                    name: name.unwrap_or(at) as usize,
                });
            }
            name.get_or_insert(at);
        }
        if let Op::Compare {
            lhs,
            rhs: Operand::Imm(imm),
        } = insn.op
            && imm as u64 == NO_CHANNEL
        {
            let at = match lhs {
                Operand::Mem(mem) => match state.address(mem, 0) {
                    Value::Stack(at) => Some(at),
                    _ => None,
                },
                lhs => match state.operand(lhs) {
                    Value::Loaded {
                        from: Holder::Stack,
                        offset,
                        ..
                    } => Some(offset),
                    _ => None,
                },
            };
            if let Some((at, &callee)) = at.and_then(|at| Some((at, calls.get(&at)?))) {
                tested = Some((at, callee));
            }
        }
        if let Op::Call(target) = insn.op {
            if let (Some((from, read_channel)), Value::Stack(to)) = (tested, state.argument(0))
                && state.argument(1) == Value::Stack(from)
                && state.argument(2) == Value::Constant(read_size as u64)
            {
                copied = Some((to, read_channel));
                name = None;
            }
            if let (Target::Direct(callee), Value::Stack(at)) = (target, state.value(output)) {
                calls.insert(at, callee);
            }
        }
        ControlFlow::Continue(())
    })
    .ok_or_else(|| "does not copy a channel it looked up".to_owned())
}

/// The settings also watch the channel, and start over from it whenever it differs from their copy, the first time
/// right after they open. That lookup is outside their file and puts the channel in an `Arc`.
fn allocates_shared_channel(image: &Image, (start, end): (usize, usize)) -> bool {
    let size = (size_of::<[usize; 2]>() + size_of::<Channel>()) as u64;
    flow::walk(image, start, end, |insn, state| match insn.op {
        Op::Call(_)
            if state.argument(0) == Value::Constant(size)
                && state.argument(1) == Value::Constant(align_of::<Channel>() as u64) =>
        {
            ControlFlow::Break(())
        }
        _ => ControlFlow::Continue(()),
    })
    .is_some()
}

fn locate(image: &Image) -> Result<Found, String> {
    let abi = arguments::abi(image).map_err(|refusal| refusal.describe("image"))?;
    let functions = image.functions_in_file(FILE);
    let layout = choose(functions.iter().copied(), Survivors::Agree, |bounds| {
        channel_read_by(image, abi, bounds)
    })
    .named("channel lookup")?;
    let lookups = image.callers(layout.read_channel).into_iter().filter_map(|site| {
        let bounds = image.function_bounds(site)?;
        Some((site, bounds))
    });
    let (mut sites, others): (Vec<_>, Vec<_>) = lookups.partition(|(_, bounds)| functions.contains(bounds));
    let watched = choose(others, Survivors::One, |(site, bounds)| {
        if allocates_shared_channel(image, bounds) {
            Ok((site, bounds))
        } else {
            Err("does not share the channel".to_owned())
        }
    })
    .named("watched channel")?;
    sites.push(watched);
    let sites = sites.into_iter().map(|(site, _)| site).collect();
    Ok(Found { layout, sites })
}

extern "C-unwind" fn read_channel(store: *const c_void, id: u64) -> Channel {
    // SAFETY: set before the first call is redirected.
    let original: ReadChannel = unsafe { std::mem::transmute(READ_CHANNEL.load(Ordering::Acquire)) };
    let mut channel = original(store, id);
    if channel.0[0] as u32 != NO_CHANNEL as u32 {
        let names = NAMES.read().unwrap_or_else(PoisonError::into_inner);
        let name = names.as_ref().and_then(|names| names.get(&id));
        if let Some(name) = name {
            rename(&mut channel, name);
        }
        if LAST_LOGGED.swap(id, Ordering::Relaxed) != id {
            let shown = if name.is_some() {
                "the name a plugin set"
            } else {
                "its own name"
            };
            crate::log(&format!("channel_settings: channel {id} is shown with {shown}"));
        }
    }
    channel
}

/// A new `Arc<str>` with one owner, in memory Phoenix can free. `None` when its allocator gives none.
fn arc_str(text: &str) -> Option<*mut u8> {
    let arc = crate::components::gpui::allocate(8, (ARC_DATA + text.len()).next_multiple_of(8));
    if arc.is_null() {
        return None;
    }
    // SAFETY: the allocation holds the strong and weak counts and then the text.
    unsafe {
        arc.cast::<[usize; 2]>().write([1, 1]);
        arc.add(ARC_DATA).copy_from_nonoverlapping(text.as_ptr(), text.len());
    }
    Some(arc)
}

fn rename(channel: &mut Channel, name: &str) {
    let at = NAME.load(Ordering::Relaxed) / size_of::<usize>();
    let old = channel.0[at];
    if old == 0 {
        return;
    }
    let Some(arc) = arc_str(name) else {
        if !NO_MEMORY.swap(true, Ordering::Relaxed) {
            crate::log("channel_settings: no memory for a channel name");
        }
        return;
    };
    // SAFETY: the channel owns one count of this `Arc<str>`. The store Phoenix holds locked during the lookup has
    // another, so this is never the last one.
    unsafe { AtomicUsize::from_ptr(old as *mut usize) }.fetch_sub(1, Ordering::Release);
    channel.0[at] = arc as usize;
    channel.0[at + 1] = name.len();
}

fn parse(args: &Json) -> Result<Vec<Change>, String> {
    let names = args[0]
        .as_object()
        .ok_or("setChannelSettingsNames expects an object of names by channel id")?;
    names
        .iter()
        .map(|(id, name)| {
            let id = id
                .parse()
                .ok()
                .filter(|&id| extensions::is_snowflake(id))
                .ok_or_else(|| format!("setChannelSettingsNames: {id} is not a Discord id"))?;
            match name {
                Json::Null => Ok((id, None)),
                Json::String(name) if !name.is_empty() => Ok((id, Some(name.as_str().into()))),
                _ => Err(format!("setChannelSettingsNames: the name of {id} is not text")),
            }
        })
        .collect()
}

fn set_names(changes: Vec<Change>) {
    let mut names = NAMES.write().unwrap_or_else(PoisonError::into_inner);
    let names = names.get_or_insert_default();
    for (id, name) in changes {
        match name {
            Some(name) => names.insert(id, name),
            None => names.remove(&id),
        };
    }
}

pub fn install(image: &Image) -> String {
    let Found { layout, sites } = match locate(image) {
        Ok(found) => found,
        Err(err) => return format!("channel_settings: {err}"),
    };
    NAME.store(layout.name, Ordering::Relaxed);
    READ_CHANNEL.store(layout.read_channel, Ordering::Release);
    for &site in &sites {
        let detour = read_channel as *const () as usize;
        if let Err(err) = replace_direct_call(image, site, layout.read_channel, detour, || Ok(())) {
            return format!("channel_settings: hook failed: {err}");
        }
    }
    natives::register("setChannelSettingsNames", |args| {
        set_names(parse(args)?);
        Ok(Json::Null)
    });
    format!("channel_settings: hooked {} channel lookups", sites.len())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::utils::pins::Offset;

    #[test]
    fn locates_the_channel_the_settings_look_up() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let found = locate(&image).unwrap_or_else(|err| panic!("{variable}: {err}"));
            let mut pins = crate::utils::pins::Pins::open(&image, "channel_settings");
            pins.address("read_channel", found.layout.read_channel);
            pins.pin("name_offset", Offset(found.layout.name));
            pins.addresses("lookups", found.sites);
        }
    }

    #[test]
    fn names_are_checked_before_any_is_kept() {
        assert_eq!(
            parse(&json!([{ "848339671629299742": "│general", "848339671629299743": null }])),
            Ok(vec![
                (848339671629299742, Some("│general".into())),
                (848339671629299743, None)
            ])
        );
        for args in [
            json!([]),
            json!([{ "general": "a" }]),
            json!([{ "848339671629299742": 1 }]),
        ] {
            assert!(parse(&args).is_err(), "{args}");
        }
    }
}
