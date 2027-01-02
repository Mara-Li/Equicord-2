use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

use ab_glyph::{Font, FontVec, ScaleFont, point};
#[cfg(feature = "quickjs")]
use image::Delay;
use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
use image::{
    AnimationDecoder, DynamicImage, Frame, ImageDecoder, ImageFormat, ImageReader, Limits, Pixel, Rgba, RgbaImage,
    imageops,
};
#[cfg(feature = "quickjs")]
use rquickjs::{Array, Ctx, Exception, Object, TypedArray};

#[cfg(not(feature = "quickjs"))]
pub(crate) mod stardust;

const PIXELS: usize = 4096 * 4096;
const FRAMES: usize = 120;
static ACTIVE: AtomicUsize = AtomicUsize::new(0);

pub struct Slot;

impl Slot {
    fn acquire() -> Result<Self, &'static str> {
        ACTIVE
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < 2).then_some(n + 1))
            .map_err(|_| "Two image jobs are already running.")?;
        Ok(Self)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        ACTIVE.fetch_sub(1, Ordering::Relaxed);
    }
}

pub enum Output {
    Frames(Vec<Frame>),
    Bytes(Vec<u8>),
}

pub struct Layer {
    image: RgbaImage,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    rotate: u32,
    flip_x: bool,
    flip_y: bool,
    smooth: bool,
}

pub enum Job {
    Decode(Vec<u8>),
    Icon(String, u32, String),
    Video(Vec<u8>, u32, u32),
    Thumbnail(Vec<u8>, u32),
    Canvas(u32, u32, Vec<Layer>),
    Text {
        text: String,
        width: u32,
        font: usize,
        font_data: Option<Vec<u8>>,
        italic: bool,
        px: f32,
        padding: u32,
        color: u32,
        background: u32,
    },
    Gif(Vec<Frame>),
    Png(RgbaImage),
}

fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 << 20);
    limits
}

fn size(width: u32, height: u32) -> Result<usize, &'static str> {
    if !(1..=4096).contains(&width) || !(1..=4096).contains(&height) {
        return Err("Image dimensions must be between 1 and 4096 pixels.");
    }
    Ok(width as usize * height as usize)
}

#[cfg(feature = "quickjs")]
fn copy(ctx: &Ctx<'_>, bytes: TypedArray<'_, u8>, limit: usize) -> rquickjs::Result<Vec<u8>> {
    // SAFETY: copy the buffer before calling back into QuickJS.
    let data = unsafe { bytes.as_bytes() }.unwrap_or_default();
    if data.is_empty() || data.len() > limit {
        return Err(Exception::throw_range(ctx, "Invalid image buffer length."));
    }
    Ok(data.to_vec())
}

