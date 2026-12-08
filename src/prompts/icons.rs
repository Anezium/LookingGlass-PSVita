//! Inline Vita control labels. The optional art stays in the player's data pack.
use crate::assets::Assets;
use image::{imageops, Rgba, RgbaImage};
use macroquad::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Button {
    Cross,
    Circle,
    Square,
    Triangle,
    Dpad,
}

impl Button {
    const ALL: [Self; 5] = [
        Self::Cross,
        Self::Circle,
        Self::Square,
        Self::Triangle,
        Self::Dpad,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Cross => "Cross",
            Self::Circle => "Circle",
            Self::Square => "Square",
            Self::Triangle => "Triangle",
            Self::Dpad => "D-pad",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Self::Cross => "cross_button_ps3.tga",
            Self::Circle => "circle_button_ps3.tga",
            Self::Square => "square_button_ps3.tga",
            Self::Triangle => "tri_button_ps3.tga",
            Self::Dpad => "dpad_ps3.tga",
        }
    }

    fn color(self) -> [u8; 3] {
        match self {
            Self::Cross => [110, 169, 255],
            Self::Circle => [255, 116, 130],
            Self::Square => [247, 158, 211],
            Self::Triangle => [105, 224, 179],
            Self::Dpad => [217, 225, 238],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Segment<'a> {
    Text(&'a str),
    Icon(Button),
}

/// Parse only strings passed by control-hint call sites, not general UI text.
/// A D-pad direction ("Up", etc.) remains a word next to the icon.
pub(crate) fn segments(text: &str) -> impl Iterator<Item = Segment<'_>> + Clone {
    let mut rest = text;
    let mut pending = None;
    std::iter::from_fn(move || {
        if let Some(button) = pending.take() {
            return Some(Segment::Icon(button));
        }
        let word_char = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_');
        let mut at_boundary = true;
        for (i, c) in rest.char_indices() {
            if at_boundary {
                if let Some(button) = Button::ALL.into_iter().find(|&button| {
                    rest[i..]
                        .strip_prefix(button.name())
                        .is_some_and(|tail| !tail.starts_with(word_char))
                }) {
                    let before = &rest[..i];
                    rest = &rest[i + button.name().len()..];
                    if before.is_empty() {
                        return Some(Segment::Icon(button));
                    }
                    pending = Some(button);
                    return Some(Segment::Text(before));
                }
            }
            at_boundary = !word_char(c);
        }
        (!rest.is_empty()).then(|| Segment::Text(std::mem::take(&mut rest)))
    })
}

const CELL: u32 = 48;
const GUTTER: u32 = 1;
const STRIDE: u32 = CELL + 2 * GUTTER;
const SIDE: u32 = CELL - 4;
const MAX_ICON_DIMENSION: u32 = 256;

pub(crate) struct Atlas(Texture2D);

impl Atlas {
    pub(crate) fn load(assets: &mut Assets) -> Self {
        let (pixels, supplied) = pixels(|button| {
            let name = button.file();
            if !assets.contains(name) {
                return None;
            }
            match assets
                .read_limited(name, 512 * 1024)
                .ok()
                .and_then(|bytes| decode_icon(&bytes))
            {
                Some(icon) => Some(icon),
                None => {
                    eprintln!("[lg/prompt-icons] invalid {name}; using generated glyph");
                    None
                }
            }
        });
        eprintln!(
            "[lg/prompt-icons] local={} generated={}",
            supplied,
            Button::ALL.len() - supplied
        );
        let atlas = Texture2D::from_rgba8(pixels.width() as u16, pixels.height() as u16, &pixels);
        atlas.set_filter(FilterMode::Linear);
        Self(atlas)
    }

    pub(crate) fn glyph(&self, button: Button) -> (&Texture2D, Rect) {
        let (x, y) = cell_origin(button);
        (
            &self.0,
            Rect::new(x as f32, y as f32, CELL as f32, CELL as f32),
        )
    }
}

fn cell_origin(button: Button) -> (u32, u32) {
    (GUTTER + (button as u32) * STRIDE, GUTTER)
}

fn pixels(mut local: impl FnMut(Button) -> Option<RgbaImage>) -> (RgbaImage, usize) {
    let mut atlas = RgbaImage::new(256, 64);
    let mut supplied = 0;
    for button in Button::ALL {
        let (x, y) = cell_origin(button);
        let image = local(button)
            .map(|p| {
                supplied += 1;
                p
            })
            .unwrap_or_else(|| generated(button));
        let offset_x = (CELL - image.width()) / 2;
        let offset_y = (CELL - image.height()) / 2;
        imageops::replace(
            &mut atlas,
            &image,
            (x + offset_x).into(),
            (y + offset_y).into(),
        );
    }
    (atlas, supplied)
}

/// Bound the decoded pixel stream before handing it to the TGA decoder. In
/// image 0.24, a short repeated-pixel packet can be cycled as if it were intact.
fn checked_tga(bytes: &[u8]) -> Option<&[u8]> {
    let header = bytes.get(..18)?;
    let image_type = header[2];
    let mapped = matches!(image_type, 1 | 9);
    if !matches!(image_type, 1..=3 | 9..=11) || header[1] != u8::from(mapped) {
        return None;
    }
    let word = |offset| u16::from_le_bytes([header[offset], header[offset + 1]]) as usize;
    let (width, height) = (word(12), word(14));
    if !(1..=MAX_ICON_DIMENSION as usize).contains(&width)
        || !(1..=MAX_ICON_DIMENSION as usize).contains(&height)
        || !matches!(header[16], 8 | 16 | 24 | 32)
    {
        return None;
    }
    let bytes_per_pixel = usize::from(header[16]) / 8;
    let palette_size = if mapped {
        word(5) * usize::from(header[7]).div_ceil(8)
    } else {
        0
    };
    let start = header.len() + usize::from(header[0]) + palette_size;
    let mut limit = bytes.len();
    if bytes.ends_with(b"TRUEVISION-XFILE.\0") {
        // A v2 footer (and any declared metadata before it) is not pixel data.
        let footer = bytes.get(bytes.len().checked_sub(26)?..)?;
        limit -= footer.len();
        for field in [0..4, 4..8] {
            let offset = u32::from_le_bytes(footer[field].try_into().ok()?) as usize;
            if offset != 0 {
                if offset < start || offset >= bytes.len() - footer.len() {
                    return None;
                }
                limit = limit.min(offset);
            }
        }
    }
    let mut data = bytes.get(start..limit)?;
    let mut remaining = width * height;
    if image_type < 9 {
        let end = start + remaining * bytes_per_pixel;
        return (end <= limit).then(|| &bytes[..end]);
    }
    while remaining != 0 {
        let (&packet, rest) = data.split_first()?;
        let count = usize::from(packet & 0x7f) + 1;
        remaining = remaining.checked_sub(count)?;
        let payload = if packet & 0x80 != 0 { 1 } else { count } * bytes_per_pixel;
        data = rest.get(payload..)?;
    }
    Some(&bytes[..limit - data.len()])
}

fn decode_icon(bytes: &[u8]) -> Option<RgbaImage> {
    let mut reader =
        image::io::Reader::with_format(std::io::Cursor::new(checked_tga(bytes)?), image::ImageFormat::Tga);
    let mut limits = image::io::Limits::default();
    limits.max_image_width = Some(MAX_ICON_DIMENSION);
    limits.max_image_height = Some(MAX_ICON_DIMENSION);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?.to_rgba8();
    let (mut left, mut top) = image.dimensions();
    let (mut right, mut bottom) = (0, 0);
    for (x, y, p) in image.enumerate_pixels() {
        if p.0[3] > 8 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if left >= right || top >= bottom {
        return None;
    }
    let crop = imageops::crop(&mut image, left, top, right - left, bottom - top).to_image();
    Some(
        image::DynamicImage::ImageRgba8(crop)
            .resize(SIDE, SIDE, imageops::FilterType::Triangle)
            .into_rgba8(),
    )
}

fn generated(button: Button) -> RgbaImage {
    let [r, g, b] = button.color();
    let closed = |p, points: &[(f32, f32)]| {
        points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .fold(f32::INFINITY, |d, (&a, &b)| {
                d.min(segment_distance(p, vec2(a.0, a.1), vec2(b.0, b.1)))
            })
    };
    RgbaImage::from_fn(SIDE, SIDE, |x, y| {
        let p = vec2(x as f32 + 0.5, y as f32 + 0.5) - Vec2::splat(SIDE as f32 / 2.);
        let distance = match button {
            Button::Cross => segment_distance(p, vec2(-13., -13.), vec2(13., 13.))
                .min(segment_distance(p, vec2(13., -13.), vec2(-13., 13.))),
            Button::Circle => (p.length() - 15.).abs(),
            Button::Square => (p.abs().max_element() - 14.).abs(),
            Button::Triangle => closed(p, &[(0., -17.), (16., 14.), (-16., 14.)]),
            Button::Dpad => closed(
                p,
                &[
                    (-6., -17.),
                    (6., -17.),
                    (6., -6.),
                    (17., -6.),
                    (17., 6.),
                    (6., 6.),
                    (6., 17.),
                    (-6., 17.),
                    (-6., 6.),
                    (-17., 6.),
                    (-17., -6.),
                    (-6., -6.),
                ],
            ),
        };
        // A dark edge keeps the same color readable on bright paper and dark HUD panels.
        let ink = (2.9 - distance).clamp(0., 1.);
        let edge = (4.8 - distance).clamp(0., 1.);
        let channel = |value: u8| (25. + (value as f32 - 25.) * ink) as u8;
        Rgba([channel(r), channel(g), channel(b), (255. * edge) as u8])
    })
}

fn segment_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let edge = b - a;
    let t = ((p - a).dot(edge) / edge.length_squared()).clamp(0., 1.);
    (p - (a + t * edge)).length()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_whole_button_names_and_retains_direction_and_punctuation() {
        use Button::*;
        use Segment::*;
        assert_eq!(
            segments("Cross / Circle: retry, Square and Triangle; D-pad Down").collect::<Vec<_>>(),
            [
                Icon(Cross),
                Text(" / "),
                Icon(Circle),
                Text(": retry, "),
                Icon(Square),
                Text(" and "),
                Icon(Triangle),
                Text("; "),
                Icon(Dpad),
                Text(" Down")
            ]
        );
        let other = "Enter / Mouse 1 / D-pads / Crossroads / semicircle / Square-shaped";
        assert_eq!(segments(other).collect::<Vec<_>>(), [Text(other)]);
        assert_eq!(
            segments("éCross (Circle)").collect::<Vec<_>>(),
            [Text("éCross ("), Icon(Circle), Text(")")]
        );
    }

    #[test]
    fn missing_or_invalid_art_has_five_distinct_transparent_glyphs() {
        assert!(decode_icon(b"not an image").is_none());
        let (mut atlas, supplied) = pixels(|_| None);
        assert_eq!(supplied, 0);
        let mut glyphs = Vec::new();
        for button in Button::ALL {
            let (x, y) = cell_origin(button);
            let glyph = imageops::crop(&mut atlas, x, y, CELL, CELL).to_image();
            assert_eq!(glyph.get_pixel(0, 0).0[3], 0);
            assert!(glyph.pixels().any(|p| p.0[3] == 255));
            assert!(!glyphs.contains(&glyph));
            glyphs.push(glyph);
        }
    }

    #[test]
    fn s7_truncated_and_overlong_rle_packets_use_generated_glyphs() {
        let mut tga = vec![0; 18];
        tga[2] = 10; // RLE true color
        tga[12] = 2;
        tga[14] = 1;
        tga[16] = 32;
        tga[17] = 8; // Eight alpha bits
        tga.extend([0x81, 255, 7, 9, 255]); // Two copies of one BGRA pixel.
        assert!(decode_icon(&tga).is_some());
        let footer = b"\0\0\0\0\0\0\0\0TRUEVISION-XFILE.\0";
        assert!(decode_icon(&[tga.as_slice(), footer].concat()).is_some());

        let (fallback, _) = pixels(|_| None);
        for bad in [
            tga[..tga.len() - 1].to_vec(), // A short pixel is cycled by the pinned decoder.
            [&tga[..tga.len() - 1], footer].concat(), // The footer is not part of a pixel.
            [tga[..18].to_vec(), vec![0x82, 255, 7, 9, 255]].concat(), // Three copies in a 2px image.
            [tga[..18].to_vec(), vec![0x01, 255, 7, 9, 255, 16, 5]].concat(), // Short raw packet.
        ] {
            let (atlas, supplied) = pixels(|_| decode_icon(&bad));
            assert_eq!(supplied, 0);
            assert_eq!(atlas, fallback);
        }
    }

    #[test]
    fn a_partial_pack_uses_local_art_only_for_the_button_it_supplies() {
        let (mut atlas, supplied) = pixels(|button| {
            (button == Button::Circle)
                .then(|| RgbaImage::from_pixel(SIDE, SIDE, Rgba([1, 2, 3, 255])))
        });
        assert_eq!(supplied, 1);
        let (x, y) = cell_origin(Button::Circle);
        assert_eq!(
            atlas.get_pixel(x + CELL / 2, y + CELL / 2).0,
            [1, 2, 3, 255]
        );
        let (x, y) = cell_origin(Button::Cross);
        assert_eq!(
            imageops::crop(&mut atlas, x + 2, y + 2, SIDE, SIDE).to_image(),
            generated(Button::Cross)
        );
    }
}
