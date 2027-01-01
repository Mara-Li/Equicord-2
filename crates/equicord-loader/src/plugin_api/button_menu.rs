use core::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::components::gpui::{self, Div, Gpui, MenuMark, Places};
use crate::plugin_api::extensions::{self, ExtensionEntry};
use crate::plugin_api::notifications::card;

const WIDTH: f32 = 220.0;
const GAP: f32 = 8.0;
const ROW_HEIGHT: f32 = 32.0;
const PADDING: f32 = 6.0;
const MOST_ROWS: usize = 64;
const MOST_CHILDREN: usize = 256;
const ROW_PREFIX: &str = "button_menu\x1f";

/// One id per row position. Menu rows stay in keyboard navigation after the menu is gone, so their click argument
/// has to be static, and the row it names is looked up in the menu last drawn when it is clicked.
static ROWS: Places<MOST_ROWS> = Places::new();
static CHILD_ROWS: Places<MOST_CHILDREN> = Places::new();
static ROWS_FULL_LOGGED: AtomicBool = AtomicBool::new(false);
static DRAWN: Mutex<Option<Drawn>> = Mutex::new(None);

/// The menu last drawn: whose it is, and the item id of each row by position (`None` for a row with no click).
struct Drawn {
    slot: String,
    target: String,
    owner: String,
    id: String,
    rows: Vec<Option<String>>,
    submenu: Option<String>,
}

fn drawn() -> std::sync::MutexGuard<'static, Option<Drawn>> {
    DRAWN.lock().unwrap_or_else(|err| err.into_inner())
}

fn record_drawn(entry: &ExtensionEntry, rows: Vec<Option<String>>) {
    *drawn() = Some(Drawn {
        slot: entry.slot.clone(),
        target: entry.target.clone(),
        owner: entry.owner.clone(),
        id: entry.id.clone(),
        submenu: entry.meta["submenu"].as_str().map(str::to_owned),
        rows,
    });
}

fn row_id(index: usize) -> Option<&'static str> {
    ROWS.get(index, || format!("{ROW_PREFIX}{index}"))
}

#[derive(Clone, Copy)]
pub enum Placement {
    Above(f32),
    Below(f32),
    Right(f32),
    Window { at: [f32; 2], size: [f32; 2] },
}

fn item_mark(g: &Gpui, item: &Value) -> MenuMark {
    item["checked"].as_bool().map_or_else(
        || MenuMark::Action {
            icon: g.valid_icon(item),
            danger: item["danger"] == true,
        },
        MenuMark::Checkbox,
    )
}

