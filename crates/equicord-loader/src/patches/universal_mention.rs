use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::MaybeUninit;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::at_someone::{GROW_ONE, ROW, Rows};
use crate::api::{settings_model, state};
use crate::utils::arguments::forwards;
use crate::utils::flow::{self, Holder, Root, Value};
use crate::utils::hook::Hook;
use crate::utils::image::{Callees, Image};
use crate::utils::ops::{Op, Target};

fn locate(image: &Image, rows: usize) -> Result<([usize; 2], usize), String> {
    let callees = image.callees(rows, Callees::DIRECT_AND_SLOT_CALLS);
    let mut builders = BTreeMap::<usize, BTreeSet<usize>>::new();
    for (search, _) in image.functions_in_file(b"expressions/src/mention_names.rs") {
        if !callees.contains(&search) {
            continue;
        }
        for collect in image.callees(search, Callees::DIRECT_AND_SLOT_CALLS) {
            let Some((start, end)) = image.function_bounds(collect) else {
                continue;
            };
            if start != collect || end - start > 2048 || forwards(image, start, 2).is_err() {
                continue;
            }
            let field = |offset| Value::Loaded {
                from: Holder::Argument(0),
                offset,
                size: 8,
            };
            let indirect = |base, offset| Value::Loaded {
                from: Holder::Loaded {
                    from: Root::Argument(0),
                    offset: base,
                },
                offset,
                size: 8,
            };
            let mut bounds = false;
            let mut build = None;
            let mut missing = false;
            let mut copied = false;
            let first = usize::from(!image.arm64);
            flow::walk_with_output::<()>(image, start, end, |insn, state| {
                if let Some(test) = state.test(insn) {
                    bounds |=
                        (test.lhs, test.rhs) == (field(8), field(24)) || (test.rhs, test.lhs) == (field(8), field(24));
                    missing |= build.is_some() && test.rhs == Value::Constant(2);
                }
                if let Op::Call(Target::Direct(target)) = insn.op
                    && state.argument(first) == field(32)
                    && state.argument(first + 1) == indirect(40, 0)
                    && state.argument(first + 2) == indirect(40, 8)
                    && state.argument(first + 3) == indirect(48, 0)
                    && state.argument(first + 4) == indirect(8, 0)
                {
                    build = Some(target);
                }
                copied |= matches!(insn.op, Op::Call(_)) && missing && state.argument(2) == Value::Constant(ROW as u64);
                ControlFlow::Continue(())
            });
            if let Some(builder) = build
                && bounds
                && copied
            {
                builders.entry(builder).or_default().insert(collect);
            }
        }
    }
    let mut matches = builders.into_iter().filter(|(_, found)| found.len() == 2);
    let Some((builder, found)) = matches.next() else {
        return Err("user suggestion collectors missing".into());
    };
    if matches.next().is_some() {
        return Err("ambiguous user suggestion builder".into());
    }
    Ok(([*found.first().unwrap(), *found.last().unwrap()], builder))
}

static COLLECT: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
static BUILD: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static QUERY: Cell<Option<(String, usize)>> = const { Cell::new(None) };
}

pub(super) fn search(query: *const u8, len: usize, limit: usize, original: impl FnOnce() -> Rows) -> Rows {
    if BUILD.load(Ordering::Acquire) == 0 || !settings_model::get_or("plugins.UniversalMention.enabled", false) {
        return original();
    }
    // SAFETY: the suggestions hook borrows the same query slice for the duration of this call.
    let Ok(text) = std::str::from_utf8(unsafe { std::slice::from_raw_parts(query, len) }) else {
        return original();
    };
    struct Restore(Option<(String, usize)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            QUERY.set(self.0.take());
        }
    }
    let _restore = Restore(QUERY.replace(Some((text.to_lowercase(), limit))));
    original()
}

#[repr(C, align(8))]
struct UserRow([MaybeUninit<u8>; ROW]);

type Collect = extern "C-unwind" fn(*mut usize) -> Rows;
type Build = extern "C-unwind" fn(usize, u64, MaybeUninit<u64>, usize, u64) -> UserRow;

