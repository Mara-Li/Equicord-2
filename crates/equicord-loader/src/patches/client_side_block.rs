use std::collections::HashSet;
use std::mem::{MaybeUninit, offset_of, transmute};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::locate::functions_referencing;
use crate::api::{settings_model, state};
use crate::plugin_api::extensions::is_snowflake;
use crate::utils::arguments;
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::hook::replace_direct_call;
use crate::utils::image::{Callees, Image};
use crate::utils::ops::Op;

#[derive(Clone, Copy)]
#[repr(C)]
struct Row {
    details: MaybeUninit<[usize; 64]>,
    user: u64,
    tail: MaybeUninit<[usize; 3]>,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct List {
    begin: *const Row,
    end: *const Row,
    context: [usize; 3],
}

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn locate(image: &Image) -> Result<(usize, usize), String> {
    let tabs = functions_referencing(image, b"mf-list");
    let empty = functions_referencing(image, b"mf-empty");
    let rows = functions_referencing(image, b"mf-row");
    let names = functions_referencing(image, b"mf-name");
    let calls: Vec<_> = tabs
        .intersection(&empty)
        .flat_map(|&tab| image.branches_of(tab, Callees::DIRECT_AND_SLOT_CALLS))
        .filter(|(_, target)| rows.contains(target) && names.contains(target))
        .collect();
    let [(site, list)] = calls[..] else {
        return Err(format!("found {} mutual friend lists", calls.len()));
    };
    arguments::forwards(image, list, 2).map_err(|err| err.describe("mutual friend list"))?;
    let (_, end) = image.function_bounds(list).ok_or("missing mutual friend list bounds")?;
    let begin = Holder::Loaded {
        from: Root::Argument(1),
        offset: 0,
    };
    let mut fields = [false; 5];
    let mut user = false;
    let mut stride = false;
    flow::walk::<()>(image, list, end, |ins, state| {
        match ins.op {
            Op::Load { mem, size: 8, pair, .. } => {
                for extra in [0, 8].into_iter().take(1 + usize::from(pair.is_some())) {
                    let Value::Loaded { from, offset, .. } = state.load(mem, extra, 8) else {
                        continue;
                    };
                    if from == Holder::Argument(1) && (0..=32).contains(&offset) && offset % 8 == 0 {
                        fields[offset as usize / 8] = true;
                    }
                    user |= from == begin && offset == offset_of!(Row, user) as i64;
                }
            }
            Op::Add { imm, .. } if imm == size_of::<Row>() as i64 && user => stride = true,
            _ => {}
        }
        ControlFlow::Continue(())
    });
    if !fields.into_iter().all(|v| v) || !user || !stride {
        return Err(format!(
            "unknown mutual friend rows {fields:?} user={user} stride={stride}"
        ));
    }
    Ok((site, list))
}

extern "C-unwind" fn render(parent: usize, list: *const List) -> usize {
    // SAFETY: the checked two-argument builder is published before the call is replaced.
    let original: extern "C-unwind" fn(usize, *const List) -> usize =
        unsafe { transmute(ORIGINAL.load(Ordering::Acquire)) };
    let filtered = std::panic::catch_unwind(|| {
        if !settings_model::get("plugins.ClientSideBlock.enabled") {
            return None;
        }
        // SAFETY: the builder reads both bounds and three captures from its second argument.
        let mut view = unsafe { *list.as_ref()? };
        let bytes = (view.end as usize).checked_sub(view.begin as usize)?;
        let count = bytes / size_of::<Row>();
        if view.begin.is_null()
            || !view.begin.is_aligned()
            || !bytes.is_multiple_of(size_of::<Row>())
            || !(1..=4096).contains(&count)
        {
            return None;
        }
        // SAFETY: the native range borrows these rows until the builder returns.
        let rows = unsafe { std::slice::from_raw_parts(view.begin, count) };
        if !rows.iter().all(|row| is_snowflake(row.user)) {
            return None;
        }
        let ids = settings_model::value("plugins.ClientSideBlock.usersToBlock");
        let blocked: HashSet<_> = ids
            .as_ref()
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect();
        let hide = settings_model::get_or("plugins.ClientSideBlock.hideBlockedUsers", true);
        let mut visible: Option<Vec<Row>> = None;
        for (index, row) in rows.iter().enumerate() {
            let id = row.user.to_string();
            if blocked.contains(id.as_str()) || (hide && state::is_blocked(&id)) {
                visible.get_or_insert_with(|| rows[..index].to_vec());
            } else if let Some(copy) = &mut visible {
                copy.push(*row);
            }
        }
        let visible = visible?;
        let range = visible.as_ptr_range();
        view.begin = range.start;
        view.end = range.end;
        Some((view, visible))
    });
    match filtered {
        Ok(Some((view, _rows))) => original(parent, &view),
        _ => original(parent, list),
    }
}

pub fn install(image: &Image) -> String {
    let (site, target) = match locate(image) {
        Ok(ends) => ends,
        Err(error) => return format!("ClientSideBlock: {error}"),
    };
    if let Err(error) = replace_direct_call(image, site, target, render as *const () as usize, || {
        ORIGINAL.store(target, Ordering::Release);
        Ok(())
    }) {
        return format!("ClientSideBlock: {error}");
    }
    "ClientSideBlock: mutual friends".into()
}

#[test]
fn client_side_block_filters_borrowed_friends_without_a_guild() {
    use crate::api::settings_model::tests::{Home, swap_store};
    use serde_json::json;

    extern "C-unwind" fn capture(parent: usize, list: *const List) -> usize {
        // SAFETY: both the fixture and the filtered view live through this call.
        let (view, rows) = unsafe {
            let view = &*list;
            let count = (view.end.addr() - view.begin.addr()) / size_of::<Row>();
            (view, std::slice::from_raw_parts(view.begin, count))
        };
        assert_eq!(parent, 42);
        assert_eq!(view.context, [3, 4, 5]);
        rows.iter().fold(0, |n, row| n * 10 + (row.user % 10) as usize)
    }

    let _home = Home::new("mutual-friends");
    let mut saved = Default::default();
    swap_store(&mut saved);
    state::reset();
    let previous = ORIGINAL.swap(capture as *const () as usize, Ordering::AcqRel);
    let rows = [1, 2, 3, 4].map(|id| Row {
        details: MaybeUninit::uninit(),
        user: 200000000000000000 + id,
        tail: MaybeUninit::uninit(),
    });
    let range = rows.as_ptr_range();
    let list = List {
        begin: range.start,
        end: range.end,
        context: [3, 4, 5],
    };
    state::ingest("RELATIONSHIP_ADD", r#"{"id":"200000000000000003","type":2}"#);
    settings_model::set("plugins.ClientSideBlock.enabled", true);
    assert_eq!(render(42, &list), 124);
    settings_model::put("plugins.ClientSideBlock.guildWhiteList", json!("100"));
    settings_model::put(
        "plugins.ClientSideBlock.usersToBlock",
        json!("200000000000000002, 200000000000000004"),
    );
    assert_eq!(render(42, &list), 1);
    settings_model::set("plugins.ClientSideBlock.hideBlockedUsers", false);
    assert_eq!(render(42, &list), 13);
    settings_model::set("plugins.ClientSideBlock.hideBlockedUsers", true);
    state::ingest("RELATIONSHIP_REMOVE", r#"{"id":"200000000000000003"}"#);
    assert_eq!(render(42, &list), 13);
    settings_model::put(
        "plugins.ClientSideBlock.usersToBlock",
        json!(rows.map(|row| row.user.to_string()).join(", ")),
    );
    assert_eq!(render(42, &list), 0);
    settings_model::set("plugins.ClientSideBlock.enabled", false);
    assert_eq!(render(42, &list), 1234);
    ORIGINAL.store(previous, Ordering::Release);
    state::reset();
    swap_store(&mut saved);
}

#[test]
fn locates_client_side_block_mutual_friends() {
    for var in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
        let Some((_memory, image)) = crate::utils::image::testing::load(var) else {
            continue;
        };
        let (site, list) = locate(&image).unwrap_or_else(|error| panic!("{var}: {error}"));
        let mut pins = crate::utils::pins::Pins::open(&image, "client_side_block");
        pins.address("mutual_friends", site);
        pins.address("rows", list);
    }
}