pub fn attach(g: &Gpui, cell: Div, entry: &ExtensionEntry, placement: Placement) -> Div {
    let Some(items) = entry.meta["menu"].as_array().filter(|items| !items.is_empty()) else {
        return cell;
    };
    g.begin_menu_navigation();
    let mut panel = g.menu_panel(WIDTH);
    let mut rows = Vec::with_capacity(items.len().min(MOST_ROWS));
    for (index, item) in items.iter().enumerate() {
        let Some(item_id) = item["id"].as_str() else {
            continue;
        };
        let label = item["label"].as_str().unwrap_or(item_id);
        let has_children = matches!(entry.slot.as_str(), "window_menu" | "user_area")
            && item["children"].as_array().is_some_and(|children| !children.is_empty());
        let mark = if has_children {
            MenuMark::Submenu
        } else {
            item_mark(g, item)
        };
        let row = if item["disabled"].as_bool() == Some(true)
            || item
                .get("editRole")
                .is_some_and(|target| super::context_menu::role_editor(target).is_none())
        {
            rows.push(None);
            g.disabled_menu_row(label, mark)
        } else if let Some(id) = row_id(index) {
            rows.resize(index, None);
            rows.push(Some(item_id.to_owned()));
            let selected = has_children && entry.meta["submenu"] == item_id;
            let row = g.menu_row(id, label, mark, selected, on_item);
            if !has_children && entry.meta["submenu"].is_string() {
                g.on_menu_hover(row, id, close_submenu)
            } else {
                row
            }
        } else {
            if !ROWS_FULL_LOGGED.swap(true, Ordering::Relaxed) {
                crate::log(&format!(
                    "button_menu: the {} menu {} has more rows than its {MOST_ROWS} places, the rest are left out",
                    entry.owner, entry.id
                ));
            }
            break;
        };
        panel = g.child(panel, row);
    }
    let height = rows.len() as f32 * ROW_HEIGHT + 2.0 * PADDING;
    if matches!(entry.slot.as_str(), "window_menu" | "user_area")
        && let Some(parent) = entry.meta["submenu"].as_str()
        && let Some(index) = rows.iter().position(|row| row.as_deref() == Some(parent))
        && let Some(children) = items[index]["children"]
            .as_array()
            .filter(|children| !children.is_empty())
    {
        let count = children.len().min(MOST_CHILDREN);
        let list_height = count as f32 * ROW_HEIGHT;
        let row = index as f32 * ROW_HEIGHT;
        let (key, x, y, height) = if let Placement::Window { at, size } = placement {
            let [left, top] = window_position(at, size, height);
            let height = list_height.min((size[1] - 2.0 * (GAP + PADDING)).max(ROW_HEIGHT));
            let x = if left + WIDTH * 2.0 + GAP <= size[0] {
                WIDTH
            } else {
                (-WIDTH).max(GAP - left)
            };
            let y = row.min(size[1] - top - height - GAP - 2.0 * PADDING).max(GAP - top);
            ("window-menu-children", x, y, height)
        } else {
            let visible = list_height.min(8.0 * ROW_HEIGHT);
            (
                "user-area-menu-children",
                WIDTH,
                row.min(height - visible - 2.0 * PADDING),
                visible,
            )
        };
        g.menu_navigation_panel(1, Some((key, height, ROW_HEIGHT)));
        let mut list = g.stack(0.0);
        rows.resize(MOST_ROWS, None);
        for (i, child) in children.iter().take(count).enumerate() {
            let Some(id) = CHILD_ROWS.get(i, || format!("{ROW_PREFIX}{}", MOST_ROWS + i)) else {
                break;
            };
            let item = child["id"].as_str().unwrap_or_default();
            let label = child["label"].as_str().unwrap_or(item);
            let mark = item_mark(g, child);
            let row = if child["disabled"] == true || item.is_empty() {
                rows.push(None);
                g.disabled_menu_row(label, mark)
            } else {
                rows.push(Some(item.to_owned()));
                g.menu_row(id, label, mark, false, on_item)
            };
            list = g.child(list, row);
        }
        g.menu_navigation_panel(0, None);
        let list = g.scroll_box(key, None, Some(height), None, false, list);
        let submenu = g.style(g.child(g.menu_panel(WIDTH), list), |style| {
            style.put(style.layout.position, 1u8);
            style.px::<1>(style.layout.inset, y);
            style.px::<1>(style.layout.inset + 24, x);
        });
        panel = g.child(panel, submenu);
    }
    if let Placement::Window { at, size } = placement
        && let Some(item) = entry.meta["popoutItem"].as_str()
        && let Some(index) = rows.iter().position(|row| row.as_deref() == Some(item))
        && let Some(node) = entry.meta.get("popout").filter(|node| node.is_object())
    {
        let [left, top] = window_position(at, size, height);
        let max_height = (size[1] - 2.0 * (GAP + PADDING)).clamp(ROW_HEIGHT, 360.0);
        let x = if left + WIDTH * 2.0 + 2.0 * GAP <= size[0] {
            WIDTH + GAP
        } else {
            (-WIDTH - GAP).max(GAP - left)
        };
        let y = ((index as f32 + 0.5) * ROW_HEIGHT - max_height / 2.0)
            .min(size[1] - top - max_height - GAP - 2.0 * PADDING)
            .max(GAP - top);
        let body = crate::components::settings::tabs::plugins::render_extension_node(
            g,
            "window_menu",
            &entry.owner,
            &entry.id,
            node,
        );
        let scroll = g.scroll_box("window-menu-popout", None, Some(max_height), None, false, body);
        let popout = g.style(g.child(g.menu_panel(WIDTH), scroll), |style| {
            style.put(style.layout.position, 1u8);
            style.px::<1>(style.layout.inset, y);
            style.px::<1>(style.layout.inset + 24, x);
        });
        panel = g.child(panel, popout);
    }
    record_drawn(entry, rows);
    let layer = g.style(panel, |style| {
        style.put(style.layout.position, 1u8);
        match placement {
            Placement::Above(height) => {
                style.px::<1>(style.layout.inset + 16, height + GAP);
                style.px::<1>(style.layout.inset + 24, 0.0);
            }
            Placement::Below(height) => {
                style.px::<1>(style.layout.inset, height + GAP);
                style.px::<1>(style.layout.inset + 8, 0.0);
            }
            Placement::Right(width) => {
                style.px::<1>(style.layout.inset, 0.0);
                style.px::<1>(style.layout.inset + 24, width + GAP);
            }
            Placement::Window { at, size } => {
                let [left, top] = window_position(at, size, height);
                style.px::<1>(style.layout.inset, top);
                style.px::<1>(style.layout.inset + 8, size[0] - card::CAPTIONS - left - WIDTH);
            }
        }
    });
    g.deferred_overlay(cell, layer, Some(dismiss))
}

