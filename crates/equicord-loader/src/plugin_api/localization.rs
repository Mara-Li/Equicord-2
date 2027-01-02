//! Read labels from the running client's locale assets. Never persist translated strings.
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::utils::image::Image;
use serde_json::Value;

type Directory = HashMap<String, (usize, usize)>;

pub(super) const ACCOUNT_LABELS: [&str; 7] = [
    "Switch Accounts",
    "Add custom status",
    "Edit custom status",
    "Online",
    "Idle",
    "Do Not Disturb",
    "Invisible",
];

// Locate the same path/index directory used by the native asset loader. Different
// assets can share a payload, so follow the stored index rather than the row number.
fn directory(image: &Image) -> Option<Directory> {
    let first = b"activities/activities_tile_refresh.svg";
    for path in image.find(first) {
        let mut record = path.to_le_bytes().to_vec();
        record.extend(first.len().to_le_bytes());
        record.extend(0usize.to_le_bytes());
        for names in image.find(&record) {
            for bundle in image.find(&names.to_le_bytes()) {
                if let Some(dir) = read_directory(image, bundle) {
                    return Some(dir);
                }
            }
        }
    }
    None
}

fn read_directory(image: &Image, bundle: usize) -> Option<Directory> {
    let header = image.read(bundle, 64)?;
    let field = |i: usize| usize::from_le_bytes(header[i..i + 8].try_into().unwrap());
    let (count, files) = (field(8), field(24));
    if !(1..=65536).contains(&count) || !(1..=count).contains(&files) {
        return None;
    }
    let names = image.read(field(0), count * 24)?;
    let records = image.read(field(16), files * 16)?;
    let data = field(48);
    image.read(data, field(56))?;
    let mut dir = HashMap::new();
    for row in names.as_chunks::<24>().0 {
        let word = |i: usize| usize::from_le_bytes(row[i..i + 8].try_into().unwrap());
        let path = std::str::from_utf8(image.read(word(0), word(8))?).ok()?;
        let Some(key) = path.strip_prefix("locales/").and_then(|p| p.strip_suffix(".slots")) else {
            continue;
        };
        let index = word(16);
        if index >= files {
            return None;
        }
        let file = &records[index * 16..][..16];
        let number = |i: usize| u32::from_le_bytes(file[i..i + 4].try_into().unwrap()) as usize;
        let (start, end, size, compression) = (number(0), number(4), number(8), number(12));
        if compression == 0 && end <= field(56) && end.checked_sub(start) == Some(size) {
            dir.insert(key.to_owned(), (data.checked_add(start)?, size));
        }
    }
    dir.contains_key("common/en-GB").then_some(dir)
}

fn lookup(image: &Image, dir: &Directory, locale: &str, request: &Value) -> Value {
    let mut result = serde_json::Map::new();
    for (domain, keys) in request.as_object().into_iter().flatten() {
        let read = |language: &str| {
            let &(addr, len) = dir.get(&format!("{domain}/{language}"))?;
            std::str::from_utf8(image.read(addr, len)?).ok()
        };
        let (Some(source), Some(target), Some(keys)) = (read("en-GB"), read(locale), keys.as_array()) else {
            continue;
        };
        let wanted: std::collections::HashSet<_> = keys.iter().filter_map(Value::as_str).collect();
        for (key, translated) in labels(source, target, &wanted) {
            result
                .entry(key)
                .or_insert_with(|| Value::String(translated.to_owned()));
        }
    }
    Value::Object(result)
}

fn placeholders(mut text: &str) -> Option<Vec<&str>> {
    let mut fields = Vec::new();
    while let Some(index) = text.find(['{', '}', '$']) {
        text = &text[index..];
        let (name, end) = if let Some(field) = text.strip_prefix('{') {
            (field, '}')
        } else if let Some(field) = text.strip_prefix("$[](") {
            (field, ')')
        } else if text.starts_with('$') {
            text = &text[1..];
            continue;
        } else {
            return None;
        };
        let (field, rest) = name.split_once(end)?;
        let id = field.strip_suffix(", number").unwrap_or(field);
        if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return None;
        }
        fields.push(&text[..text.len() - rest.len()]);
        text = rest;
    }
    fields.sort_unstable();
    Some(fields)
}

