use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use super::locate::functions_referencing;
use super::typing_indicator;
use crate::api::{SharedString, state, styles};
use crate::components::gpui::{self, Gpui};
use crate::plugin_api::notifications;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Value};
use crate::utils::hook;
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Target};

struct Sites {
    convert: usize,
    calls: [usize; 3],
    element_id: usize,
}

fn locate(image: &Image) -> Result<Sites, String> {
    let channels = functions_referencing(image, b"ch-name");
    let sidebar = functions_referencing(image, b"sidebar-channel");
    let categories = functions_referencing(image, b"cat-name");
    let headings = functions_referencing(image, b"cat-heading");
    let names = functions_referencing(image, b"leyline::hosted::void_tooltip::OverflowTooltip");
    let mut converters = BTreeSet::new();
    let mut builders = BTreeSet::new();
    let mut sites = Vec::new();
    for rows in [channels.intersection(&sidebar), categories.intersection(&headings)] {
        let [owner] = rows.copied().collect::<Vec<_>>()[..] else {
            return Err("channel row not unique".into());
        };
        let mut found = Vec::new();
        for child in image.callees(owner, Callees::CALLS) {
            for (site, target) in image.branches_of(child, Callees::CALLS) {
                if names.contains(&target) {
                    found.push((site, target));
                }
            }
        }
        let [(site, target)] = found[..] else {
            return Err(format!(
                "found {} name conversions for {:#x}",
                found.len(),
                owner - image.base
            ));
        };
        sites.push(site);
        converters.insert(target);
        builders.insert(owner);
    }
    let [convert] = converters.into_iter().collect::<Vec<_>>()[..] else {
        return Err("channel name conversions differ".into());
    };
    let mut lazy = Vec::new();
    for (start, _) in image.functions_in_file(b"view_rows.rs") {
        if !channels.contains(&start) {
            continue;
        }
        for (site, target) in image.branches_of(start, Callees::CALLS) {
            if target == convert {
                lazy.push((start, site));
            }
        }
    }
    let [(owner, deferred)] = lazy[..] else {
        return Err("deferred channel name missing".into());
    };
    sites.push(deferred);
    builders.insert(owner);
    let mut offsets = BTreeSet::new();
    for owner in builders {
        let mut ids = BTreeSet::new();
        let label = if categories.contains(&owner) {
            b"cat-name".as_slice()
        } else {
            b"ch-name"
        };
        let (_, end) = image.function_bounds(owner).ok_or("missing row builder")?;
        let mut constructors = BTreeSet::new();
        for reference in image
            .find(label)
            .into_iter()
            .flat_map(|at| image.lea_refs(at))
            .filter(|&at| image.function_start(at) == Some(owner))
        {
            constructors.extend(
                image
                    .branches(reference, end, Callees::CALLS)
                    .into_iter()
                    .take(2)
                    .map(|(_, target)| target),
            );
        }
        for target in constructors {
            let Some((start, end)) = image.function_bounds(target) else {
                continue;
            };
            if start != target || end - start >= 0x400 {
                continue;
            }
            let mut copies = BTreeSet::new();
            flow::walk_with_output::<()>(image, start, end, |ins, state| {
                if let Op::Store { src, pair, mem, size } = ins.op
                    && let Value::Offset {
                        from: Holder::Output,
                        offset,
                    } = state.address(mem, 0)
                {
                    let sources = [Some(state.operand(src)), pair.map(|reg| state.value(reg))];
                    for (i, source) in sources.into_iter().enumerate() {
                        if let Some(Value::Loaded {
                            from: Holder::Argument(0),
                            offset: field,
                            size: width,
                        }) = source
                            && width == size
                            && matches!((field, size), (0 | 16, 16) | (32, 8))
                        {
                            copies.insert((offset + i as i64 * i64::from(size) - field, field));
                        }
                    }
                }
                ControlFlow::Continue(())
            });
            for &(offset, field) in &copies {
                if field == 0 && offset > 0 && copies.contains(&(offset, 16)) && copies.contains(&(offset, 32)) {
                    ids.insert(offset as usize);
                }
            }
        }
        let [offset] = ids.iter().copied().collect::<Vec<_>>()[..] else {
            return Err("channel name ID copy not unique".into());
        };
        offsets.insert(offset);
    }
    let [element_id] = offsets.into_iter().collect::<Vec<_>>()[..] else {
        return Err("channel name ID layouts disagree".into());
    };
    let (_, end) = image.function_bounds(convert).ok_or("missing conversion")?;
    let first = usize::from(!image.arm64);
    let output = flow::output_register(arguments::abi(image).map_err(|e| e.describe("channel name"))?);
    let size = flow::walk_with_output(image, convert, end, |ins, state| {
        if matches!(ins.op, Op::Call(_))
            && matches!(state.argument(0), Value::Stack(_))
            && state.argument(1) == Value::Argument(0)
            && let Value::Constant(bytes) = state.argument(2)
        {
            return ControlFlow::Break(bytes as usize);
        }
        ControlFlow::Continue(())
    });
    if !size.is_some_and(|size| (element_id + 40..4096).contains(&size)) {
        return Err("name ID outside tooltip".into());
    }
    for &at in &sites {
        let (start, end) = image.function_bounds(at).ok_or("missing channel name caller")?;
        let mut branches = Vec::new();
        let mut join = None;
        let args = flow::walk_with_output(image, start, end, |ins, state| {
            if ins.at == at {
                return ControlFlow::Break([state.value(output), state.argument(first), state.argument(first + 1)]);
            }
            if at == deferred {
                if let Op::Jump(Target::Direct(to)) = ins.op
                    && (to == at || (image.arm64 && to + 4 == at))
                {
                    join = Some(to);
                    branches.push((state.argument(first), state.argument(first + 1)));
                }
                if Some(ins.next()) == join {
                    let mut after = state.clone();
                    after.step(image, ins);
                    branches.push((after.argument(first), after.argument(first + 1)));
                }
            }
            ControlFlow::Continue(())
        });
        let valid = if at == deferred {
            matches!(args, Some([Value::Output, ..]))
                && branches.len() == 2
                && branches
                    .iter()
                    .all(|pair| matches!(pair, (Value::Stack(_), Value::Address(_))))
        } else {
            matches!(args, Some([Value::Stack(_), Value::Argument(1), Value::Address(_)]))
        };
        if !valid {
            return Err("unverified channel name arguments".into());
        }
    }
    arguments::forwards(image, convert, first + 2).map_err(|e| e.describe("channel name conversion"))?;
    Ok(Sites {
        convert,
        calls: sites.try_into().map_err(|_| "missing channel name call")?,
        element_id,
    })
}

