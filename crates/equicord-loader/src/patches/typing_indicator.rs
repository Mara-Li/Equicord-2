use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use serde_json::Value;

use crate::components::gpui::{Div, Gpui, animation_frame};
use crate::plugin_api::surface_classes::{PREVENT_DEFAULT, STOP_PROPAGATION};
use crate::plugin_api::typing_tweaks;

static CHANNELS: RwLock<Option<BTreeMap<u64, Arc<Indicator>>>> = RwLock::new(None);

#[derive(Debug, PartialEq)]
pub(super) struct Indicator {
    tooltip: String,
    dots: bool,
    avatars: Vec<(u64, String, String)>,
}

pub(super) fn for_channel(id: u64) -> Option<Arc<Indicator>> {
    CHANNELS.read().ok()?.as_ref()?.get(&id).cloned()
}

pub(super) fn update(args: &Value) -> Result<Value, String> {
    let mut next = BTreeMap::new();
    for (channel, row) in args[0].as_object().into_iter().flatten() {
        let (Ok(id), Some(tooltip)) = (channel.parse::<u64>(), row["tooltip"].as_str()) else {
            continue;
        };
        let dots = row["dots"] == true;
        let avatars: Vec<_> = row["avatars"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|user| {
                let id = user["id"].as_str()?.parse::<u64>().ok()?;
                let name = user["name"].as_str()?;
                let url = user["url"]
                    .as_str()
                    .filter(|url| url.starts_with("https://cdn.discordapp.com/"))?;
                Some((id, name.to_owned(), url.to_owned()))
            })
            .take(3)
            .collect();
        if !dots && avatars.is_empty() {
            continue;
        }
        next.insert(
            id,
            Arc::new(Indicator {
                tooltip: tooltip.to_owned(),
                dots,
                avatars,
            }),
        );
    }
    let next = args[0].is_object().then_some(next);
    let mut channels = CHANNELS.write().unwrap_or_else(|e| e.into_inner());
    if *channels != next {
        *channels = next;
        drop(channels);
        super::channel_badges::redraw();
    }
    Ok(Value::Null)
}

fn dot_opacities(elapsed: Option<u128>) -> [f32; 3] {
    let Some(ms) = elapsed else { return [1.0; 3] };
    std::array::from_fn(|index| {
        let phase = (ms % 1200 + 1200 - index as u128 * 150) % 1200;
        1.0 - 0.65 * (phase as f32 / 300.0 - 1.0).abs().min(1.0)
    })
}

impl Indicator {
    pub(super) fn render(&self, g: &Gpui, channel: u64) -> Div {
        let mut row = g.style(g.flex(g.div()), |style| {
            style.put(style.layout.align_items, 4u8);
            style.px::<1>(style.layout.size + 8, 20.0);
            style.flex_shrink(0.0);
        });
        for (index, (user, name, url)) in self.avatars.iter().enumerate() {
            let avatar = typing_tweaks::avatar(g, *user, name, Some(url));
            let avatar = g.style(avatar, |style| {
                if index > 0
                    && let Some(margin) = style.layout.margin
                {
                    style.px::<1>(margin + 24, -4.0);
                }
                style.put(style.layout.mouse_cursor, 5u8);
            });
            let avatar = g.attach_row_click(avatar, [*user, channel], |[user, channel], bounds, window, app| {
                if for_channel(channel).is_some_and(|row| row.avatars.iter().any(|entry| entry.0 == user))
                    && let Some(guild) = crate::api::state::channel_guild_id(channel)
                    && super::account_panel_server_profile::open_server_profile(app, window, guild, user, bounds)
                {
                    PREVENT_DEFAULT | STOP_PROPAGATION
                } else {
                    0
                }
            });
            row = g.child(row, avatar);
        }
        if self.dots {
            static START: OnceLock<Instant> = OnceLock::new();
            let elapsed = animation_frame().map(|now| now.duration_since(*START.get_or_init(|| now)).as_millis());
            let mut dots = g.style(g.flex(g.div()), |style| {
                style.put(style.layout.align_items, 4u8);
                style.px::<2>(style.layout.gap, 2.0);
                style.px::<1>(style.layout.size + 8, 16.0);
                if !self.avatars.is_empty() {
                    style.px::<1>(style.layout.padding + 24, 6.0);
                }
            });
            let color = g.theme_color("text-default").unwrap_or([0.0, 0.0, 0.8, 1.0]);
            for opacity in dot_opacities(elapsed) {
                let dot = g.style(g.div(), |style| {
                    style.px::<2>(style.layout.size, 6.0);
                    style.px::<4>(style.layout.corner_radii, 3.0);
                    let mut fill = color;
                    fill[3] *= opacity;
                    style.background(fill);
                });
                dots = g.child(dots, dot);
            }
            row = g.child(row, dots);
        }
        g.with_tooltip(row, "channel-typing", &self.tooltip)
    }
}

#[test]
fn typing_indicator_dots_pulse_in_order_unless_motion_is_reduced() {
    assert_eq!(dot_opacities(None), [1.0; 3]);
    for (index, ms) in [300, 450, 600].into_iter().enumerate() {
        let dots = dot_opacities(Some(ms));
        assert_eq!(dots[index], 1.0);
        assert!(dots[(index + 1) % 3] < 1.0);
        assert_eq!(dots, dot_opacities(Some(ms + 1200)));
    }
}

#[test]
fn typing_indicator_replaces_rows_and_limits_avatars() {
    use serde_json::json;
    let users: Vec<_> = (1..=4)
        .map(|id| {
            json!({
                "id":id.to_string(),"name":"user","url":"https://cdn.discordapp.com/embed/avatars/0.png"
            })
        })
        .collect();
    update(&json!([{
        "11":{"avatars":users,"dots":false,"tooltip":"Several people are typing..."},
        "12":{"avatars":[],"dots":true,"tooltip":"B is typing..."},
        "13":{"avatars":[{"id":"4","name":"B","url":"https://example.org/"}],"dots":false,"tooltip":"B"}
    }]))
    .unwrap();
    let row = for_channel(11).unwrap();
    assert_eq!(row.avatars.len(), 3);
    assert_eq!(row.avatars[2].0, 3);
    assert!(!row.dots);
    assert!(for_channel(12).unwrap().dots);
    assert!(for_channel(13).is_none());
    update(&json!([{}])).unwrap();
    assert!(for_channel(11).is_none());
    assert!(for_channel(12).is_none());
    update(&json!([null])).unwrap();
    assert!(CHANNELS.read().unwrap().is_none());
}
