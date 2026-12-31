use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

use super::locate::functions_referencing;
use crate::api::{settings_model, state};
use crate::utils::arguments;
use crate::utils::hook::Hook;
use crate::utils::image::{Callees, Image};

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

fn locate(image: &Image) -> Option<usize> {
    let lists = functions_referencing(image, b"dm-spacer");
    let rows = functions_referencing(image, b"dm-item");
    let selectors = functions_referencing(
        image,
        b"discord_desktop_shared::selectors::Model<libdiscord::selector_router::Of<libdiscord_channels::selectors::DmListOrder>>",
    );
    let calls = lists
        .iter()
        .flat_map(|&list| image.callees(list, Callees::DIRECT_AND_SLOT_CALLS))
        .collect::<BTreeSet<_>>();
    let mut readers = calls.intersection(&selectors).copied().filter(|&reader| {
        let mut callers = HashMap::new();
        for site in image.callers(reader) {
            let Some(parent) = image.function_start(site) else {
                return false;
            };
            *callers.entry(parent).or_insert(0) += 1;
        }
        let mut counts = callers.values().copied().collect::<Vec<_>>();
        counts.sort_unstable();
        counts == [1, 1, 1, 3, 3]
            && lists.iter().any(|list| callers.get(list) == Some(&3))
            && rows.iter().any(|row| callers.get(row) == Some(&1))
            && arguments::forwards(image, reader, 2).is_ok()
    });
    let reader = readers.next()?;
    readers.next().is_none().then_some(reader)
}

#[derive(Default)]
struct Order {
    source: Vec<u64>,
    categories: Vec<Value>,
    custom: bool,
    sorted: Vec<u64>,
}

impl Order {
    fn apply(&mut self, ids: &[u64], categories: &[Value], custom: bool) -> &[u64] {
        if self.custom == custom && self.source == ids && self.categories == categories {
            return &self.sorted;
        }
        let mut ranks = HashMap::new();
        for (section, category) in categories.iter().enumerate() {
            let Some(channels) = category["channels"].as_array() else {
                continue;
            };
            for (position, id) in channels.iter().enumerate() {
                if let Some(id) = id.as_str().and_then(|s| s.parse::<u64>().ok()) {
                    ranks.entry(id).or_insert((section, if custom { position } else { 0 }));
                }
            }
        }
        let mut sorted = ids.to_vec();
        sorted.sort_by_key(|id| ranks.get(id).copied().unwrap_or((usize::MAX, 0)));
        self.source = ids.to_vec();
        self.categories = categories.to_vec();
        self.custom = custom;
        self.sorted = sorted;
        &self.sorted
    }
}

extern "Rust" fn read_order(workspace: usize, app: usize) -> (*const u64, usize) {
    type Reader = extern "Rust" fn(usize, usize) -> (*const u64, usize);
    // SAFETY: Hook publishes the two-argument DmListOrder trampoline before redirecting calls.
    let original: Reader = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    let (ids, len) = original(workspace, app);
    if len < 2 || ids.is_null() || !settings_model::get_or("plugins.PinDMs.enabled", false) {
        return (ids, len);
    }
    let Some(user) = state::current_user_id() else {
        return (ids, len);
    };
    catch_unwind(|| {
        settings_model::with_read(|settings| {
            let Some(categories) = settings
                .get("plugins.PinDMs.userBasedCategoryList")
                .and_then(|users| users.get(&user))
                .and_then(Value::as_array)
                .filter(|list| !list.is_empty())
            else {
                return (ids, len);
            };
            let custom = settings.get("plugins.PinDMs.pinOrder").and_then(Value::as_u64) == Some(1);
            thread_local! {
                static ORDER: RefCell<Order> = RefCell::default();
            }
            // SAFETY: DmListOrder returns a borrowed slice of channel IDs. The sidebar and navigation consume it synchronously.
            let source = unsafe { std::slice::from_raw_parts(ids, len) };
            ORDER.with_borrow_mut(|order| (order.apply(source, categories, custom).as_ptr(), len))
        })
    })
    .unwrap_or((ids, len))
}

pub fn install(image: &Image) -> String {
    let Some(reader) = locate(image) else {
        return "PinDMs: DM list order unavailable".into();
    };
    // SAFETY: The sidebar and keyboard navigation share the checked Rust slice getter.
    match unsafe { Hook::install(reader, read_order as *const () as usize, &ORIGINAL) } {
        Ok(_) => format!("PinDMs: hooked DM list order at {:#x}", reader - image.base),
        Err(error) => format!("PinDMs: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::Pins;
    use serde_json::json;

    #[test]
    fn pin_dms_preserves_native_order_within_categories_and_after_pins() {
        let categories = [
            json!({"channels":["20","30","90"]}),
            json!({"channels":["40","30","50"]}),
        ];
        let ids = [10, 50, 30, 60, 40, 20];
        let mut order = Order::default();
        assert_eq!(order.apply(&ids, &categories, false), [30, 20, 50, 40, 10, 60]);
        assert_eq!(order.apply(&ids, &categories, true), [20, 30, 40, 50, 10, 60]);
        assert_eq!(order.apply(&ids, &categories[..1], true), [20, 30, 10, 50, 60, 40]);
        assert_eq!(order.apply(&[30, 10, 20], &categories, false), [30, 20, 10]);
        assert_eq!(order.apply(&[20, 10, 30], &categories, false), [20, 30, 10]);
    }

    #[test]
    fn pin_dms_reads_only_the_active_accounts_pins() {
        static IDS: [u64; 4] = [11, 22, 33, 44];
        fn original(workspace: usize, app: usize) -> (*const u64, usize) {
            assert_eq!((workspace, app), (1, 2));
            (IDS.as_ptr(), IDS.len())
        }
        let _home = settings_model::tests::Home::new("pin-dms");
        let mut settings = std::collections::BTreeMap::from([
            ("plugins.PinDMs.enabled".into(), json!(true)),
            (
                "plugins.PinDMs.userBasedCategoryList".into(),
                json!({"10":[{"channels":["44","22"]}],"20":[{"channels":["33"]}]}),
            ),
        ]);
        settings_model::tests::swap_store(&mut settings);
        ORIGINAL.store(original as *const () as usize, Ordering::Release);
        let read = || {
            let (ptr, len) = read_order(1, 2);
            assert_eq!(len, IDS.len());
            // SAFETY: Copy the fixture or thread-local result before the next selector call.
            unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()
        };
        state::reset();
        assert_eq!(read(), IDS);
        state::ingest("READY", r#"{"user":{"id":"10"}}"#);
        assert_eq!(read(), [22, 44, 11, 33]);
        settings_model::put("plugins.PinDMs.pinOrder", json!(1));
        assert_eq!(read(), [44, 22, 11, 33]);
        state::ingest("READY", r#"{"user":{"id":"20"}}"#);
        assert_eq!(read(), [33, 11, 22, 44]);
        settings_model::set("plugins.PinDMs.enabled", false);
        assert_eq!(read_order(1, 2), (IDS.as_ptr(), IDS.len()));
        ORIGINAL.store(0, Ordering::Release);
        state::reset();
        settings_model::tests::swap_store(&mut settings);
    }

    #[test]
    fn locates_pin_dms_order() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let reader = locate(&image).unwrap_or_else(|| panic!("{variable}: missing DM list order"));
            let mut pins = Pins::open(&image, "pin_dms");
            pins.address("reader", reader);
        }
    }
}