struct Badge {
    text: String,
    tooltip: String,
    color: [f32; 4],
}

impl Badge {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        let text = value["text"].as_str()?.to_owned();
        let color = ["color", "defaultColor"]
            .into_iter()
            .find_map(|key| styles::parse_css_color(value[key].as_str()?))
            .map_or([0.65, 0.86, 0.65, 1.0], |(color, _)| color);
        let tooltip = value["tooltip"].as_str().unwrap_or(&text).to_owned();
        Some(Self { text, tooltip, color })
    }
}

struct Config {
    badges: BTreeMap<String, Badge>,
    single: bool,
}

static SITES: OnceLock<Sites> = OnceLock::new();
static CONFIG: RwLock<Option<Arc<Config>>> = RwLock::new(None);
static UNREAD: RwLock<BTreeMap<u64, String>> = RwLock::new(BTreeMap::new());
static VIEW: AtomicU64 = AtomicU64::new(0);

pub(super) fn redraw() {
    let _ = notifications::on_app(|app| {
        Gpui::notify_view(app, VIEW.load(Ordering::Relaxed));
        Gpui::notify_current_view(app);
    });
}

fn set_unread(args: &serde_json::Value) -> Result<serde_json::Value, String> {
    let mut next = BTreeMap::new();
    for (channel, count) in args[0].as_object().into_iter().flatten() {
        let (Ok(channel), Some(count)) = (channel.parse::<u64>(), count.as_u64()) else {
            continue;
        };
        if channel != 0 && count != 0 {
            let label = if args[1] == true && count > 99 {
                "+99".to_owned()
            } else {
                count.to_string()
            };
            next.insert(channel, label);
        }
    }
    let mut unread = UNREAD.write().unwrap_or_else(|e| e.into_inner());
    if *unread != next {
        *unread = next;
        drop(unread);
        redraw();
    }
    Ok(serde_json::Value::Null)
}

