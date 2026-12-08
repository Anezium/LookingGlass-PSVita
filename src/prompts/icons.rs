//! Inline Vita control labels. The optional art stays in the player's data pack.
use image::{imageops, Rgba, RgbaImage};
use macroquad::prelude::*;
use std::{fs::File, io::Read, path::Path};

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
const MAX_ICON_DIMENSION: u32 = 512;
const MAX_ICON_BYTES: u64 = 2 * 1024 * 1024;
const ICON_PACKS: [&str; 2] = ["pak6_ps3_buttons.pk3", "pak6_VorpalFix.pk3"];
// The first five slots follow Button's discriminants. The controls diagram
// is allowed here but is not an inline glyph.
const ICON_FILES: [&str; 6] = [
    "cross_button_ps3.tga",
    "circle_button_ps3.tga",
    "square_button_ps3.tga",
    "tri_button_ps3.tga",
    "dpad_ps3.tga",
    "controls_ps3.tga",
];

fn load_local_icons(base: &Path) -> [Option<RgbaImage>; ICON_FILES.len()] {
    let mut icons = std::array::from_fn(|_| None);
    for filename in ICON_PACKS {
        let pack = match File::open(base.join(filename)) {
            Ok(file) => crate::assets::open_prompt_pk3(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => Err(error.into()),
        };
        let mut pack = match pack {
            Ok(pack) => pack,
            Err(error) => {
                eprintln!("[lg/prompt-icons] cannot open {filename}: {error}");
                continue;
            }
        };
        for (icon, name) in icons.iter_mut().zip(ICON_FILES) {
            if icon.is_some() {
                continue;
            }
            // Do not enumerate or normalize names, and never open unlisted payloads.
            let decoded = (|| {
                let mut entry = pack.by_name(name)?;
                let size = entry.size();
                if entry.name_raw() != name.as_bytes() || size > MAX_ICON_BYTES {
                    return Ok(None);
                }
                let mut bytes = Vec::with_capacity(size as usize);
                (&mut entry).take(MAX_ICON_BYTES + 1).read_to_end(&mut bytes)?;
                Ok::<_, zip::result::ZipError>((bytes.len() as u64 == size)
                    .then(|| decode_icon(&bytes)).flatten())
            })();
            match decoded {
                Ok(Some(image)) => *icon = Some(image),
                Err(zip::result::ZipError::FileNotFound) => (),
                _ => eprintln!("[lg/prompt-icons] invalid {name} in {filename}; ignoring"),
            }
        }
    }
    icons
}

pub(crate) struct Atlas(Texture2D);

impl Atlas {
    pub(crate) fn load(base: &Path) -> Self {
        let mut local = load_local_icons(base);
        let (pixels, supplied) = pixels(|button| local[button as usize].take());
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
    // Truecolor only. The decoder must never interpret untrusted palette indices.
    if !matches!(image_type, 2 | 10) || header[1] != 0 {
        return None;
    }
    let word = |offset| u16::from_le_bytes([header[offset], header[offset + 1]]) as usize;
    let (width, height) = (word(12), word(14));
    if !(1..=MAX_ICON_DIMENSION as usize).contains(&width)
        || !(1..=MAX_ICON_DIMENSION as usize).contains(&height)
        || !matches!(header[16], 24 | 32)
    {
        return None;
    }
    let bytes_per_pixel = usize::from(header[16]) / 8;
    let start = header.len() + usize::from(header[0]);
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
    if image_type == 2 {
        return bytes.get(..start + remaining * bytes_per_pixel).filter(|data| data.len() <= limit);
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
    limits.max_alloc = Some(4 * u64::from(MAX_ICON_DIMENSION).pow(2));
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

    fn raw_tga(bgr: [u8; 3]) -> Vec<u8> {
        let mut bytes = vec![0; 18];
        bytes[2] = 2;
        bytes[12] = 1;
        bytes[14] = 1;
        bytes[16] = 24;
        bytes.extend(bgr);
        bytes
    }

    #[test]
    fn s7_local_art_uses_only_exact_archive_and_member_names() -> anyhow::Result<()> {
        use std::io::Write;
        let base = crate::config_input::TestDir::new("prompt-icon-packs");
        let red = raw_tga([0, 0, 255]);
        let green = raw_tga([0, 255, 0]);
        let blue = raw_tga([255, 0, 0]);
        let pack = |filename: &str, members: &[(&str, &[u8])]| -> anyhow::Result<()> {
            let mut out = zip::ZipWriter::new(File::create(base.0.join(filename))?);
            for &(name, data) in members {
                out.start_file(name, zip::write::FileOptions::default())?;
                out.write_all(data)?;
            }
            out.finish()?;
            Ok(())
        };
        pack("pak0.pk3", &[("dpad_ps3.tga", &green)])?;
        pack("pak6_elsewhere.pk3", &[("dpad_ps3.tga", &red)])?;
        assert!(load_local_icons(&base.0).iter().all(Option::is_none));
        pack(ICON_PACKS[0], &[
            ("cross_button_ps3.tga", &red),
            ("circle_button_ps3.tga", b"not a tga"),
            ("SQUARE_BUTTON_PS3.TGA", &red),
            ("./dpad_ps3.tga", &red),
            ("textures/tri_button_ps3.tga", &red),
            ("controls_ps3.tga", &blue),
            ("extra.tga", &red),
        ])?;
        pack(ICON_PACKS[1], &[
            ("cross_button_ps3.tga", &blue),
            ("circle_button_ps3.tga", &green),
            ("tri_button_ps3.tga", &blue),
            ("nested/dpad_ps3.tga", &green),
        ])?;
        let local = load_local_icons(&base.0);
        let samples = local.map(|icon| icon.map(|i| i.get_pixel(0, 0).0));
        assert_eq!(samples, [
            Some([255, 0, 0, 255]), Some([0, 255, 0, 255]), None,
            Some([0, 0, 255, 255]), None, Some([0, 0, 255, 255]),
        ]);
        std::fs::write(base.0.join(ICON_PACKS[0]), b"broken ZIP")?;
        let mut local = load_local_icons(&base.0);
        let (_, supplied) = pixels(|button| local[button as usize].take());
        assert_eq!(supplied, 3);
        Ok(())
    }

    #[test]
    fn s7_pk3_fuzz_skips_bad_optional_metadata_and_draws_fallback() -> anyhow::Result<()> {
        use std::{fs, io::{Cursor, Write}};
        let base = crate::config_input::TestDir::new("malformed-optional-pk3s");
        let archive = |name: &str, data: &[u8]| -> anyhow::Result<Vec<u8>> {
            let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
            writer.start_file(name, zip::write::FileOptions::default())?;
            writer.write_all(data)?;
            Ok(writer.finish()?.into_inner())
        };
        fs::write(base.0.join("pak0.pk3"), archive("retail", b"retail data")?)?;
        let stock_identity = crate::assets::Assets::open(&base.0)?.fingerprint()?;
        let fallback = pixels(|_| None).0;
        let first = base.0.join(ICON_PACKS[0]);
        let second = base.0.join(ICON_PACKS[1]);
        let icon = archive(ICON_FILES[0], &raw_tga([0, 0, 255]))?;
        let assert_fallback = |bytes: &[u8]| -> anyhow::Result<()> {
            fs::write(&first, bytes)?;
            let mut assets = crate::assets::Assets::open(&base.0)?;
            assert_eq!(assets.pack_count(), 1);
            assert_eq!(assets.fingerprint()?, stock_identity);
            assert_eq!(assets.read("retail")?, b"retail data");
            let mut local = load_local_icons(&base.0);
            let (atlas, supplied) = pixels(|button| local[button as usize].take());
            assert_eq!(supplied, 0);
            assert_eq!(atlas, fallback);
            Ok(())
        };

        // Truncate at every byte, including local header, payload and directory.
        for end in 0..icon.len() {
            assert_fallback(&icon[..end])?;
        }
        let mut state = 0x1767_b5d3_u32;
        let mut byte = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        };
        for _ in 0..256 {
            let noise = (0..byte()).map(|_| byte()).collect::<Vec<_>>();
            assert_fallback(&noise)?;
        }

        // Exercise both the six-name icon query and non-icon save metadata.
        for name in [ICON_FILES[0], "optional/metadata.bin"] {
            let sample = archive(name, &raw_tga([0, 0, 255]))?;
            let central = sample.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
            let footer = sample.len() - 22;
            for (at, mask) in [(6, 1), (central + 8, 1), (8, 99), (central + 10, 99)] {
                let mut bad = sample.clone();
                bad[at] = mask;
                assert_fallback(&bad)?;
            }
            // Bounds are checked independently of flags and methods.
            for at in [central + 20, central + 42, footer + 12, footer + 16] {
                let mut bad = sample.clone();
                bad[at..at + 4].copy_from_slice(&0xffff_fffe_u32.to_le_bytes());
                assert_fallback(&bad)?;
            }
            // The tag alone is rejected even when the flag and method claim
            // the member is plaintext. Exercise both central and local TLVs.
            let field = [0x01, 0x99, 7, 0, 2, 0, b'A', b'E', 3, 8, 0];
            let mut bad = sample.clone();
            bad[central + 30..central + 32].copy_from_slice(&11_u16.to_le_bytes());
            bad[footer + 12..footer + 16]
                .copy_from_slice(&((footer - central + field.len()) as u32).to_le_bytes());
            bad.splice(footer..footer, field);
            assert_fallback(&bad)?;

            let mut local = sample;
            local[28..30].copy_from_slice(&11_u16.to_le_bytes());
            local[footer + 16..footer + 20]
                .copy_from_slice(&((central + field.len()) as u32).to_le_bytes());
            let name_end = 30 + name.len();
            local.splice(name_end..name_end, field);
            assert_fallback(&local)?;
        }
        // A bad primary archive must not hide a valid icon in the other pack.
        fs::write(second, icon)?;
        let mut local = load_local_icons(&base.0);
        let (_, supplied) = pixels(|button| local[button as usize].take());
        assert_eq!(supplied, 1);
        Ok(())
    }

    #[test]
    fn s7_tga_accepts_only_bounded_truecolor() {
        let raw = raw_tga([9, 7, 255]);
        assert_eq!(decode_icon(&raw).unwrap().get_pixel(0, 0).0, [255, 7, 9, 255]);
        let mut max = raw[..18].to_vec();
        max[12..16].copy_from_slice(&[0, 2, 0, 2]);
        max.resize(18 + 512 * 512 * 3, 255);
        assert!(decode_icon(&max).is_some());
        max[12] = 1;
        assert!(decode_icon(&max).is_none());
        max[12..16].copy_from_slice(&[0, 0, 1, 0]);
        assert!(decode_icon(&max).is_none());

        let mut mapped = raw[..18].to_vec();
        mapped[1] = 1;
        mapped[2] = 1;
        mapped[5] = 1;
        mapped[7] = 24;
        mapped[16] = 8;
        mapped.extend([9, 7, 255, 0]); // Valid palette image, but not prompt art.
        assert!(decode_icon(&mapped).is_none());
        let mut gray = raw.clone();
        gray[2] = 3;
        gray[16] = 8;
        assert!(decode_icon(&gray).is_none());
        let mut short_color = raw.clone();
        short_color[16] = 16;
        assert!(decode_icon(&short_color).is_none());
        let mut id = raw.clone();
        id[0] = 255;
        assert!(decode_icon(&id).is_none());
    }

    #[test]
    fn s7_tga_fuzzes_random_truncated_and_palette_inputs() {
        let mut state = 0x7d80_d9a5_u32;
        let mut byte = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        };
        let mut raw = raw_tga([4, 5, 6]);
        raw[0] = 3;
        raw.splice(18..18, [7, 8, 9]);
        let mut rle = vec![0; 18];
        rle[2] = 10;
        rle[12] = 3;
        rle[14] = 1;
        rle[16] = 32;
        rle[17] = 8;
        rle.extend([0x81, 1, 2, 3, 255, 0, 4, 5, 6, 255]);
        for valid in [raw, rle.clone()] {
            assert!(decode_icon(&valid).is_some());
            for end in 0..valid.len() {
                assert!(decode_icon(&valid[..end]).is_none());
            }
        }
        let mut footer_cuts_pixels = rle;
        footer_cuts_pixels.extend([22, 0, 0, 0, 0, 0, 0, 0]);
        footer_cuts_pixels.extend(b"TRUEVISION-XFILE.\0");
        assert!(decode_icon(&footer_cuts_pixels).is_none());
        for _ in 0..16_384 {
            let len = usize::from(byte());
            let mut bytes = (0..len).map(|_| byte()).collect::<Vec<_>>();
            let _ = decode_icon(&bytes); // An unwind fails the test.
            if bytes.len() < 18 { continue; }
            // Steer random inputs into the truecolor packet parser as well.
            bytes[0] &= 7;
            bytes[1] = 0;
            bytes[2] = if byte() & 1 == 0 { 2 } else { 10 };
            bytes[12..16].copy_from_slice(&[byte() % 16 + 1, 0, byte() % 16 + 1, 0]);
            bytes[16] = if byte() & 1 == 0 { 24 } else { 32 };
            bytes[17] &= 0x30;
            if let Some(icon) = decode_icon(&bytes) {
                assert!(icon.width() <= SIDE && icon.height() <= SIDE);
            }
            bytes[1] = 1;
            bytes[2] = if byte() & 1 == 0 { 1 } else { 9 };
            bytes[16] = [8, 16, 24, 32][usize::from(byte() & 3)];
            assert!(decode_icon(&bytes).is_none());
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
