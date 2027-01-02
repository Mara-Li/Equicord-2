use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use ruzstd::decoding::{Dictionary, FrameDecoder};
use serde_json::{Value, json};

use crate::utils::image::Image;

static BUNDLE: OnceLock<usize> = OnceLock::new();
type Sources = BTreeMap<String, Arc<str>>;

fn bundle(image: &Image) -> Option<usize> {
    let first = b"icons/A.svg";
    let bundles: Vec<_> = image
        .find(first)
        .into_iter()
        .flat_map(|path| image.pointer_refs(path))
        .filter(|&slot| image.read_uint(slot + 8, 8) == Some(first.len()) && image.read_uint(slot + 16, 8) == Some(0))
        .flat_map(|record| image.pointer_refs(record))
        .filter(|&at| image.read_uint(at + 40, 8) == Some(1))
        .collect();
    let [at] = bundles[..] else { return None };
    Some(at)
}

pub(crate) fn prepare(image: &Image) {
    if let Some(at) = bundle(image) {
        let _ = BUNDLE.set(at);
    }
}

fn sources(image: &Image, at: usize) -> Option<Sources> {
    let table = |offset, stride: usize| {
        let address = image.read_uint(at + offset, 8)?;
        let count = image.read_uint(at + offset + 8, 8)?;
        image.read(address, count.checked_mul(stride)?)
    };
    let paths = table(0, 24)?;
    let blocks = table(16, 16)?;
    let dict = table(32, 8)?;
    let data = table(48, 1)?;
    let word = |bytes: &[u8]| Some(u32::from_le_bytes(*bytes.first_chunk()?) as usize);
    let range = |record: &[u8]| data.get(word(record)?..word(&record[4..])?);
    let mut decoder = FrameDecoder::new();
    decoder.add_dict(Dictionary::decode_dict(range(dict)?).ok()?).ok()?;
    let mut svg = Vec::<Arc<str>>::new();
    for block in blocks.as_chunks::<16>().0 {
        let len = word(&block[8..])?;
        if len > 1024 * 1024 || word(&block[12..])? != 0x101 {
            return None;
        }
        let mut bytes = vec![0; len];
        if decoder.decode_all(range(block)?, &mut bytes).ok()? != len || !bytes.starts_with(b"<svg ") {
            return None;
        }
        svg.push(String::from_utf8(bytes).ok()?.into());
    }
    let mut result = BTreeMap::new();
    for path in paths.as_chunks::<24>().0 {
        let ptr = usize::from_le_bytes(*path.first_chunk()?);
        let len = usize::from_le_bytes(*path[8..].first_chunk()?);
        let id = usize::from_le_bytes(*path[16..].first_chunk()?);
        let name = std::str::from_utf8(image.read(ptr, len)?).ok()?;
        if !name.starts_with("icons/") || !name.ends_with(".svg") {
            return None;
        }
        result.insert(name.to_owned(), svg.get(id)?.clone());
    }
    Some(result)
}

fn catalog() -> Option<&'static Sources> {
    static SOURCES: OnceLock<Option<Sources>> = OnceLock::new();
    let at = *BUNDLE.get()?;
    SOURCES.get_or_init(|| sources(&Image::host()?, at)).as_ref()
}

pub(super) fn search(args: &Value) -> Result<Value, String> {
    let Some(icons) = catalog() else {
        return Ok(Value::Null);
    };
    let query = args[0].as_str().ok_or("Missing search text")?;
    Ok(json!(
        icons
            .iter()
            .filter_map(|(name, svg)| svg.contains(query).then_some(name))
            .collect::<Vec<_>>()
    ))
}

pub(crate) fn encode(path: &str, color: u32, format: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let svg = catalog()
        .and_then(|icons| icons.get(path))
        .ok_or("Icon source unavailable.")?;
    render(svg, color, format)
}