impl Config {
    fn for_channel(&self, id: u64) -> Vec<&Badge> {
        let id = id.to_string();
        let channel = state::query("channel", &id, "");
        let (Some(guild), Some(kind)) = (channel["guild_id"].as_str(), channel["type"].as_u64()) else {
            return vec![];
        };
        let key = match kind {
            0 | 2 | 4 | 5 | 10..=16 => kind.to_string(),
            _ => "unknown".to_owned(),
        };
        let Some(channel_type) = self.badges.get(&key) else {
            return vec![];
        };
        let thread = &channel["thread_metadata"];
        let mut items = Vec::new();
        if (thread["locked"] == true || thread["archived"] == true)
            && let Some(badge) = self.badges.get("locked")
        {
            items.push(badge);
        }
        if let Some(badge) = self.badges.get("nsfw")
            && (channel["nsfw"] == true
                || (10..=12).contains(&kind)
                    && channel["parent_id"]
                        .as_str()
                        .is_some_and(|parent| state::query("channel", parent, "")["nsfw"] == true))
        {
            items.push(badge);
        }
        if let Some(badge) = self.badges.get("rules")
            && state::query("guild", guild, "")["rules_channel_id"] == id
        {
            items.push(badge);
        }
        items.push(channel_type);
        if self.single {
            items.truncate(1)
        }
        items
    }
}

unsafe fn channel_id(element: *const u8) -> Option<u64> {
    // SAFETY: the named ID variant holds a number followed by the live GPUI SharedString.
    unsafe {
        if element.read() != 5 || !matches!(SharedString::bytes_at(element.add(16), 8), Ok(b"ch-name" | b"cat-name")) {
            return None;
        }
        let number = element.add(8).cast::<u64>().read_unaligned();
        (number != 0).then_some(number)
    }
}

