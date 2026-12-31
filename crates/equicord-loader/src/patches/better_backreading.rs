use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::api::{datastore, settings_model, state};

const MAX_AGE: u64 = 90 * 24 * 60 * 60 * 1000;
const MAX_CHANNELS: usize = 1000;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Position {
    pub view: Option<u64>,
    pub read_through: u64,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn key(account: &str) -> Option<String> {
    id(account)?;
    Some(format!("BetterBackreading:positions:v1:{account}"))
}

fn id(value: &str) -> Option<u64> {
    if value.starts_with('0') || value.starts_with('+') {
        return None;
    }
    value.parse().ok()
}

fn parse(record: &Value, now: u64) -> Option<Position> {
    if record["updatedAt"].as_f64()? < now.saturating_sub(MAX_AGE) as f64 {
        return None;
    }
    let view = match record.get("view") {
        None if record.get("readThroughMessageId").is_none() => return None,
        None | Some(Value::Null) => None,
        Some(view) => {
            view["offset"].as_f64()?;
            Some(id(view["messageId"].as_str()?)?)
        }
    };
    let read_through = match record.get("readThroughMessageId") {
        None => 0,
        Some(value) => id(value.as_str()?)?,
    };
    Some(Position { view, read_through })
}

pub(crate) fn position(channel: u64, now: u64) -> Position {
    let Some(key) = state::current_user_id().as_deref().and_then(key) else {
        return Position::default();
    };
    datastore::read_store(None, |store| {
        let saved = store.get(&key)?;
        if saved["version"] != 1 {
            return None;
        }
        parse(saved["channels"].get(channel.to_string())?, now)
    })
    .unwrap_or_default()
}

fn prune(channels: &mut Map<String, Value>, now: u64) -> bool {
    let previous = channels.len();
    let mut clamped = false;
    channels.retain(|channel, record| {
        if id(channel).is_none() || parse(record, now).is_none() {
            return false;
        }
        if record["updatedAt"]
            .as_f64()
            .is_some_and(|timestamp| timestamp > now as f64)
        {
            record["updatedAt"] = json!(now);
            clamped = true;
        }
        true
    });
    if channels.len() <= MAX_CHANNELS {
        return clamped || previous != channels.len();
    }
    let mut recent: Vec<_> = channels
        .iter()
        .filter_map(|(channel, record)| Some((channel.clone(), record["updatedAt"].as_f64()?)))
        .collect();
    recent.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (channel, _) in &recent[MAX_CHANNELS..] {
        channels.remove(channel);
    }
    true
}

pub(crate) fn ingest(event: &str, data: &Value) {
    if !settings_model::get_or("plugins.BetterBackreading.enabled", false) {
        return;
    }
    enum Change<'a> {
        Load,
        Manual(&'a str),
        Ack(&'a str, u64),
        Delete(&'a str),
    }
    let change = match event {
        "READY" => Change::Load,
        "MESSAGE_ACK" => {
            if data["ack_type"]
                .as_u64()
                .or_else(|| data["read_state_type"].as_u64())
                .unwrap_or(0)
                != 0
            {
                return;
            }
            let Some(channel) = data["channel_id"].as_str().filter(|c| id(c).is_some()) else {
                return;
            };
            let Some(message) = data["message_id"].as_str().and_then(id) else {
                return;
            };
            if data["manual"] == true {
                Change::Manual(channel)
            } else {
                Change::Ack(channel, message)
            }
        }
        "CHANNEL_DELETE" | "THREAD_DELETE" => {
            let Some(channel) = data["id"].as_str().filter(|c| id(c).is_some()) else {
                return;
            };
            Change::Delete(channel)
        }
        _ => return,
    };
    let key = if matches!(change, Change::Load) {
        data["user"]["id"].as_str().and_then(key)
    } else {
        state::current_user_id().as_deref().and_then(key)
    };
    let Some(key) = key else { return };
    let now = now();
    let result = datastore::mutate_store(None, |store| {
        let saved = if matches!(change, Change::Manual(_)) {
            store
                .entry(key.clone())
                .or_insert_with(|| json!({"version":1,"channels":{}}))
        } else if let Some(saved) = store.get_mut(&key) {
            saved
        } else {
            return (false, ());
        };
        if saved["version"] != 1 {
            return (false, ());
        }
        let Some(channels) = saved["channels"].as_object_mut() else {
            return (false, ());
        };
        match change {
            Change::Load => {
                if !prune(channels, now) && !channels.is_empty() {
                    return (false, ());
                }
            }
            Change::Manual(channel) => {
                channels.insert(
                    channel.to_owned(),
                    json!({"readThroughMessageId":data["message_id"], "updatedAt":now}),
                );
                prune(channels, now);
            }
            Change::Ack(channel, message) => {
                let Some(record) = channels.get_mut(channel) else {
                    return (false, ());
                };
                let Some(position) = parse(record, now) else {
                    return (false, ());
                };
                if position.read_through == 0 || message < position.read_through {
                    return (false, ());
                }
                if position.view.is_some()
                    && let Some(record) = record.as_object_mut()
                {
                    record.remove("readThroughMessageId");
                } else {
                    channels.remove(channel);
                }
            }
            Change::Delete(channel) => {
                if channels.remove(channel).is_none() {
                    return (false, ());
                }
            }
        }
        if channels.is_empty() {
            store.remove(&key);
        }
        (true, ())
    });
    if let Err(err) = result {
        crate::log(&format!("BetterBackreading: {err}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_electron_positions_and_expires_them_after_ninety_days() {
        let mut record = json!({"view":{"messageId":"38","offset":-1.5}, "readThroughMessageId":"42", "updatedAt":100});
        assert_eq!(
            parse(&record, MAX_AGE + 100),
            Some(Position {
                view: Some(38),
                read_through: 42
            })
        );
        assert_eq!(parse(&record, MAX_AGE + 101), None);
        for bad in ["0", "01", "+1", "18446744073709551616", "3.5"] {
            record["view"]["messageId"] = json!(bad);
            assert_eq!(parse(&record, 100), None);
        }
        record["view"] = json!({"messageId":"33","offset":"0"});
        assert_eq!(parse(&record, 100), None);
        record["view"] = Value::Null;
        assert_eq!(
            parse(&record, 100),
            Some(Position {
                view: None,
                read_through: 42
            })
        );
        record["readThroughMessageId"] = json!(42);
        assert_eq!(parse(&record, 100), None);
    }

    #[test]
    fn keeps_the_newest_thousand_valid_channels() {
        let mut channels = Map::new();
        for channel in 1..=1002 {
            channels.insert(channel.to_string(), json!({"view":null,"updatedAt":channel}));
        }
        channels.insert("invalid".into(), json!({"view":null,"updatedAt":1000}));
        channels.insert("1003".into(), json!({"updatedAt":1001}));
        prune(&mut channels, 1001);
        assert_eq!(channels.len(), 1000);
        assert!(!channels.contains_key("1"));
        assert!(!channels.contains_key("2"));
        assert!(channels.contains_key("3"));
        assert_eq!(channels["1002"]["updatedAt"], 1001);
    }
}
