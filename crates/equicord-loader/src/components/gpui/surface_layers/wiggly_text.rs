use std::ops::Range;
use std::sync::OnceLock;
use std::time::Instant;

use super::super::{
    Div, Gpui, SharedString, render_with_app, surface_animation, surface_refs, surface_transition::Curve,
};
use crate::api::settings_model;

pub(crate) struct Wiggle {
    text: String,
    spans: Vec<Span>,
}

struct Span {
    range: Range<usize>,
    motion: Motion,
}

enum Motion {
    Horizontal,
    Vertical,
    Circle,
}

impl Wiggle {
    pub(crate) fn parse(mut content: &str) -> Option<Self> {
        if content.len() > 16_000 || !content.contains('~') {
            return None;
        }
        let mut text = String::with_capacity(content.len());
        let mut spans = Vec::new();
        let mut remaining = 128usize;
        while let Some((prefix, rest)) = content.split_once('~') {
            let (at, opener) = prefix.char_indices().next_back()?;
            let (end, motion) = match opener {
                '<' => ("~>", Motion::Horizontal),
                '^' => ("~^", Motion::Vertical),
                ')' => ("~(", Motion::Circle),
                _ => return None,
            };
            let (body, tail) = rest.split_once(end)?;
            if body.is_empty() || tail.starts_with('_') {
                return None;
            }
            remaining = remaining.checked_sub(body.chars().count())?;
            text.push_str(&prefix[..at]);
            let start = text.len();
            text.push_str(body);
            spans.push(Span {
                range: start..text.len(),
                motion,
            });
            content = tail;
        }
        text.push_str(content);
        let first = text.trim_start();
        if first.starts_with("- ")
            || first.trim_start_matches(|c: char| c.is_ascii_digit()).starts_with(". ")
            || !text.chars().all(|c| c.is_alphanumeric() || " !?.,'-()".contains(c))
        {
            return None;
        }
        Some(Self { text, spans })
    }

    pub(crate) fn example(self, g: &Gpui) -> Div {
        let app = super::super::modal::render_app() as usize;
        let window = super::super::modal::RENDER_WINDOW.load(std::sync::atomic::Ordering::Relaxed);
        let animate = app != 0 && app == super::super::IMAGE_APP.get()
            && settings_model::get_or("plugins.WigglyText.enabled", false)
            // SAFETY: the settings render supplies both handles for this App on the render thread.
            && unsafe { !surface_animation::reduce_motion(app) && surface_animation::request_frame(window) };
        let line = g.style(g.flex(g.div()), |style| style.px::<1>(style.layout.font_size, 13.0));
        self.line(g, line, animate)
    }

    fn line(self, g: &Gpui, mut line: Div, animate: bool) -> Div {
        static START: OnceLock<Instant> = OnceLock::new();
        if !animate {
            return g.text_child(line, SharedString::owned(&self.text));
        }
        let intensity = settings_model::value("plugins.WigglyText.intensity")
            .and_then(|value| value.as_f64())
            .unwrap_or(4.0)
            .clamp(1.0, 10.0) as f32;
        let millis = START.get_or_init(Instant::now).elapsed().as_millis() as u64;
        let mut cursor = 0;
        for span in self.spans {
            if cursor < span.range.start {
                line = g.text_child(line, SharedString::owned(&self.text[cursor..span.range.start]));
            }
            cursor = span.range.end;
            let mut index = 0;
            for ch in self.text[span.range].chars() {
                let (x, y) = span.motion.offset(index, millis, intensity);
                index += ch.len_utf16();
                let glyph = g.style(g.div(), |style| {
                    style.px::<1>(style.layout.inset, y);
                    style.px::<1>(style.layout.inset + 24, x);
                });
                let text = if ch == ' ' { '\u{a0}' } else { ch };
                line = g.child(line, g.text_child(glyph, SharedString::owned(&text.to_string())));
            }
        }
        if cursor < self.text.len() {
            line = g.text_child(line, SharedString::owned(&self.text[cursor..]));
        }
        line
    }
}

impl Motion {
    fn offset(&self, index: usize, millis: u64, intensity: f32) -> (f32, f32) {
        let delay = (index as u64 * 25) % 1200;
        let Some(elapsed) = millis.checked_sub(delay) else {
            return (0.0, 0.0);
        };
        let phase = (elapsed % 1200) as f32;
        let half = phase.min(1200.0 - phase);
        let x = || (2.0 * Curve::EASE_IN_OUT.sample(half / 600.0) - 1.0) * intensity;
        let y = || {
            Curve::EASE_OUT.sample(half.min(600.0 - half) / 300.0) * if phase < 600.0 { -intensity } else { intensity }
        };
        match self {
            Self::Horizontal => (x(), 0.0),
            Self::Vertical => (0.0, y()),
            Self::Circle => (x(), y()),
        }
    }
}

pub(crate) use super::super::surface_refs::register_wiggle as remember;