unsafe extern "C-unwind" fn convert_name(out: *mut [u64; 4], tooltip: *mut u8, location: usize) -> *mut [u64; 4] {
    let sites = SITES.get().unwrap();
    let config = CONFIG.read().ok().and_then(|v| v.clone());
    let id = if gpui::is_ready() {
        let view = gpui::current_draw_view();
        if view != 0 {
            VIEW.store(view, Ordering::Relaxed);
        }
        // SAFETY: the name constructors copy the five-word ElementId into this tooltip before conversion.
        unsafe { channel_id(tooltip.add(sites.element_id)) }
    } else {
        None
    };
    // SAFETY: each call moves the tooltip into a GPUI AnyElement using the original location and output.
    #[cfg(target_arch = "x86_64")]
    let result = unsafe {
        let original: unsafe extern "C-unwind" fn(*mut [u64; 4], *mut u8, usize) -> *mut [u64; 4] =
            std::mem::transmute(sites.convert);
        original(out, tooltip, location)
    };
    #[cfg(target_arch = "aarch64")]
    let result = unsafe {
        crate::utils::arm64::call_sret(
            sites.convert,
            out.cast(),
            [tooltip as usize, location, 0, 0, 0, 0, 0, 0],
        );
        out
    };
    let Some(id) = id else {
        return result;
    };
    let _ = std::panic::catch_unwind(|| {
        let items = config.as_ref().map(|cfg| cfg.for_channel(id)).unwrap_or_default();
        let typing = typing_indicator::for_channel(id);
        let unread = UNREAD.read().ok().and_then(|counts| counts.get(&id).cloned());
        if items.is_empty() && typing.is_none() && unread.is_none() {
            return;
        }
        let g = Gpui;
        let mut badges = g.style(g.flex(g.div()), |style| {
            style.put(style.layout.align_items, 4u8);
            style.px::<2>(style.layout.gap, 4.8);
            if items.is_empty() {
                style.flex_shrink(0.0);
            } else {
                style.px::<1>(style.layout.min_size, 0.0);
                style.flex_shrink(1.0);
            }
        });
        static IDS: gpui::Places<4> = gpui::Places::new();
        for (index, badge) in items.into_iter().enumerate() {
            let pill = g.style(g.flex(g.div()), |style| {
                style.put(style.layout.align_items, 4u8);
                style.px::<1>(style.layout.padding, 2.0);
                style.px::<1>(style.layout.padding + 16, 2.0);
                style.px::<1>(style.layout.padding + 8, 8.0);
                style.px::<1>(style.layout.padding + 24, 8.0);
                style.px::<4>(style.layout.corner_radii, 20.0);
                style.background(badge.color);
                style.px::<1>(style.layout.min_size, 0.0);
                style.flex_shrink(1.0);
                style.put(style.layout.overflow, [2u8; 2]);
            });
            let label = g.style(g.text(&badge.text, 12.0, 700.0, [0.0, 0.0, 1.0, 1.0]), |style| {
                style.px::<1>(style.layout.min_size, 0.0);
                style.flex_shrink(1.0);
                style.put(style.layout.overflow, [2u8; 2]);
                style.put(style.layout.white_space, 1u8);
                style.put(style.layout.text_overflow, 0u64);
                style.put(style.layout.text_overflow + 8, SharedString::new("\u{2026}"));
            });
            let mut pill = g.child(pill, label);
            if let Some(id) = IDS.get(index, || format!("channel-badge-{index}")) {
                pill = g.with_tooltip(pill, id, &badge.tooltip);
            }
            badges = g.child(badges, pill);
        }
        if let Some(indicator) = typing {
            badges = g.child(badges, indicator.render(&g, id));
        }
        if let Some(count) = unread {
            let color = g.theme_color("brand-500").unwrap_or([0.653, 0.86, 0.65, 1.0]);
            let badge = g.style(g.flex(g.div()), |style| {
                style.put(style.layout.align_items, 4u8);
                style.put(style.layout.justify_content, 4u8);
                style.px::<1>(style.layout.min_size, 16.0);
                style.px::<1>(style.layout.size + 8, 16.0);
                style.px::<1>(style.layout.padding + 8, 4.0);
                style.px::<1>(style.layout.padding + 24, 4.0);
                style.px::<4>(style.layout.corner_radii, 8.0);
                style.background(color);
                style.flex_shrink(0.0);
            });
            let number = g.text_shared(SharedString::owned(&count), 12.0, 700.0, [0.0, 0.0, 1.0, 1.0]);
            badges = g.child(badges, g.child(badge, number));
        }
        let line = g.style(g.flex(g.div()), |style| {
            style.put(style.layout.align_items, 4u8);
            style.px::<1>(style.layout.min_size, 0.0);
            style.px::<2>(style.layout.gap, 6.4);
        });
        // SAFETY: the original initialized out. Its element moves into the line which replaces it.
        let line = g.push_any(line, unsafe { out.read() });
        g.into_any(g.child(line, badges), out.cast());
    });
    result
}

pub fn install(image: &Image) -> String {
    let sites = match locate(image) {
        Ok(sites) => sites,
        Err(e) => return format!("ChannelBadges: {e}"),
    };
    if SITES.set(sites).is_err() {
        return "ChannelBadges: already installed".into();
    }
    let sites = SITES.get().unwrap();
    for &site in &sites.calls {
        if let Err(e) = hook::replace_direct_call(
            image,
            site,
            sites.convert,
            crate::plugin_api::sret_entry!(convert_name),
            || Ok(()),
        ) {
            return format!("ChannelBadges: {e}");
        }
    }
    crate::plugins::natives::register("setChannelTyping", typing_indicator::update);
    crate::plugins::natives::register("setChannelUnread", set_unread);
    crate::plugins::natives::register("setChannelBadges", |args| {
        let config = args[0].as_object().map(|entries| {
            let badges = entries
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), Badge::parse(value)?)))
                .collect();
            Arc::new(Config {
                badges,
                single: args[1] == true,
            })
        });
        *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = config;
        gpui::redraw_workspace();
        Ok(true.into())
    });
    "ChannelBadges: channel names ready".into()
}

