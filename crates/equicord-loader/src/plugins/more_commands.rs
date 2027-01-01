use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::RwLock;

use serde_json::Value;

use crate::api::{ARC_TAG, SharedString};

struct Labels {
    replacements: Vec<(String, String)>,
    endings: Vec<String>,
}

static LABELS: RwLock<Option<Labels>> = RwLock::new(None);

pub(crate) fn set_labels(args: &Value) -> Result<Value, String> {
    let config = &args[0];
    let labels = if config.is_null() {
        None
    } else {
        let replacements: Vec<(String, String)> =
            serde_json::from_value(config["replacements"].clone()).map_err(|e| e.to_string())?;
        let endings: Vec<String> = serde_json::from_value(config["endings"].clone()).map_err(|e| e.to_string())?;
        if endings.is_empty()
            || endings.len() > 64
            || replacements.len() > 32
            || endings.iter().any(|s| s.len() > 64)
            || replacements
                .iter()
                .any(|(from, to)| from.is_empty() || from.len() > 32 || to.len() > 32)
        {
            return Err("Invalid label replacements or endings".into());
        }
        Some(Labels { replacements, endings })
    };
    *LABELS.write().map_err(|_| "Label settings unavailable")? = labels;
    Ok(Value::Null)
}

impl Labels {
    fn render(&self, text: &str) -> String {
        let mut result = String::with_capacity(text.len() + 16);
        for part in text.split_inclusive(char::is_whitespace) {
            let word = part.trim_end();
            if word.starts_with("https://") || word.as_bytes().windows(2).all(|pair| pair[0] == pair[1]) {
                result.push_str(part);
                continue;
            }
            let start = result.len();
            let mut replaced = false;
            let boundary = |c: char| !c.is_ascii_alphanumeric() && c != '_';
            for token in word.split_inclusive(boundary) {
                let key = token.trim_end_matches(boundary);
                if let Some((_, to)) = self
                    .replacements
                    .iter()
                    .find(|(from, _)| key.eq_ignore_ascii_case(from))
                {
                    result.push_str(to);
                    result.push_str(&token[key.len()..]);
                    replaced = true;
                } else {
                    result.push_str(token);
                }
            }
            if !replaced {
                result.truncate(start);
                let mut chars = word.chars().peekable();
                while let Some(c) = chars.next() {
                    match c {
                        'n' if matches!(chars.peek(), Some('a' | 'e' | 'o')) => result.push_str("ny"),
                        'l' | 'r' => result.push('w'),
                        _ => result.push(c),
                    }
                }
            }
            result.push_str(&part[word.len()..]);
        }
        let mut hash = DefaultHasher::new();
        text.hash(&mut hash);
        result.push(' ');
        result.push_str(&self.endings[hash.finish() as usize % self.endings.len()]);
        result
    }
}

pub(crate) unsafe fn label(text: *const u8) -> Option<SharedString> {
    let rendered = {
        let labels = LABELS.try_read().ok()?;
        let labels = labels.as_ref()?;
        let bytes = unsafe { SharedString::bytes_at(text, 4096) }.ok()?;
        let original = std::str::from_utf8(bytes).ok()?;
        if original.is_empty() {
            return None;
        }
        labels.render(original)
    };
    let replacement = SharedString::try_owned(&rendered)?;
    // SAFETY: div_child_text consumes its SharedString. The replacement takes its place, leaving this owner to us.
    unsafe {
        if text.read() == ARC_TAG {
            let [arc, len] = text.add(8).cast::<[usize; 2]>().read_unaligned();
            SharedString::release([usize::from(ARC_TAG), arc, len]);
        }
    }
    Some(replacement)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_preserve_urls_boundaries_and_spacing() {
        let labels = Labels {
            replacements: vec![("hello".into(), "hewwo".into()), ("small".into(), "smol".into())],
            endings: vec!["OwO".into()],
        };
        assert_eq!(
            labels.render("HELLO,small!  no\nreal\thttps://hello/real lll"),
            "hewwo,smol!  nyo\nweaw\thttps://hello/real lll OwO"
        );
        assert_eq!(
            labels.render("hello_cat 2small small-rock café!"),
            "hewwo_cat 2smaww smol-rock café! OwO"
        );
    }

    #[test]
    fn label_replacement_releases_only_the_moved_owner() {
        let _lock = crate::api::settings_model::tests::LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut arc = [2usize, 1, usize::from_le_bytes(*b"real    ")];
        let original = [usize::from(ARC_TAG), arc.as_mut_ptr() as usize, 4];
        let text = original.as_ptr().cast();
        set_labels(&json!([{"replacements":[],"endings":["UwU"]}])).unwrap();
        let result = unsafe { label(text) }.unwrap();
        assert_eq!(
            unsafe { SharedString::bytes_at((&raw const result).cast(), 32) }.unwrap(),
            b"weaw UwU"
        );
        assert_eq!(arc[0], 1);
        set_labels(&json!([null])).unwrap();
        assert!(unsafe { label(text) }.is_none());
        assert_eq!(arc[0], 1);
    }
}