pub(crate) unsafe fn render(div: *mut Div, window: usize, app: usize, id: u64) {
    let Some(wiggle) = surface_refs::take_wiggle(id) else {
        return;
    };
    let Some(&field) = super::CHILDREN.get() else { return };
    // SAFETY: div_layout owns this Div before child layout and CHILDREN verified its field.
    let Some(list) = (unsafe { super::children(div, field) }) else {
        return;
    };
    if list.count != 1 || !super::super::is_ready() || app == 0 {
        return;
    }
    // SAFETY: div_layout borrows the live App and Window on the render thread.
    let animate = unsafe { !surface_animation::reduce_motion(app) && surface_animation::request_frame(window) };
    render_with_app(app as *mut _, || {
        let g = Gpui;
        let line = g.style(g.flex(g.div()), |style| {
            style.put(style.layout.flex_wrap, 1u8);
            style.width(1.0);
        });
        let line = wiggle.line(&g, line, animate);
        // SAFETY: the sole initialized child moves into a hidden wrapper so GPUI retains ownership.
        unsafe {
            super::hide_child(&mut *list.elements);
            div.write(g.child(div.read(), line));
        }
    });
}

#[test]
fn wiggly_text_leaves_markdown_and_malformed_spans_to_phoenix() {
    for raw in [
        "ordinary text",
        "<~~>",
        "<~abc~^",
        "<~abc~>_",
        "first <~yes~> ^~no~> last",
        "x ^~a~^_",
        "1. <~list~>",
        "- <~list~>",
        "||<~secret~>||",
        "<~a~> https://example.org",
        "<~a~>\n^~b~^",
        "<~||secret||~>",
        ")~**bold**~(",
        "<~a ^~inner~^~>",
    ] {
        assert!(Wiggle::parse(raw).is_none(), "{raw}");
    }
    assert!(Wiggle::parse(&format!("<~{}~>^~b~^", "a".repeat(128))).is_none());
    assert!(Wiggle::parse(&format!("words <~{}~>", "a".repeat(128))).is_some());
}

#[test]
fn wiggly_text_keeps_the_plain_text_between_independent_spans() {
    let wave = Wiggle::parse("Été <~左~><~右~> and ^~ ~^ )~round~(!").unwrap();
    assert_eq!(wave.text, "Été 左右 and   round!");
    assert_eq!(wave.spans.len(), 4);
    for (span, body) in wave.spans.iter().zip(["左", "右", " ", "round"]) {
        assert_eq!(&wave.text[span.range.clone()], body);
    }
    assert_eq!(wave.spans[1].motion.offset(0, 0, 4.0), (-4.0, 0.0));
    assert_eq!(wave.spans[2].motion.offset(0, 300, 4.0), (0.0, -4.0));
}

#[test]
fn wiggly_text_staggers_each_character_and_uses_css_easing() {
    for (raw, x, y) in [("<~a b~>", -4.0, 0.0), ("^~a b~^", 0.0, -4.0), (")~a b~(", -4.0, -4.0)] {
        let message = Wiggle::parse(raw).unwrap();
        assert_eq!(message.text, "a b");
        let wave = &message.spans[0].motion;
        assert_eq!(wave.offset(0, 0, 4.0).0, x);
        assert_eq!(wave.offset(0, 300, 4.0).1, y);
        assert_eq!(wave.offset(1, 24, 4.0), (0.0, 0.0));
        assert_eq!(wave.offset(1, 25, 4.0).0, x);
        assert_eq!(wave.offset(1, 925, 4.0).1, -y);
        assert_eq!(wave.offset(48, 1200, 4.0).0, x);
    }
    let (x, y) = Motion::Circle.offset(0, 150, 1.0);
    assert!((x + 0.7417).abs() < 0.001);
    assert!((y + 0.6846).abs() < 0.001);
    assert_eq!(Motion::Circle.offset(0, 450, 1.0).1, y);
    assert_eq!(Motion::Circle.offset(0, 1050, 1.0), (x, -y));
}

#[test]
fn wiggly_text_only_replaces_the_matching_row_in_the_same_frame() {
    let _lock = settings_model::tests::LOCK
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let key = "plugins.WigglyText.enabled";
    let previous = settings_model::value(key);
    settings_model::set(key, false);
    surface_refs::draw(1, false, false, || {
        remember(1, || panic!("read a disabled message"));
    });
    settings_model::set(key, true);
    surface_refs::draw(1, false, false, || {
        remember(2, || Some("^~test~^".into()));
        remember(3, || Some("<~next~>".into()));
        assert!(surface_refs::take_wiggle(1).is_none());
        assert_eq!(surface_refs::take_wiggle(2).unwrap().text, "test");
        assert!(surface_refs::take_wiggle(2).is_none());
    });
    surface_refs::draw(1, false, false, || assert!(surface_refs::take_wiggle(3).is_none()));
    settings_model::write_quiet(key, previous);
}