#[test]
fn channel_badges_keep_the_label_and_fall_back_to_the_type_color() {
    use serde_json::json;
    let label = "🎤".repeat(129);
    let mut value = json!({"text": label, "color": "invalid", "defaultColor": "#3ba55d"});
    let badge = Badge::parse(&value).unwrap();
    assert_eq!(badge.text, label);
    assert_eq!(badge.tooltip, label);
    assert_eq!(badge.color, styles::parse_css_color("#3ba55d").unwrap().0);
    value["color"] = json!("#ffa50080");
    value["text"] = json!("");
    value["tooltip"] = json!("This channel is locked.");
    let badge = Badge::parse(&value).unwrap();
    assert_eq!(badge.color, styles::parse_css_color("#ffa50080").unwrap().0);
    assert!(badge.text.is_empty());
    assert_eq!(badge.tooltip, "This channel is locked.");
}

#[test]
fn unread_count_badge_caps_only_counts_above_99_and_replaces_old_rows() {
    use serde_json::json;
    set_unread(&json!([{"1":0,"2":99,"3":100,"4":101,"invalid":5},true])).unwrap();
    assert_eq!(
        *UNREAD.read().unwrap(),
        BTreeMap::from([(2, "99".into()), (3, "+99".into()), (4, "+99".into())])
    );
    set_unread(&json!([{"3":1001},false])).unwrap();
    assert_eq!(*UNREAD.read().unwrap(), BTreeMap::from([(3, "1001".into())]));
    set_unread(&json!([null])).unwrap();
    assert!(UNREAD.read().unwrap().is_empty());
}

#[test]
fn ignores_other_named_elements_using_the_same_conversion() {
    for (name, expected) in [("ch-name", Some(123)), ("cat-name", Some(123)), ("ch-edit", None)] {
        let mut words = [5u64, 123, 0, 0, 0];
        // SAFETY: the final three words hold the test's static SharedString.
        unsafe {
            words
                .as_mut_ptr()
                .add(2)
                .cast::<SharedString>()
                .write(SharedString::new(name));
            assert_eq!(channel_id(words.as_ptr().cast()), expected);
            words[0] = 1;
            assert_eq!(channel_id(words.as_ptr().cast()), None);
        }
    }
}

#[test]
fn prioritizes_row_badges_and_requires_the_channel_type() {
    use crate::api::settings_model;
    let _lock = settings_model::tests::LOCK.lock().unwrap_or_else(|e| e.into_inner());
    state::reset();
    state::ingest(
        "GUILD_CREATE",
        r#"{"id":"20","rules_channel_id":"321","channels":[{"id":"321","type":0,"nsfw":true}]}"#,
    );
    state::ingest(
        "THREAD_CREATE",
        r#"{"id":"322","guild_id":"20","type":11,"parent_id":"321","thread_metadata":{"locked":true}}"#,
    );
    let mut config = Config {
        single: false,
        badges: ["locked", "nsfw", "rules", "0", "11", "unknown"]
            .map(|key| {
                (
                    key.into(),
                    Badge {
                        text: key.into(),
                        tooltip: key.into(),
                        color: [1.0; 4],
                    },
                )
            })
            .into(),
    };
    assert_eq!(
        config
            .for_channel(321)
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>(),
        ["nsfw", "rules", "0"]
    );
    assert_eq!(
        config
            .for_channel(322)
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>(),
        ["locked", "nsfw", "11"]
    );
    assert!(config.for_channel(323).is_empty());
    config.single = true;
    assert_eq!(config.for_channel(322).len(), 1);
    assert_eq!(config.for_channel(322)[0].text, "locked");
    state::ingest("THREAD_UPDATE", r#"{"id":"322","thread_metadata":{"locked":false}}"#);
    assert_eq!(config.for_channel(322)[0].text, "nsfw");
    config.badges.remove("11");
    assert!(config.for_channel(322).is_empty());
    state::reset();
}

#[test]
fn locates_channel_names() {
    use crate::utils::pins::{Address, Offset, Pins};
    for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
            continue;
        };
        let sites = locate(&image).unwrap_or_else(|e| panic!("{variable}: {e}"));
        let mut pins = Pins::open(&image, "channel_badges");
        pins.pin("convert", Address(sites.convert - image.base));
        pins.pin("element_id_offset", Offset(sites.element_id));
        for (key, site) in ["channel", "category", "deferred"].into_iter().zip(sites.calls) {
            pins.pin(key, Address(site - image.base));
        }
    }
}