extern "C-unwind" fn collect<const I: usize>(iter: *mut usize) -> Rows {
    // SAFETY: installed only on the two checked iterator collectors.
    let original: Collect = unsafe { std::mem::transmute(COLLECT[I].load(Ordering::Acquire)) };
    let Some((query, limit)) = QUERY.take() else {
        return original(iter);
    };
    let only_dm = settings_model::get_or("plugins.UniversalMention.onlyDMUsers", false);
    let global = settings_model::get_or("plugins.UniversalMention.globalMention", false);
    // SAFETY: locate checks the cursor, end and all five arguments passed to the native row builder.
    unsafe {
        let store = *iter.add(4);
        let guild = *iter.add(5) as *const u64;
        let tag = *guild;
        if tag > 1 {
            return original(iter);
        }
        let guild_id = guild.add(1).cast::<MaybeUninit<u64>>().read();
        let scope = (tag == 1 && !global && !only_dm).then(|| guild_id.assume_init());
        let Some(ids) = state::mention_users(&query, only_dm, scope) else {
            return original(iter);
        };
        let context = *(*iter.add(6) as *const usize);
        let build: Build = std::mem::transmute(BUILD.load(Ordering::Acquire));
        if scope.is_none() {
            *iter.add(1) = *iter.add(3);
        }
        extend(original(iter), ids, limit, |id| {
            build(store, tag, guild_id, context, id)
        })
    }
}

// SAFETY: the vector and built rows must use the same Phoenix layout and allocator.
unsafe fn extend(mut rows: Rows, ids: Vec<u64>, limit: usize, mut build: impl FnMut(u64) -> UserRow) -> Rows {
    let native = rows.len;
    for id in ids {
        if rows.len >= limit {
            break;
        }
        if (0..native).any(|i| {
            let user = rows.rows.add(i).cast::<u64>();
            user.read() == 1 && user.add(1).read() == id
        }) {
            continue;
        }
        let row = build(id);
        if row.0.as_ptr().cast::<u64>().read() == 2 {
            continue;
        }
        if rows.len == rows.capacity {
            let grow: extern "C-unwind" fn(&mut Rows) = std::mem::transmute(GROW_ONE.load(Ordering::Acquire));
            grow(&mut rows);
        }
        rows.rows.add(rows.len).cast::<UserRow>().write(row);
        rows.len += 1;
    }
    rows
}

pub(super) fn install(image: &Image, rows: usize) -> Result<String, String> {
    let (collectors, builder) = locate(image, rows)?;
    let detours: [Collect; 2] = [collect::<0>, collect::<1>];
    for (i, address) in collectors.into_iter().enumerate() {
        // SAFETY: both functions consume an iterator and return the same native row vector.
        unsafe { Hook::install(address, detours[i] as usize, &COLLECT[i]) }
            .map_err(|e| format!("collector hook failed: {e}"))?;
    }
    BUILD.store(builder, Ordering::Release);
    Ok(format!("UniversalMention user rows at {:#x}", builder - image.base))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::{Address, Pins};

    #[test]
    fn universal_mention_keeps_native_users_and_skips_missing_rows() {
        let mut storage = [[0u64; ROW / 8]; 3];
        storage[0][..2].copy_from_slice(&[1, 51]);
        let rows = Rows {
            capacity: storage.len(),
            rows: storage.as_mut_ptr().cast(),
            len: 1,
        };
        let mut built = Vec::new();
        // SAFETY: aligned storage holds all rows up to the limit, so the native allocator is never called.
        let rows = unsafe {
            extend(rows, vec![51, 52, 53, 54], 2, |id| {
                built.push(id);
                let mut row = UserRow([MaybeUninit::new(0); ROW]);
                let words = row.0.as_mut_ptr().cast::<u64>();
                words.write(if id == 52 { 2 } else { 1 });
                words.add(1).write(id);
                row
            })
        };
        assert_eq!(rows.len, 2);
        assert_eq!(built, [52, 53]);
        assert_eq!(storage[0][1], 51);
        assert_eq!(storage[1][1], 53);
    }

    #[test]
    fn locates_universal_mention_collectors() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let rows = crate::patches::at_someone::locate_suggestions(&image).unwrap();
            let ([a, b], builder) = locate(&image, rows.rows).unwrap();
            let mut pins = Pins::open(&image, "universal_mention");
            pins.pin("collect_0", Some(Address(a - image.base)));
            pins.pin("collect_1", Some(Address(b - image.base)));
            pins.pin("builder", Some(Address(builder - image.base)));
        }
    }
}