impl Job {
    #[cfg(feature = "quickjs")]
    pub fn read<'js>(
        ctx: &Ctx<'js>,
        op: &str,
        args: Array<'js>,
        width: u32,
        height: u32,
    ) -> rquickjs::Result<(Slot, Self)> {
        let invalid = |message: &str| Exception::throw_range(ctx, message);
        let slot = Slot::acquire().map_err(invalid)?;
        if op == "icon" {
            return Ok((slot, Self::Icon(args.get(0)?, args.get(1)?, args.get(2)?)));
        }
        if op == "decode" {
            return Ok((slot, Self::Decode(copy(ctx, args.get(0)?, 8 << 20)?)));
        }
        if op == "video" {
            size(width, height).map_err(invalid)?;
            return Ok((slot, Self::Video(copy(ctx, args.get(0)?, 8 << 20)?, width, height)));
        }
        if op == "thumbnail" {
            return Ok((slot, Self::Thumbnail(copy(ctx, args.get(0)?, 8 << 20)?, width)));
        }
        if op == "text" {
            size(width, 1).map_err(invalid)?;
            let options: Object = args.get(0)?;
            let text: String = options.get("text")?;
            let px: f32 = options.get("size")?;
            let padding: u32 = options.get("padding")?;
            if text.is_empty()
                || text.len() > 2048
                || !(1.0..=128.0).contains(&px)
                || padding > 128
                || padding * 2 >= width
            {
                return Err(invalid("Invalid text length, font size or padding."));
            }
            let font = match options.get::<_, String>("font")?.as_str() {
                "sans-serif" => 0,
                "serif" => 1,
                "monospace" => 2,
                _ => return Err(invalid("Unknown font family.")),
            };
            return Ok((
                slot,
                Self::Text {
                    text,
                    width,
                    font,
                    italic: options.get::<_, Option<bool>>("italic")?.unwrap_or(false),
                    font_data: options
                        .get::<_, Option<TypedArray<u8>>>("fontData")?
                        .map(|data| copy(ctx, data, 4 << 20))
                        .transpose()?,
                    px,
                    padding,
                    color: options.get("color")?,
                    background: options.get("background")?,
                },
            ));
        }
        let count = args.len();
        if count > FRAMES || (op != "canvas" && count == 0) {
            return Err(invalid("Expected up to 120 frames."));
        }
        let mut pixels = 0;
        let mut drawn = 0;
        let mut layers = Vec::new();
        let mut frames = Vec::new();
        if op == "canvas" {
            size(width, height).map_err(invalid)?;
        }
        for i in 0..count {
            let item: Object = args.get(i)?;
            let source: Object = if op == "canvas" {
                item.get("image")?
            } else {
                item.clone()
            };
            let w = source.get("width")?;
            let h = source.get("height")?;
            let area = size(w, h).map_err(invalid)?;
            pixels += area;
            if pixels > PIXELS {
                return Err(invalid("Too many input pixels."));
            }
            let data = copy(ctx, source.get("data")?, area * 4)?;
            let image = RgbaImage::from_raw(w, h, data).ok_or_else(|| invalid("Expected RGBA pixels."))?;
            match op {
                "png" => return Ok((slot, Self::Png(image))),
                "gif" => {
                    if (w, h) != (width, height) {
                        return Err(invalid("GIF frame sizes must match."));
                    }
                    let delay: u32 = item.get("delay")?;
                    if delay > 655350 {
                        return Err(invalid("GIF delay exceeds 655350 ms."));
                    }
                    frames.push(Frame::from_parts(
                        image,
                        0,
                        0,
                        Delay::from_numer_denom_ms((delay + 5) / 10 * 10, 1),
                    ));
                }
                "canvas" => {
                    let dw = item.get("width")?;
                    let dh = item.get("height")?;
                    drawn += size(dw, dh).map_err(invalid)?;
                    if drawn > PIXELS {
                        return Err(invalid("Too many canvas pixels."));
                    }
                    let rotate = item.get::<_, Option<u32>>("rotate")?.unwrap_or_default();
                    if !matches!(rotate, 0 | 90 | 180 | 270) {
                        return Err(invalid("Rotation must be 0, 90, 180 or 270 degrees."));
                    }
                    layers.push(Layer {
                        image,
                        x: item.get("x")?,
                        y: item.get("y")?,
                        width: dw,
                        height: dh,
                        rotate,
                        smooth: item.get::<_, Option<bool>>("smooth")?.unwrap_or_default(),
                        flip_x: item.get::<_, Option<bool>>("flipX")?.unwrap_or_default(),
                        flip_y: item.get::<_, Option<bool>>("flipY")?.unwrap_or_default(),
                    });
                }
                _ => return Err(invalid("Unknown image operation.")),
            }
        }
        Ok((
            slot,
            if op == "canvas" {
                Self::Canvas(width, height, layers)
            } else {
                Self::Gif(frames)
            },
        ))
    }

    pub fn run(self) -> Result<Output, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        match self {
            Self::Icon(path, color, format) => {
                bytes = crate::plugins::icon_viewer::encode(&path, color, &format)?;
            }
            Self::Thumbnail(data, side) => {
                if !(1..=512).contains(&side) {
                    return Err("Thumbnail size must be between 1 and 512 pixels.".into());
                }
                let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format()?;
                reader.limits(decode_limits());
                let mut image = reader.decode()?;
                if image.width().max(image.height()) > side {
                    image = image.thumbnail(side, side);
                }
                DynamicImage::ImageRgba8(image.into_rgba8())
                    .write_to(&mut Cursor::new(&mut bytes), ImageFormat::WebP)?;
            }
            Self::Video(data, max_width, max_height) => {
                use crate::utils::process::{run, temporary_file};
                use std::io::Write;
                use std::process::Command;

                size(max_width, max_height)?;
                let container = if data.get(4..8) == Some(b"ftyp") {
                    "mov"
                } else if data.starts_with(b"\x1a\x45\xdf\xa3") {
                    "matroska"
                } else {
                    return Err("Choose an MP4, MOV or WebM video.".into());
                };
                let ffmpeg = crate::utils::find_ffmpeg().ok_or("Add FFmpeg to PATH and restart Phoenix.")?;
                let probe = ffmpeg.with_file_name(if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" });
                if !probe.is_file() {
                    return Err("Install FFprobe alongside FFmpeg.".into());
                }
                let mut input = temporary_file()?;
                input.write_all(&data)?;
                drop(data);
                let args = [
                    "-v",
                    "error",
                    "-protocol_whitelist",
                    "fd,pipe",
                    "-max_pixels",
                    "16777216",
                    "-threads",
                    "2",
                    "-f",
                    container,
                    "-i",
                    "fd:",
                ];
                let mut probe = Command::new(probe);
                probe.args(args).args([
                    "-select_streams",
                    "v:0",
                    "-show_entries",
                    "format=duration:stream=width,height,duration:stream_side_data=rotation",
                    "-of",
                    "json",
                ]);
                let info: serde_json::Value = serde_json::from_reader(
                    run(&mut probe, input.try_clone()?, 10)
                        .map_err(|_| "FFprobe could not read this video.")?
                        .take(65536),
                )?;
                let stream = &info["streams"][0];
                let duration = [&stream["duration"], &info["format"]["duration"]]
                    .into_iter()
                    .filter_map(|v| v.as_str()?.parse::<f64>().ok())
                    .find(|&s| s.is_finite() && s > 0.0)
                    .ok_or("Video duration is unavailable.")?;
                if duration > 600.0 {
                    return Err("Choose a video of ten minutes or less.".into());
                }
                let mut width = stream["width"].as_u64().unwrap_or_default() as u32;
                let mut height = stream["height"].as_u64().unwrap_or_default() as u32;
                let pixels = size(width, height)?;
                if stream["side_data_list"].as_array().is_some_and(|list| {
                    list.iter().any(|item| {
                        item["rotation"]
                            .as_i64()
                            .is_some_and(|angle| angle.rem_euclid(180) == 90)
                    })
                }) {
                    std::mem::swap(&mut width, &mut height);
                }
                let count = ((duration * 30.0).round() as usize).clamp(1, FRAMES);
                #[cfg(feature = "quickjs")]
                let budget = PIXELS;
                #[cfg(not(feature = "quickjs"))]
                let budget = stardust::BYTES / 4;
                let scale = 1.0_f64
                    .min(max_width as f64 / width as f64)
                    .min(max_height as f64 / height as f64)
                    .min((budget as f64 / (count * pixels) as f64).sqrt());
                let w = ((width as f64 * scale) as u32).max(1);
                let h = ((height as f64 * scale) as u32).max(1);
                let frame_bytes = size(w, h)? * 4;
                let mut decoder = Command::new(ffmpeg);
                let rate = count as f64 / duration;
                decoder.args(args).args([
                    "-map",
                    "0:v:0",
                    "-vf",
                    &format!("setpts=PTS-STARTPTS,fps={rate}:round=up,scale={w}:{h}"),
                    "-frames:v",
                    &count.to_string(),
                    "-threads",
                    "1",
                    "-pix_fmt",
                    "rgba",
                    "-f",
                    "rawvideo",
                    "pipe:1",
                ]);
                let mut output = run(&mut decoder, input, 30).map_err(|_| "FFmpeg could not decode this video.")?;
                let len = output.metadata()?.len() as usize;
                if len == 0 || len > frame_bytes * count || !len.is_multiple_of(frame_bytes) {
                    return Err("The video has no complete frames.".into());
                }
                let count = len / frame_bytes;
                let mut frames = Vec::with_capacity(count);
                let mut elapsed = 0;
                for i in 1..=count {
                    let mut image = RgbaImage::new(w, h);
                    output.read_exact(&mut image)?;
                    let end = (duration * 100.0 * i as f64 / count as f64).round() as u32;
                    let delay = image::Delay::from_numer_denom_ms((end - elapsed).max(1) * 10, 1);
                    frames.push(Frame::from_parts(image, 0, 0, delay));
                    elapsed = end;
                }
                return Ok(Output::Frames(frames));
            }
            Self::Decode(data) => {
                let limits = decode_limits();
                let mut reader = ImageReader::new(Cursor::new(&data)).with_guessed_format()?;
                let (dimensions, animation) = match reader.format() {
                    Some(ImageFormat::Gif) => {
                        let mut decoder = GifDecoder::new(Cursor::new(data))?;
                        decoder.set_limits(limits)?;
                        (decoder.dimensions(), decoder.into_frames())
                    }
                    Some(ImageFormat::Png) => {
                        let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(data), limits)?;
                        if !decoder.is_apng()? {
                            let image = DynamicImage::from_decoder(decoder)?.into_rgba8();
                            return Ok(Output::Frames(vec![Frame::new(image)]));
                        }
                        (decoder.dimensions(), decoder.apng()?.into_frames())
                    }
                    _ => {
                        reader.limits(limits);
                        let image = reader.decode()?.into_rgba8();
                        return Ok(Output::Frames(vec![Frame::new(image)]));
                    }
                };
                let max = FRAMES.min(PIXELS / size(dimensions.0, dimensions.1)?);
                let mut frames = Vec::new();
                for frame in animation {
                    if frames.len() == max {
                        return Err("Animation exceeds the frame or pixel limit.".into());
                    }
                    frames.push(frame?);
                }
                if frames.is_empty() {
                    return Err("Animation has no frames.".into());
                }
                return Ok(Output::Frames(frames));
            }
            Self::Text {
                text,
                width,
                font,
                font_data,
                italic,
                px,
                padding,
                color,
                background,
            } => {
                let data = if let Some(data) = font_data {
                    data
                } else {
                    #[cfg(windows)]
                    let path =
                        std::path::PathBuf::from(std::env::var_os("WINDIR").ok_or("Missing Windows directory.")?)
                            .join("Fonts")
                            .join(["arial.ttf", "times.ttf", "cour.ttf"][font]);
                    #[cfg(target_os = "macos")]
                    let path = std::path::Path::new("/System/Library/Fonts/Supplemental")
                        .join(["Arial.ttf", "Times New Roman.ttf", "Courier New.ttf"][font]);
                    #[cfg(target_os = "linux")]
                    let path = [
                        "/usr/share/fonts/truetype/dejavu",
                        "/usr/share/fonts/dejavu",
                        "/usr/share/fonts/dejavu-sans-fonts",
                    ]
                    .iter()
                    .map(|dir| {
                        std::path::Path::new(dir)
                            .join(["DejaVuSans.ttf", "DejaVuSerif.ttf", "DejaVuSansMono.ttf"][font])
                    })
                    .find(|path| path.is_file())
                    .ok_or("DejaVu font unavailable.")?;
                    let mut data = Vec::new();
                    std::fs::File::open(path)
                        .map_err(|_| "System font unavailable.")?
                        .take(4 << 20)
                        .read_to_end(&mut data)?;
                    data
                };
                let face = FontVec::try_from_vec(data).map_err(|_| "Invalid font file.")?;
                let font =
                    face.as_scaled(px * face.height_unscaled() / face.units_per_em().ok_or("Missing font metrics.")?);
                let spacing = font.h_advance(font.glyph_id(' '));
                let available = (width - padding * 2) as f32;
                let mut lines = vec![];
                for paragraph in text.split('\n') {
                    let mut line = Vec::new();
                    let mut advance = 0.0;
                    for word in paragraph.split_whitespace() {
                        let mut glyphs = Vec::new();
                        let mut length = 0.0;
                        for c in word.chars() {
                            let glyph = font.scaled_glyph(c);
                            length += font.h_advance(glyph.id);
                            glyphs.push(glyph);
                        }
                        if !line.is_empty() && advance + spacing + length > available {
                            lines.push((line, advance));
                            line = Vec::new();
                            advance = 0.0;
                        }
                        if !line.is_empty() {
                            advance += spacing;
                        }
                        for mut glyph in glyphs {
                            let glyph_width = font.h_advance(glyph.id);
                            if glyph_width > available {
                                return Err("Text is too wide. Increase the width or reduce the font size.".into());
                            }
                            if !line.is_empty() && advance + glyph_width > available {
                                lines.push((line, advance));
                                line = Vec::new();
                                advance = 0.0;
                            }
                            glyph.position.x = advance;
                            advance += glyph_width;
                            line.push(glyph);
                        }
                    }
                    lines.push((line, advance));
                }
                let step = px * 1.2;
                let height = (lines.len() as f32 * step).ceil() as u32 + padding * 2;
                size(width, height)?;
                let mut image = RgbaImage::from_pixel(width, height, Rgba(background.to_be_bytes()));
                let mut budget = PIXELS;
                for (i, (line, advance)) in lines.into_iter().enumerate() {
                    for mut glyph in line {
                        glyph.position += point(
                            (width as f32 - advance) / 2.0,
                            padding as f32 + i as f32 * step + font.ascent(),
                        );
                        let center = glyph.position.y - px * 0.35;
                        let Some(outline) = font.outline_glyph(glyph) else {
                            continue;
                        };
                        let bounds = outline.px_bounds();
                        budget = budget
                            .checked_sub(bounds.width() as usize * bounds.height() as usize)
                            .ok_or("Too many text pixels.")?;
                        outline.draw(|x, y, coverage| {
                            let y = bounds.min.y as i32 + y as i32;
                            let slant = if italic {
                                ((center - y as f32) * 0.2).round() as i32
                            } else {
                                0
                            };
                            let x = (bounds.min.x as i32 + x as i32 + slant) as u32;
                            let y = y as u32;
                            if let Some(pixel) = image.get_pixel_mut_checked(x, y) {
                                let mut ink = color.to_be_bytes();
                                ink[3] = (ink[3] as f32 * coverage).round() as u8;
                                pixel.blend(&Rgba(ink));
                            }
                        });
                    }
                }
                return Ok(Output::Frames(vec![Frame::new(image)]));
            }
            Self::Canvas(width, height, layers) => {
                let mut canvas = RgbaImage::new(width, height);
                for Layer {
                    mut image,
                    x,
                    y,
                    width: w,
                    height: h,
                    rotate,
                    flip_x,
                    flip_y,
                    smooth,
                } in layers
                {
                    if flip_x {
                        imageops::flip_horizontal_in_place(&mut image);
                    }
                    if flip_y {
                        imageops::flip_vertical_in_place(&mut image);
                    }
                    let image = match rotate {
                        90 => imageops::rotate90(&image),
                        180 => imageops::rotate180(&image),
                        270 => imageops::rotate270(&image),
                        _ => image,
                    };
                    let image = if image.dimensions() == (w, h) {
                        image
                    } else if smooth {
                        imageops::resize(&image, w, h, imageops::FilterType::Triangle)
                    } else {
                        RgbaImage::from_fn(w, h, |x, y| {
                            *image.get_pixel(
                                (2 * x + 1) * image.width() / (2 * w),
                                (2 * y + 1) * image.height() / (2 * h),
                            )
                        })
                    };
                    imageops::overlay(&mut canvas, &image, x.into(), y.into());
                }
                return Ok(Output::Frames(vec![Frame::new(canvas)]));
            }
            Self::Gif(frames) => {
                let mut encoder = GifEncoder::new_with_speed(&mut bytes, 20);
                encoder.set_repeat(Repeat::Infinite)?;
                encoder.encode_frames(frames)?;
            }
            Self::Png(image) => {
                DynamicImage::ImageRgba8(image).write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)?
            }
        }
        Ok(Output::Bytes(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_frames_fit_the_requested_box_and_keep_the_full_duration() {
        let Some(ffmpeg) = crate::utils::find_ffmpeg() else {
            return;
        };
        if !ffmpeg
            .with_file_name(if cfg!(windows) { "ffprobe.exe" } else { "ffprobe" })
            .is_file()
        {
            return;
        }
        let mut command = std::process::Command::new(ffmpeg);
        command.args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=64x36:rate=30:duration=1",
            "-c:v",
            "mpeg4",
            "-movflags",
            "frag_keyframe+empty_moov",
            "-f",
            "mp4",
            "pipe:1",
        ]);
        let mut clip = Vec::new();
        crate::utils::process::run(&mut command, crate::utils::process::temporary_file().unwrap(), 10)
            .unwrap()
            .read_to_end(&mut clip)
            .unwrap();
        let Output::Frames(frames) = Job::Video(clip, 32, 50).run().unwrap() else {
            panic!()
        };
        assert_eq!(frames.len(), 30);
        assert!(frames.iter().all(|f| f.buffer().dimensions() == (32, 18)));
        assert_ne!(frames[0].buffer(), frames[29].buffer());
        assert_eq!(frames.iter().map(|f| f.delay().numer_denom_ms().0).sum::<u32>(), 1000);
        assert!(Job::Video(b"not a video".to_vec(), 32, 50).run().is_err());
    }

    #[test]
    fn thumbnails_preserve_aspect_ratio_without_enlarging_small_images() {
        for (w, h, expected) in [(320, 120, (160, 60)), (200, 400, (80, 160)), (8, 6, (8, 6))] {
            let Output::Bytes(input) = Job::Png(RgbaImage::new(w, h)).run().unwrap() else {
                panic!()
            };
            let Output::Bytes(bytes) = Job::Thumbnail(input, 160).run().unwrap() else {
                panic!()
            };
            assert_eq!(image::guess_format(&bytes).unwrap(), ImageFormat::WebP);
            let preview = image::load_from_memory(&bytes).unwrap();
            assert_eq!((preview.width(), preview.height()), expected);
        }
    }

    #[test]
    fn animated_png_preserves_sticker_frames_and_delays() {
        let bytes = vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 31,
            21, 196, 137, 0, 0, 0, 8, 97, 99, 84, 76, 0, 0, 0, 2, 0, 0, 0, 0, 243, 141, 147, 112, 0, 0, 0, 26, 102, 99,
            84, 76, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 3, 232, 0, 0, 46, 125, 214, 133,
            0, 0, 0, 13, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 240, 31, 0, 5, 0, 1, 255, 137, 153, 61, 29, 0, 0,
            0, 26, 102, 99, 84, 76, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70, 3, 232, 0, 0,
            147, 12, 245, 125, 0, 0, 0, 17, 102, 100, 65, 84, 0, 0, 0, 2, 120, 156, 99, 96, 248, 207, 240, 31, 0, 4, 1,
            1, 255, 98, 231, 233, 156, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let Output::Frames(frames) = Job::Decode(bytes).run().unwrap() else {
            panic!()
        };
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().as_raw(), &[255, 0, 0, 255]);
        assert_eq!(frames[1].buffer().as_raw(), &[0, 255, 0, 255]);
        assert_eq!(frames[0].delay().numer_denom_ms(), (40, 1));
        assert_eq!(frames[1].delay().numer_denom_ms(), (70, 1));
    }

    #[test]
    fn jpeg_and_webp_decode_to_rgba() {
        for format in [ImageFormat::Jpeg, ImageFormat::WebP] {
            let mut bytes = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(2, 1).write_to(&mut bytes, format).unwrap();
            let Output::Frames(frames) = Job::Decode(bytes.into_inner()).run().unwrap() else {
                panic!()
            };
            assert_eq!(frames[0].buffer().as_raw(), &[0, 0, 0, 255, 0, 0, 0, 255]);
        }
    }

    #[test]
    fn a_gif_with_an_oversized_logical_screen_is_refused() {
        let Output::Bytes(mut bytes) = Job::Gif(vec![Frame::new(RgbaImage::new(1, 1))]).run().unwrap() else {
            panic!()
        };
        bytes[6..8].copy_from_slice(&4097u16.to_le_bytes());
        assert!(Job::Decode(bytes).run().is_err());
    }

    #[test]
    fn a_gif_past_the_frame_limit_is_refused_instead_of_truncated() {
        let Output::Bytes(bytes) = Job::Gif(vec![Frame::new(RgbaImage::new(1, 1)); 121]).run().unwrap() else {
            panic!()
        };
        assert!(Job::Decode(bytes).run().is_err());
    }
}
