use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::RwLock;

use serde_json::Value;

use crate::api::{settings_model, state};
use crate::components::artwork;

static AVATARS: RwLock<Option<HashMap<u64, String>>> = RwLock::new(None);

pub(crate) fn set(args: &Value) -> Result<Value, String> {
    let next: Option<HashMap<u64, String>> = match &args[0] {
        Value::Null => None,
        Value::Object(entries) => Some(
            entries
                .iter()
                .filter_map(|(id, url)| {
                    let id = id.parse().ok()?;
                    let url = url.as_str()?;
                    if url.starts_with("https://") {
                        return Some((id, url.to_owned()));
                    }
                    let (prefix, data) = url.split_once(',')?;
                    let (format, ext) = match prefix {
                        "data:image/png;base64" => (image::ImageFormat::Png, "png"),
                        "data:image/jpeg;base64" => (image::ImageFormat::Jpeg, "jpg"),
                        _ => return None,
                    };
                    if data.len() > 4 * 1024 * 1024 {
                        return None;
                    }
                    let bytes = crate::bridge::b64_decode(data);
                    let reader = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format);
                    if !matches!(reader.into_dimensions(), Ok((1..=4096, 1..=4096))) {
                        return None;
                    }
                    let mut hash = DefaultHasher::new();
                    bytes.hash(&mut hash);
                    let path = format!("equicord/userpfp/{id}-{}.{ext}", hash.finish());
                    artwork::add(path.clone(), bytes);
                    Some((id, path))
                })
                .collect(),
        ),
        _ => return Err("Expected a map of user IDs to avatar URLs or null".into()),
    };
    let mut avatars = AVATARS.write().unwrap_or_else(|err| err.into_inner());
    if let Some(previous) = avatars.take() {
        for (id, path) in previous {
            if path.starts_with("equicord/userpfp/") && next.as_ref().and_then(|map| map.get(&id)) != Some(&path) {
                artwork::remove(&path);
            }
        }
    }
    *avatars = next;
    drop(avatars);
    crate::components::gpui::redraw_workspace();
    Ok(Value::Bool(true))
}

pub(crate) fn asset(url: &str) -> Option<&str> {
    if (url.starts_with("equicord/editusers/") || url.starts_with("equicord/modal/")) && url.ends_with(".webp") {
        return artwork::has_runtime(url).then_some(url);
    }
    if url.starts_with("equicord/userpfp/") {
        return Some(url);
    }
    url.starts_with("https://")
        .then(|| super::notifications::loaded_image(url))?
        .map(|(path, _)| path)
}

pub(crate) fn source(user: u64, original: Option<&str>) -> Option<String> {
    let server = original.is_some_and(|src| src.contains("/guilds/"));
    if let Some(images) = crate::patches::decor::edited_images(user)
        && images.avatar.is_some()
    {
        return if server && images.prefer_server {
            None
        } else {
            images.avatar
        };
    }
    let url = AVATARS
        .read()
        .unwrap_or_else(|err| err.into_inner())
        .as_ref()?
        .get(&user)?
        .clone();
    if !settings_model::get_or("plugins.UserPFP.enabled", false) {
        return None;
    }
    if server && !settings_model::get_or("plugins.UserPFP.overrideServerAvatars", true) {
        return None;
    }
    if settings_model::get_or("plugins.UserPFP.preferNitro", true)
        && (original.is_some_and(|src| src.contains("/a_"))
            || state::query("user", &user.to_string(), "")["avatar"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("a_")))
    {
        return None;
    }
    Some(url)
}