fn window_position([left, top]: [f32; 2], [width, height]: [f32; 2], menu: f32) -> [f32; 2] {
    let top = if top + menu + GAP > height { top - menu } else { top };
    [left.min(width - WIDTH - GAP).max(GAP), top.max(GAP)]
}

const GIF_MENU: &str = "gif-picker";

pub(crate) fn open_gif_menu(entry: &ExtensionEntry, id: &str) -> bool {
    use crate::api::gateway::{self, Verdict};
    use crate::plugin_api::context_menu::PATCH_EVENT;

    let Some(([x, y], ..)) = *gpui::LAST_PRESS.lock().unwrap_or_else(|err| err.into_inner()) else {
        return false;
    };
    let Some(item) = entry.meta["items"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == id))
    else {
        return false;
    };
    if item["folder"] == true || (entry.slot != "gif_picker" && item["kind"] != "gif") {
        return false;
    }
    let channel = extensions::live_context().channel_id.to_string();
    let payload = json!({
        "navId": GIF_MENU, "navIds": [GIF_MENU], "children": [],
        "channelId": channel, "gif": item, "pickerOwner": entry.owner,
    });
    let Some(Verdict::Replace(layout)) = gateway::local(PATCH_EVENT, payload.to_string()) else {
        return false;
    };
    let Ok(layout) = serde_json::from_str::<Value>(&layout) else {
        return false;
    };
    let mut menu = Vec::new();
    for group in layout["children"].as_array().into_iter().flatten() {
        for patch in group.as_array().into_iter().flatten() {
            if !patch["owner"].is_string() || !patch["id"].is_string() {
                continue;
            }
            let mut row = patch.clone();
            if let Some(children) = row["children"].as_array_mut() {
                children.retain(|child| child["id"].is_string());
                for child in children {
                    child["owner"] = patch["owner"].clone();
                }
            }
            menu.push(row);
        }
    }
    if menu.is_empty() {
        return false;
    }
    let meta = json!({"x":x, "y":y, "channelId":channel, "menu":menu});
    if extensions::register("", "window_menu", "", GIF_MENU, meta).is_err() {
        return false;
    }
    card::redraw();
    true
}

pub fn window_menu(parent: Div) -> Div {
    let Some(entry) = extensions::visible_for_slot("window_menu")
        .into_iter()
        .rfind(|entry| entry.meta["menu"].is_array())
    else {
        return parent;
    };
    let (Some(x), Some(y), Some(size)) = (entry.meta["x"].as_f64(), entry.meta["y"].as_f64(), card::window_size())
    else {
        return parent;
    };
    let at = [x, y].map(|along| along as f32 / gpui::zoom());
    attach(&Gpui, parent, &entry, Placement::Window { at, size })
}