fn render(source: &str, color: u32, format: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use image::{DynamicImage, ImageFormat, RgbaImage};
    use resvg::{tiny_skia, usvg};

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32" viewBox="0 0 24 24"><mask id="icon" mask-type="alpha">{source}</mask><rect width="24" height="24" fill="#{color:08x}" mask="url(#icon)"/></svg>"##
    );
    let kind = match format {
        "svg" => return Ok(svg.into_bytes()),
        "png" => ImageFormat::Png,
        "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::WebP,
        "gif" => ImageFormat::Gif,
        "avif" => ImageFormat::Avif,
        _ => return Err("Unsupported icon format.".into()),
    };
    let resolvers = usvg::Resolvers {
        image_href: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _, _| None),
            resolve_string: Box::new(|_, _, _| None),
        },
    };
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default(), &resolvers)?;
    let mut pixels = tiny_skia::Pixmap::new(32, 32).ok_or("Cannot allocate icon pixels.")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixels.as_mut());
    let image = RgbaImage::from_fn(32, 32, |x, y| {
        let pixel = pixels.pixels()[(y * 32 + x) as usize].demultiply();
        image::Rgba([pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()])
    });
    let opaque = || {
        let [r, g, b, _] = color.to_be_bytes();
        let bg = if r.max(g).max(b) < 128 { 255 } else { 0 };
        let mut canvas = RgbaImage::from_pixel(32, 32, image::Rgba([bg, bg, bg, 255]));
        image::imageops::overlay(&mut canvas, &image, 0, 0);
        canvas
    };
    let mut bytes = Vec::new();
    if kind == ImageFormat::Avif {
        use crate::utils::process::{run, temporary_file};
        use std::io::{Read, Write};
        use std::process::Command;

        let ffmpeg = crate::utils::find_ffmpeg().ok_or("Add FFmpeg to PATH to export AVIF.")?;
        for alpha in [true, false] {
            let mut input = temporary_file()?;
            let mut encoder = Command::new(&ffmpeg);
            encoder.args([
                "-v", "error", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "32x32", "-i", "pipe:0",
            ]);
            if alpha {
                input.write_all(image.as_raw())?;
                encoder.args([
                    "-map",
                    "0:v",
                    "-map",
                    "0:v",
                    "-filter:v:1",
                    "alphaextract",
                    "-c:v",
                    "libaom-av1",
                    "-still-picture",
                    "1",
                ]);
            } else {
                input.write_all(opaque().as_raw())?;
            }
            encoder.args(["-frames:v", "1", "-f", "avif", "-fd", "1", "fd:"]);
            if let Ok(mut output) = run(&mut encoder, input, 10) {
                output.read_to_end(&mut bytes)?;
                if bytes.get(4..12) == Some(b"ftypavif") {
                    return Ok(bytes);
                }
                bytes.clear();
            }
        }
        return Err("FFmpeg could not encode an AVIF icon.".into());
    }
    let image = if kind == ImageFormat::Jpeg {
        DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(opaque()).into_rgb8())
    } else {
        DynamicImage::ImageRgba8(image)
    };
    image.write_to(&mut std::io::Cursor::new(&mut bytes), kind)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::pins::Pins;

    #[test]
    fn exported_icons_keep_the_preview_color_and_mask() {
        let source = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="black" d="M3 3h18v18H3z"/></svg>"#;
        let svg = String::from_utf8(render(source, 0xff003380, "svg").unwrap()).unwrap();
        assert!(svg.contains("#ff003380"));
        assert!(svg.contains(source));
        for (format, expected) in [
            ("png", image::ImageFormat::Png),
            ("jpeg", image::ImageFormat::Jpeg),
            ("webp", image::ImageFormat::WebP),
            ("gif", image::ImageFormat::Gif),
        ] {
            let bytes = render(source, 0xff0033ff, format).unwrap();
            assert_eq!(image::guess_format(&bytes).unwrap(), expected);
            let image = image::load_from_memory(&bytes).unwrap().into_rgba8();
            assert_eq!(image.dimensions(), (32, 32));
            let [r, g, b, a] = image.get_pixel(16, 16).0;
            assert!(
                r > 240 && g < 15 && (40..65).contains(&b) && a == 255,
                "{format}: {r} {g} {b} {a}"
            );
            if format != "jpeg" {
                assert_eq!(image.get_pixel(0, 0)[3], 0);
            }
        }
        let bytes = render(source, 0xff003380, "png").unwrap();
        assert_eq!(
            image::load_from_memory(&bytes).unwrap().into_rgba8().get_pixel(16, 16)[3],
            128
        );
        assert!(render(source, 0, "zip").is_err());
        assert!(encode("not-an-icon", 0, "png").is_err());
    }

    #[test]
    fn avif_icons_use_a_seekable_output() {
        if crate::utils::find_ffmpeg().is_none() {
            return;
        }
        let source =
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24"><circle cx="12" cy="12" r="8"/></svg>"#;
        let bytes = render(source, 0xff0033ff, "avif").unwrap();
        assert_eq!(&bytes[4..12], b"ftypavif");
        let dimensions = bytes.windows(4).position(|s| s == b"ispe").unwrap();
        assert_eq!(&bytes[dimensions + 8..dimensions + 16], &[0, 0, 0, 32, 0, 0, 0, 32]);
    }

    #[test]
    fn reads_the_bundled_icon_sources() {
        for variable in ["EQUICORD_TEST_PE", "EQUICORD_TEST_ELF", "EQUICORD_TEST_MACHO"] {
            let Some((_memory, image)) = crate::utils::image::testing::load(variable) else {
                continue;
            };
            let at = bundle(&image).unwrap();
            let icons = sources(&image, at).unwrap();
            let names = crate::components::gpui::locate::icon_names(&image, "icons/Settings.svg").unwrap();
            assert!(icons["icons/Settings.svg"].contains("<path "));
            assert!(icons.values().all(|svg| svg.trim_end().ends_with("</svg>")));
            for (name, _) in names {
                assert!(icons.contains_key(&name), "{variable} missing {name}");
                let png = render(&icons[&name], 0xff0033ff, "png").unwrap();
                let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
                assert!(decoded.pixels().any(|pixel| pixel[3] != 0), "{variable} blank {name}");
            }
            let mut pins = Pins::open(&image, "icon_viewer");
            pins.address("bundle", at);
        }
    }
}