fn labels<'a>(source: &'a str, target: &'a str, wanted: &std::collections::HashSet<&str>) -> Vec<(&'a str, &'a str)> {
    if source.matches('\0').count() != target.matches('\0').count() {
        return Vec::new();
    }
    source
        .split('\0')
        .zip(target.split('\0'))
        .filter(|(key, text)| wanted.contains(key) && !text.is_empty())
        .filter(|(key, text)| placeholders(key).is_some_and(|fields| placeholders(text) == Some(fields)))
        .collect()
}

pub(crate) fn native_labels(request: &Value) -> Value {
    static DIR: OnceLock<Option<Directory>> = OnceLock::new();
    let locale = super::user_settings::get_setting("localization", "locale");
    let Some(locale) = locale.as_str().filter(|&value| value != "en-US") else {
        return Value::Null;
    };
    let Some(image) = Image::host() else { return Value::Null };
    let Some(dir) = DIR.get_or_init(|| directory(&image)) else {
        return Value::Null;
    };
    lookup(&image, dir, locale, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_require_the_same_placeholders() {
        let source = "{username} has $[](countdown) left";
        let wanted = [source, "Save", "{days, number}d"].into_iter().collect();
        let target = "$[](countdown) for {username}";
        assert_eq!(labels(source, target, &wanted), [(source, target)]);
        assert_eq!(labels("Save", "Speichern", &wanted), [("Save", "Speichern")]);
        for text in [
            "{username}",
            "$[](timer) for {username}",
            "$[](countdown) {username} {username}",
            "$[](countdown) {username",
            "$[](countdown) {username, plural, one {#} other {#}}",
        ] {
            assert!(labels(source, text, &wanted).is_empty(), "{text}");
        }
        assert!(labels("Save", "{count}", &wanted).is_empty());
        assert!(labels("Save\0Cancel", "Speichern", &wanted).is_empty());
    }

    #[test]
    fn account_menu_labels_are_distinct_in_each_locale() {
        let request = serde_json::json!({"common": ACCOUNT_LABELS});
        for fixture in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(fixture) else {
                continue;
            };
            let dir = directory(&image).unwrap_or_else(|| panic!("{fixture}"));
            for language in dir.keys().filter_map(|path| path.strip_prefix("common/")) {
                let labels = lookup(&image, &dir, language, &request);
                let distinct: std::collections::HashSet<_> = labels.as_object().unwrap().values().collect();
                assert_eq!(distinct.len(), ACCOUNT_LABELS.len(), "{fixture} {language} {labels}");
            }
        }
    }

    #[test]
    fn reads_typing_labels_from_locale_assets() {
        let request = serde_json::json!({"chat": [
            "**{a}** is typing...", "**{a}** and **{b}** are typing...",
            "**{a}**, **{b}** and **{c}** are typing...", "**Several people** are typing..."
        ]});
        for fixture in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(fixture) else {
                continue;
            };
            let dir = directory(&image).unwrap_or_else(|| panic!("{fixture}"));
            assert!(dir.contains_key("chat/en-GB"));
            for language in dir.keys().filter_map(|path| path.strip_prefix("chat/")) {
                let labels = lookup(&image, &dir, language, &request);
                assert_eq!(labels.as_object().unwrap().len(), 4, "{fixture} {language} {labels}");
            }
        }
    }

    #[test]
    fn reads_timeout_labels_from_locale_assets() {
        let tooltip = "{username} has $[](countdown) remaining in time-out.";
        let request = serde_json::json!({
            "nav": [tooltip],
            "common": ["{days, number}d", "{hours, number}h", "{minutes, number}m", "{seconds, number}s"]
        });
        for fixture in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(fixture) else {
                continue;
            };
            let dir = directory(&image).unwrap_or_else(|| panic!("{fixture}"));
            for language in ["de", "fr", "ja"] {
                let labels = lookup(&image, &dir, language, &request);
                assert_eq!(labels.as_object().unwrap().len(), 5, "{fixture} {language} {labels}");
                assert_ne!(labels[tooltip], tooltip);
            }
        }
    }
}