fn close_submenu(_: &'static str) {
    let menu = drawn();
    if let Some(menu) = menu.as_ref().filter(|menu| menu.submenu.is_some()) {
        extensions::update(
            &menu.owner,
            &menu.slot,
            &menu.target,
            &menu.id,
            json!({ "submenu": null }),
        );
    }
}

fn on_item(row: &'static str) {
    let Some(index) = row
        .strip_prefix(ROW_PREFIX)
        .and_then(|index| index.parse::<usize>().ok())
    else {
        return;
    };
    let Some((slot, target, owner, id, drawn_item, submenu)) = drawn().as_ref().and_then(|menu| {
        Some((
            menu.slot.clone(),
            menu.target.clone(),
            menu.owner.clone(),
            menu.id.clone(),
            menu.rows.get(index)?.clone()?,
            menu.submenu.clone(),
        ))
    }) else {
        return;
    };
    let Some(entry) = extensions::all_entries()
        .into_iter()
        .find(|entry| entry.slot == slot && entry.target == target && entry.owner == owner && entry.id == id)
    else {
        return;
    };
    let (slot, target, owner, id) = (&entry.slot, &entry.target, &entry.owner, &entry.id);
    let Some(mut items) = entry.meta["menu"].as_array().cloned() else {
        return;
    };
    let parent = submenu.filter(|_| index >= MOST_ROWS);
    let item = if let Some(parent) = &parent {
        if entry.meta["submenu"] != *parent {
            return;
        }
        items
            .iter_mut()
            .find(|item| item["id"] == *parent && item["disabled"] != true)
            .and_then(|item| item["children"].get_mut(index - MOST_ROWS))
    } else {
        items.get_mut(index)
    };
    let Some(item) = item.filter(|item| item["disabled"] != true) else {
        return;
    };
    let Some(item_id) = item["id"].as_str().map(str::to_owned) else {
        return;
    };
    if item_id != drawn_item {
        return crate::log(&format!(
            "button_menu: row {index} of the {owner} menu {id} changed from {drawn_item} to {item_id} since it was drawn, the click is left alone"
        ));
    }
    if matches!(slot.as_str(), "window_menu" | "user_area")
        && parent.is_none()
        && item["children"].as_array().is_some_and(|rows| !rows.is_empty())
    {
        extensions::update(owner, slot, target, id, json!({ "submenu": item_id, "popout": null }));
        return;
    }
    if slot == "window_menu"
        && let Some(role) = item.get("editRole")
    {
        if let Some(edit) = super::context_menu::role_editor(role) {
            extensions::update(owner, slot, target, id, json!({"menu":null,"submenu":null}));
            edit();
        }
        return;
    }
    if slot == "window_menu" && owner.is_empty() && id == GIF_MENU {
        let mut event = json!({
            "target": GIF_MENU, "owner": item["owner"], "id": item_id, "channelId": entry.meta["channelId"],
        });
        extensions::add_click_modifiers(&mut event);
        extensions::update(owner, slot, target, id, json!({"menu":null,"submenu":null}));
        return crate::bridge::dispatch_event("equicord:context-menu-click", event);
    }
    let open = match item["checked"].as_bool() {
        Some(checked) => {
            item["checked"] = json!(!checked);
            true
        }
        None => item["dontCloseOnAction"].as_bool() == Some(true),
    };
    let patch = if open {
        json!({"menu":items})
    } else {
        json!({"menu":null,"submenu":null})
    };
    extensions::update(owner, slot, target, id, patch);
    let mut event = json!({ "slot": slot, "target": target, "owner": owner, "id": id, "item": item_id, "open": open });
    if let Some(parent) = parent {
        event["parent"] = json!(parent);
    }
    crate::bridge::dispatch_event("equicord:extension-menu", event);
}

fn dismiss(app: *mut c_void) {
    *drawn() = None;
    for entry in extensions::all_entries() {
        if entry.meta["menu"].is_array() {
            extensions::update(
                &entry.owner,
                &entry.slot,
                &entry.target,
                &entry.id,
                json!({ "menu": null, "submenu": null }),
            );
        }
    }
    Gpui::notify_current_view(app);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use std::sync::Mutex;

    use super::{MOST_ROWS, on_item, record_drawn, row_id, window_position};
    use crate::plugin_api::extensions;

    static DRAWN_TESTS: Mutex<()> = Mutex::new(());

    fn spotify_menu() -> serde_json::Value {
        json!([
            { "id": "vc-toggle-spotify-1", "label": "nobody", "checked": false },
            { "id": "vc-toggle-spotify-390884143749136386", "label": "prism", "checked": false },
        ])
    }

    fn draw(owner: &str) {
        let entry = extensions::all_entries()
            .into_iter()
            .find(|entry| entry.owner == owner)
            .unwrap();
        let rows = entry.meta["menu"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        record_drawn(&entry, rows);
    }

    fn menu_of(owner: &str) -> serde_json::Value {
        extensions::all_entries()
            .into_iter()
            .find(|entry| entry.owner == owner)
            .unwrap()
            .meta["menu"]
            .clone()
    }

    #[test]
    fn every_row_below_the_cap_has_a_place_named_by_its_position() {
        assert!((0..MOST_ROWS).all(|row| row_id(row).is_some()));
        assert_eq!(row_id(MOST_ROWS), None);
        assert_eq!(row_id(2), Some("button_menu\x1f2"));
    }

    #[test]
    fn a_window_menu_opens_upward_and_stays_inside_near_an_edge() {
        let size = [1000.0, 800.0];
        assert_eq!(window_position([100.0, 100.0], size, 76.0), [100.0, 100.0]);
        assert_eq!(window_position([100.0, 780.0], size, 76.0), [100.0, 704.0]);
        assert_eq!(window_position([990.0, 100.0], size, 76.0), [772.0, 100.0]);
    }

    #[test]
    fn a_click_goes_to_the_drawn_menu_while_another_entry_has_a_menu() {
        let _serial = DRAWN_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let (drawn, other) = ("nobody-drawn-menu", "nobody-other-menu");
        extensions::register(drawn, "user_area", "", "button", json!({ "menu": spotify_menu() })).unwrap();
        extensions::register(other, "chat_button", "", "button", json!({ "menu": spotify_menu() })).unwrap();
        draw(drawn);
        on_item(row_id(1).unwrap());
        let (drawn_menu, other_menu) = (menu_of(drawn), menu_of(other));
        extensions::clear_owner(drawn);
        extensions::clear_owner(other);
        assert_eq!(drawn_menu[0]["checked"], json!(false));
        assert_eq!(drawn_menu[1]["checked"], json!(true));
        assert_eq!(other_menu, spotify_menu());
    }

    #[test]
    fn user_area_submenus_stay_open_until_a_duration_is_chosen() {
        let _serial = DRAWN_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let owner = "activity-duration";
        let menu = json!([{"id":"pause","children":[{"id":"hour"}]}]);
        extensions::register(owner, "user_area", "", "activity", json!({"menu":menu})).unwrap();
        draw(owner);
        on_item(row_id(0).unwrap());
        let entry = extensions::all_entries()
            .into_iter()
            .find(|e| e.owner == owner)
            .unwrap();
        assert_eq!(entry.meta["submenu"], "pause");
        assert_eq!(entry.meta["menu"], menu);
        let mut rows = vec![None; MOST_ROWS];
        rows.push(Some("hour".into()));
        record_drawn(&entry, rows);
        let id = super::CHILD_ROWS
            .get(0, || format!("{}{MOST_ROWS}", super::ROW_PREFIX))
            .unwrap();
        on_item(id);
        assert!(menu_of(owner).is_null());
        extensions::clear_owner(owner);
    }

    #[test]
    fn gif_menu_uses_the_selected_tile_and_routes_submenus_to_the_parent_plugin() {
        use crate::api::gateway::{self, Verdict};
        use crate::plugin_api::context_menu::PATCH_EVENT;

        let _serial = DRAWN_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let handler = gateway::before(gateway::Owner::new(), PATCH_EVENT, |_, data| {
            let data: serde_json::Value = serde_json::from_str(data).unwrap();
            if data["navId"] != "gif-picker"
                || data["pickerOwner"] != "TestProvider"
                || data["gif"]["video"] != "https://example.org/b.mp4"
            {
                return Verdict::Pass;
            }
            Verdict::Replace(
                json!({"children":[[
                    {"owner":"TestCollections","id":"add","children":[{"type":"separator"},{"id":"album"}]},
                    {"owner":"TestEditor","id":"make-gif"}
                ]]})
                .to_string(),
            )
        });
        let entry = extensions::ExtensionEntry {
            slot: "gif_picker".into(),
            target: String::new(),
            id: "results".into(),
            owner: "TestProvider".into(),
            hidden: false,
            meta: json!({"items":[{"id":"a","src":"https://example.org/a.gif"},{"id":"b","video":"https://example.org/b.mp4"}]}),
        };
        let previous = super::gpui::LAST_PRESS.lock().unwrap().replace(([40.0, 80.0], 1, 2));
        assert!(!super::open_gif_menu(&entry, "missing"));
        assert!(!super::open_gif_menu(&entry, "a"));
        assert!(super::open_gif_menu(&entry, "b"));
        *super::gpui::LAST_PRESS.lock().unwrap() = previous;
        gateway::remove(handler);
        let rows = menu_of("");
        assert_eq!(rows[0]["children"], json!([{"id":"album","owner":"TestCollections"}]));
        assert_eq!(rows[1]["owner"], "TestEditor");
        draw("");
        on_item(row_id(1).unwrap());
        assert!(menu_of("").is_null());
        extensions::unregister("", "window_menu", "", super::GIF_MENU);
    }

    #[test]
    fn window_submenus_reject_stale_children_and_apply_the_drawn_choice() {
        let _serial = DRAWN_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let owner = "nested-role-menu";
        let menu = json!([{"id":"roles","children":[{"id":"writer","checked":false}]}]);
        extensions::register(owner, "window_menu", "", "role", json!({"menu":menu})).unwrap();
        draw(owner);
        on_item(row_id(0).unwrap());
        let entry = extensions::all_entries()
            .into_iter()
            .find(|e| e.owner == owner)
            .unwrap();
        assert_eq!(entry.meta["submenu"], "roles");
        let mut rows = vec![None; MOST_ROWS];
        rows.push(Some("writer".into()));
        record_drawn(&entry, rows);
        let id = super::CHILD_ROWS
            .get(0, || format!("{}{MOST_ROWS}", super::ROW_PREFIX))
            .unwrap();
        let reordered = json!([{"id":"roles","children":[{"id":"reader","checked":false}]}]);
        extensions::update(owner, "window_menu", "", "role", json!({"menu":reordered}));
        on_item(id);
        assert_eq!(menu_of(owner), reordered);
        extensions::update(owner, "window_menu", "", "role", json!({"menu":menu}));
        on_item(id);
        assert_eq!(menu_of(owner)[0]["children"][0]["checked"], true);
        extensions::clear_owner(owner);
    }

    #[test]
    fn a_click_after_the_items_reorder_is_refused() {
        let _serial = DRAWN_TESTS.lock().unwrap_or_else(|err| err.into_inner());
        let owner = "nobody-reordered-menu";
        extensions::register(owner, "user_area", "", "button", json!({ "menu": spotify_menu() })).unwrap();
        draw(owner);
        let reordered = json!([spotify_menu()[1], spotify_menu()[0]]);
        extensions::update(owner, "user_area", "", "button", json!({ "menu": reordered }));
        on_item(row_id(1).unwrap());
        let menu = menu_of(owner);
        extensions::clear_owner(owner);
        assert_eq!(menu, reordered);
    }
}
