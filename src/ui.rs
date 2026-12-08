//! Original archive lettering and artwork shared by menus and gameplay overlays.
use crate::{assets::Assets, bsp, prompts::icons, texture};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use crate::replay::input::{mouse_position};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

pub const INK: Color = Color::new(0.199, 0.043, 0.043, 1.);
pub const SELECTED: Color = Color::new(0.51, 0.11, 0.07, 1.);
pub const PAPER_TEXT: Color = Color::new(0.94, 0.89, 0.78, 1.);

/// Keep gameplay lettering readable above the original reference resolution,
/// while leaving enough horizontal space in small or narrow windows.
pub fn overlay_scale() -> f32 {
    overlay_scale_for(screen_width(), screen_height())
}

pub(crate) fn overlay_scale_for(width: f32, height: f32) -> f32 {
    (height / 900.).max(1.).min(width / 900.).clamp(0.6, 4.)
}

#[derive(Clone, Copy)]
pub struct Canvas {
    scale: f32,
    offset: Vec2,
}
impl Canvas {
    pub fn new(w: f32, h: f32) -> Self {
        let scale = (w / 640.).min(h / 480.).max(0.001);
        Self {
            scale,
            offset: (vec2(w, h) - vec2(640., 480.) * scale) * 0.5,
        }
    }
    pub fn rect(self, r: Rect) -> Rect {
        Rect::new(
            self.offset.x + r.x * self.scale,
            self.offset.y + r.y * self.scale,
            r.w * self.scale,
            r.h * self.scale,
        )
    }
    pub fn pointer(self, p: Vec2) -> Vec2 {
        (p - self.offset) / self.scale
    }
}

pub struct BitmapFont {
    texture: Texture2D,
    metrics: FontMetrics,
    fallback: Option<Rc<BitmapFont>>,
}

pub(crate) struct FontMetrics {
    indices: Vec<i32>,
    glyphs: Vec<Rect>,
    height: f32,
    /// Set for a font that a Windows-1251 (Russian) language pack ships. Its 256-entry table
    /// is then indexed by Windows-1251 byte: each high entry maps the character that byte
    /// decodes to, sorted for lookup. Empty for retail fonts, which are Latin-1 indexed.
    cp1251_slots: Vec<(char, u8)>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontFace {
    Primary,
    Fallback,
}

impl FontMetrics {
    pub(crate) fn load(assets: &mut Assets, name: &str) -> Result<Self> {
        let tokens = bsp::tokens(&String::from_utf8_lossy(
            &assets.read(&format!("fonts/{name}.ritualfont"))?,
        ))?;
        let start = tokens
            .iter()
            .position(|s| s == "indirections")
            .context("Font indirections")?
            + 2;
        let end = tokens[start..]
            .iter()
            .position(|s| s == "}")
            .context("Font end")?
            + start;
        let indices = tokens[start..end]
            .iter()
            .map(|s| s.parse())
            .collect::<std::result::Result<Vec<i32>, _>>()?;
        ensure!(indices.len() == 256, "Invalid bitmap font indirections");
        let start = tokens
            .iter()
            .position(|s| s == "locations")
            .context("Font locations")?
            + 2;
        let mut glyphs = Vec::new();
        let mut i = start;
        while tokens.get(i).is_some_and(|s| s == "{") {
            let values = tokens
                .get(i + 1..i + 5)
                .context("Truncated glyph")?
                .iter()
                .map(|s| s.parse::<f32>())
                .collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(
                values
                    .iter()
                    .all(|n| n.is_finite() && (0. ..=4096.).contains(n)),
                "Invalid glyph"
            );
            glyphs.push(Rect::new(values[0], values[1], values[2], values[3]));
            i += 6;
        }
        ensure!(
            indices
                .iter()
                .all(|&i| i == -1 || (i >= 0 && (i as usize) < glyphs.len())),
            "Invalid glyph reference"
        );
        let path = format!("fonts/{name}.ritualfont");
        let cp1251_slots = if assets.text_encoding(&path) == crate::assets::LegacyTextEncoding::Windows1251 {
            cp1251_slots()
        } else {
            Vec::new()
        };
        Ok(Self {
            indices,
            glyphs,
            cp1251_slots,
            height: tokens
                .get(2)
                .context("Font height")?
                .parse::<f32>()?
                .clamp(1., 128.),
        })
    }
    pub(crate) fn strip_high_placeholders(&mut self) {
        // Asrafel's 128..256 atlas entries are hollow notdef boxes; clear them so
        // non-ASCII characters fall back to courier-14's real Latin-1 glyphs.
        // A Windows-1251 font from a Russian pack is assumed to draw real letters there.
        if !self.cp1251_slots.is_empty() {
            return;
        }
        for index in &mut self.indices[128..] {
            *index = -1;
        }
    }
    pub(crate) fn glyph(&self, c: char) -> Option<Rect> {
        let slot = if self.cp1251_slots.is_empty() || c.is_ascii() {
            c as usize
        } else {
            let found = self.cp1251_slots.binary_search_by_key(&c, |&(c, _)| c).ok()?;
            usize::from(self.cp1251_slots[found].1)
        };
        let i = *self.indices.get(slot)?;
        (i >= 0).then(|| self.glyphs[i as usize])
    }

    pub(crate) fn resolve_glyph(&self, fallback: Option<&Self>, c: char) -> Option<(FontFace, Rect)> {
        let exact = |c| {
            self.glyph(c).map(|rect| (FontFace::Primary, rect)).or_else(|| {
                fallback?.glyph(c).map(|rect| (FontFace::Fallback, rect))
            })
        };
        // Check both atlases before substituting. In particular, keep Latin-1
        // accents from Courier and use them for Hungarian double acutes.
        let mut candidate = Some(c);
        while let Some(c) = candidate {
            if let Some(glyph) = exact(c) {
                return Some(glyph);
            }
            candidate = approximate_glyph(c);
        }
        if !c.is_control() && !c.is_whitespace() {
            return exact('?');
        }
        None
    }

    pub(crate) fn width(&self, fallback: Option<&Self>, text: &str, size: f32) -> f32 {
        text.chars().map(|c| match self.resolve_glyph(fallback, c) {
            Some((FontFace::Primary, glyph)) => glyph.w * 1.,
            Some((FontFace::Fallback, glyph)) => glyph.w * (self.height / fallback.unwrap().height),
            None => 0.,
        }).sum::<f32>() * size / self.height
    }
}

/// Windows-1251 bytes 0x80..=0xff paired with the character each decodes to, sorted by
/// character. The unassigned byte 0x98 decodes to the C1 control U+0098, as on the web.
fn cp1251_slots() -> Vec<(char, u8)> {
    let mut slots: Vec<(char, u8)> = (0x80..=0xff_u8)
        .filter_map(|byte| {
            let bytes = [byte];
            let c = encoding_rs::WINDOWS_1251.decode_without_bom_handling(&bytes).0.chars().next()?;
            Some((c, byte))
        })
        .collect();
    slots.sort_unstable();
    slots
}

fn approximate_glyph(c: char) -> Option<char> {
    Some(match c {
        'Ű' => 'Ü',
        'ű' => 'ü',
        'Ő' => 'Ö',
        'ő' => 'ö',
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ă' | 'Ą' => 'A',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ă' | 'ą' => 'a',
        'Ć' | 'Č' | 'Ç' => 'C',
        'ć' | 'č' | 'ç' => 'c',
        'Ď' | 'Đ' => 'D',
        'ď' | 'đ' => 'd',
        'È' | 'É' | 'Ê' | 'Ë' | 'Ě' | 'Ę' => 'E',
        'è' | 'é' | 'ê' | 'ë' | 'ě' | 'ę' => 'e',
        'Ì' | 'Í' | 'Î' | 'Ï' => 'I',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'Ĺ' | 'Ľ' | 'Ł' => 'L',
        'ĺ' | 'ľ' | 'ł' => 'l',
        'Ñ' | 'Ń' | 'Ň' => 'N',
        'ñ' | 'ń' | 'ň' => 'n',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' => 'O',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
        'Ŕ' | 'Ř' => 'R',
        'ŕ' | 'ř' => 'r',
        'Ś' | 'Š' | 'Ş' | 'Ș' => 'S',
        'ś' | 'š' | 'ş' | 'ș' | 'ß' => 's',
        'Ť' | 'Ţ' | 'Ț' => 'T',
        'ť' | 'ţ' | 'ț' => 't',
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ů' => 'U',
        'ù' | 'ú' | 'û' | 'ü' | 'ů' | 'µ' => 'u',
        'Ý' | 'Ÿ' => 'Y',
        'ý' | 'ÿ' => 'y',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        'ź' | 'ż' | 'ž' => 'z',
        '\u{00a0}' => ' ',
        '’' | '‘' | '‚' => '\'',
        '“' | '”' | '„' => '"',
        '—' | '–' | '−' => '-',
        '¡' => '!',
        '‹' | '«' => '<',
        '›' | '»' => '>',
        'ˇ' | '˘' => '^',
        '˛' | '¸' => ',',
        '˝' | '¨' => '"',
        '˙' => '.',
        '´' => '\'',
        _ => return None,
    })
}

impl BitmapFont {
    pub fn load(assets: &mut Assets, name: &str) -> Result<Self> {
        Ok(Self {
            metrics: FontMetrics::load(assets, name)?,
            texture: load_texture(assets, &format!("gfx/2d/fonts/{name}.tga"))?,
            fallback: None,
        })
    }

    fn glyph(&self, c: char) -> (&Texture2D, Rect, f32) {
        let fallback = self.fallback.as_deref();
        match self.metrics.resolve_glyph(fallback.map(|font| &font.metrics), c) {
            Some((FontFace::Primary, glyph)) => (&self.texture, glyph, 1.),
            Some((FontFace::Fallback, glyph)) => {
                let font = fallback.unwrap();
                (&font.texture, glyph, self.metrics.height / font.metrics.height)
            }
            None => (&self.texture, Rect::default(), 1.),
        }
    }

    pub(crate) fn height(&self) -> f32 { self.metrics.height }

    pub fn width(&self, text: &str, size: f32) -> f32 {
        self.metrics.width(self.fallback.as_deref().map(|font| &font.metrics), text, size)
    }
    pub fn left(&self, text: &str, x: f32, y: f32, size: f32, color: Color) {
        self.left_bounded(text, x, y, size, f32::INFINITY, color);
    }
    pub(crate) fn left_bounded(&self, text: &str, x: f32, y: f32, size: f32, width: f32, color: Color) {
        self.draw(
            Canvas {
                scale: 1.,
                offset: Vec2::ZERO,
            },
            text,
            Rect::new(x, y - size, self.width(text, size).min(width), size),
            size,
            color,
        );
    }
    pub fn draw_left(&self, canvas: Canvas, text: &str, mut r: Rect, size: f32, color: Color) {
        r.w = r.w.min(self.width(text, size));
        self.draw(canvas, text, r, size, color);
    }
    pub fn draw(&self, canvas: Canvas, text: &str, r: Rect, size: f32, color: Color) {
        self.draw_run(canvas, text, r, size, color, false);
    }

    /// The World Map uses Asrafel's small caps in a fixed-height title box.
    /// Courier's lowercase ink sits lower and is taller when scaled by line
    /// height alone. Match the ink band of Asrafel's small caps (about 11 px
    /// high, bottom near y=16) instead. Leave other overlays unchanged.
    pub(crate) fn draw_world_map_title(&self, canvas: Canvas, text: &str, r: Rect, color: Color) {
        self.draw_run(canvas, text, r, r.h, color, true);
    }

    fn draw_run(&self, canvas: Canvas, text: &str, r: Rect, size: f32, color: Color, world_map: bool) {
        let glyph_for = |c| {
            let (texture, glyph, font_scale) = self.glyph(c);
            let font_scale = if world_map && !std::ptr::eq(texture, &self.texture) {
                font_scale * 0.65
            } else {
                font_scale
            };
            (texture, glyph, font_scale)
        };
        let glyphs = text.chars().map(|c| {
            let (texture, glyph, font_scale) = glyph_for(c);
            LineGlyph::letter(texture, glyph, font_scale, color)
        });
        draw_line(canvas, r, size, self.metrics.height, world_map, glyphs);
    }
}

#[derive(Clone, Copy)]
struct LineGlyph<'a> {
    texture: &'a Texture2D,
    source: Rect,
    size: Vec2,
    inset: Vec2,
    advance: f32,
    color: Color,
    icon: bool,
}

impl<'a> LineGlyph<'a> {
    fn letter(texture: &'a Texture2D, source: Rect, scale: f32, color: Color) -> Self {
        Self {
            texture, source, size: source.size() * scale, inset: Vec2::ZERO,
            advance: source.w * scale, color, icon: false,
        }
    }

    fn icon(atlas: &'a icons::Atlas, button: icons::Button, height: f32) -> Self {
        let (texture, source) = atlas.glyph(button);
        let side = height * 0.94;
        let advance = height * 0.98;
        Self {
            texture, source, size: Vec2::splat(side),
            inset: vec2((advance - side) * 0.5, (height - side) * 0.5),
            advance, color: WHITE, icon: true,
        }
    }
}

fn draw_line<'a>(
    canvas: Canvas, r: Rect, size: f32, height: f32, left: bool,
    glyphs: impl Iterator<Item = LineGlyph<'a>> + Clone,
) {
    let (width, has_icons) = glyphs.clone().fold((0., false), |(w, icons), glyph| {
        (w + glyph.advance, icons || (glyph.icon && glyph.size.x > 0.))
    });
    let scale = (size / height).min(r.w / width.max(1.));
    let x = if left { r.x } else { r.x + (r.w - width * scale) * 0.5 };
    let y = r.y + (r.h - height * scale) * 0.5;
    let draw_layer = |glyphs, icons: bool| {
        let mut x = x;
        for glyph in glyphs {
            let glyph: LineGlyph<'_> = glyph;
            if glyph.icon == icons && glyph.size.x > 0. && glyph.size.y > 0. {
                let position = vec2(x, y) + glyph.inset * scale;
                let dest = canvas.rect(Rect::new(position.x, position.y, glyph.size.x * scale, glyph.size.y * scale));
                draw_texture_ex(
                    glyph.texture,
                    dest.x,
                    dest.y,
                    glyph.color,
                    DrawTextureParams {
                        dest_size: Some(dest.size()),
                        source: Some(glyph.source),
                        ..Default::default()
                    },
                );
            }
            x += glyph.advance * scale;
        }
    };
    if has_icons {
        // The cells don't overlap. Submit all icons from one atlas together,
        // rather than switching texture at every text/icon boundary.
        draw_layer(glyphs.clone(), false);
        draw_layer(glyphs, true);
    } else {
        draw_layer(glyphs, false);
    }
}

/// A font view for actual control hints. Ordinary labels, subtitle prose and
/// keyboard/mouse strings keep the unmodified font path.
pub(crate) struct PromptFont<'a> {
    font: &'a BitmapFont,
    atlas: Option<&'a icons::Atlas>,
}

impl PromptFont<'_> {
    pub(crate) fn width(&self, text: &str, size: f32) -> f32 {
        if self.atlas.is_none() {
            return self.font.width(text, size);
        }
        icons::segments(text).map(|segment| match segment {
            icons::Segment::Text(text) => self.font.width(text, size),
            icons::Segment::Icon(_) => size * 0.98,
        }).sum()
    }

    pub(crate) fn draw(&self, canvas: Canvas, text: &str, r: Rect, size: f32, color: Color) {
        self.draw_prompt(canvas, text, r, size, color, false);
    }

    fn draw_prompt(&self, canvas: Canvas, text: &str, r: Rect, size: f32, color: Color, shadow: bool) {
        let Some(atlas) = self.atlas else {
            self.font.draw(canvas, text, r, size, color);
            return;
        };
        let height = self.font.height();
        let glyphs = icons::segments(text).flat_map(|segment| {
            let (text, icon) = match segment {
                icons::Segment::Text(text) => (text, None),
                icons::Segment::Icon(button) => {
                    let mut icon = LineGlyph::icon(atlas, button, height);
                    if shadow {
                        // Icon art already has its own edge. Leave its space in the text shadow.
                        icon.size = Vec2::ZERO;
                    }
                    ("", Some(icon))
                }
            };
            text.chars().map(|c| {
                let (texture, glyph, scale) = self.font.glyph(c);
                LineGlyph::letter(texture, glyph, scale, color)
            }).chain(icon)
        });
        draw_line(canvas, r, size, height, false, glyphs);
    }

    pub(crate) fn draw_left(&self, canvas: Canvas, text: &str, mut r: Rect, size: f32, color: Color) {
        r.w = r.w.min(self.width(text, size));
        self.draw(canvas, text, r, size, color);
    }

    pub(crate) fn center(&self, text: &str, r: Rect, size: f32, color: Color) {
        self.draw(Canvas { scale: 1., offset: Vec2::ZERO }, text, r, size, color);
    }

    pub(crate) fn left(&self, text: &str, x: f32, y: f32, size: f32, color: Color) {
        self.center(text, Rect::new(x, y - size, self.width(text, size), size), size, color);
    }

    pub(crate) fn label(&self, text: &str, x: f32, y: f32, size: f32, color: Color) {
        let r = Rect::new(x + 1., y + 1. - size, self.width(text, size), size);
        self.draw_prompt(Canvas { scale: 1., offset: Vec2::ZERO }, text, r, size, BLACK, true);
        self.left(text, x, y, size, color);
    }
}

pub fn load_texture(assets: &mut Assets, path: &str) -> Result<Texture2D> {
    let im = texture::decode(assets, path)?;
    let tex = crate::texture::upload_rgba8(im.width, im.height, &im.pixels);
    tex.set_filter(FilterMode::Linear);
    Ok(tex)
}

pub struct Ui {
    resource: crate::render_snapshot::RenderVisit,
    pub font: BitmapFont,
    pub body: BitmapFont,
    pub courier: Rc<BitmapFont>,
    prompt_atlas: Option<icons::Atlas>,
    left: Texture2D,
    right: Texture2D,
    talk: Texture2D,
    plaque: [Texture2D; 2],
    backdrop: Texture2D,
    pause: Texture2D,
    cursor: Texture2D,
    arrow: Texture2D,
}
thread_local! { static SHARED: RefCell<Weak<Ui>> = const { RefCell::new(Weak::new()) }; }
impl Ui {
    pub fn load(assets: &mut Assets) -> Result<Rc<Self>> {
        if let Some(ui) = SHARED.with(|s| s.borrow().upgrade()) {
            return Ok(ui);
        }
        let courier = Rc::new(BitmapFont::load(assets, "courier-14")?);
        let mut font = BitmapFont::load(assets, "asrafel")?;
        font.metrics.strip_high_placeholders();
        font.fallback = Some(Rc::clone(&courier));
        let mut body = BitmapFont::load(assets, "verdana-12")?;
        // Verdana lacks Latin-1 letters and Asrafel's 128..256 entries are hollow boxes;
        // courier-14 has real Latin-1 glyphs for localized text.
        body.fallback = Some(Rc::clone(&courier));
        let ui = Rc::new(Self {
            resource: Default::default(),
            font,
            body,
            courier,
            prompt_atlas: crate::preferences::Preferences::vita_emulation().then(|| icons::Atlas::load(&assets.base)),
            left: load_texture(assets, "ui/dialog/leftframe.tga")?,
            right: load_texture(assets, "ui/dialog/rightframe.tga")?,
            talk: load_texture(assets, "gfx/2d/talkmenu.tga")?,
            plaque: [
                load_texture(assets, "ui/buttons/plaque.tga")?,
                load_texture(assets, "ui/buttons/plaque_hover.tga")?,
            ],
            backdrop: load_texture(assets, "gfx/2d/backtile.tga")?,
            pause: load_texture(assets, "ui/pausewatch/pausewatch.tga")?,
            cursor: load_texture(assets, "gfx/2d/mouse_arrow.tga")?,
            arrow: load_texture(assets, "ui/control/hslider_next.tga")?,
        });
        SHARED.with(|s| *s.borrow_mut() = Rc::downgrade(&ui));
        Ok(ui)
    }
    pub(crate) fn resource_id(&self) -> u64 { self.resource.id() }
    /// The weak registry and all texture owners stay on the graphics thread.
    pub(crate) fn resolve_resource(id: u64) -> Option<Rc<Self>> {
        SHARED.with(|s| s.borrow().upgrade()).filter(|ui| ui.resource_id() == id)
    }
    pub fn panel(&self, r: Rect) {
        nine(&self.left, Rect::new(r.x, r.y, r.w * 0.5, r.h), 16.);
        nine(
            &self.right,
            Rect::new(r.x + r.w * 0.5, r.y, r.w * 0.5, r.h),
            16.,
        );
    }
    pub fn dialog(&self, r: Rect) {
        nine(&self.talk, r, 16.);
    }
    pub fn plaque(&self, r: Rect, selected: bool) {
        nine(&self.plaque[selected as usize], r, 16.);
    }
    pub fn tile(&self, r: Rect) {
        let size = 96.;
        for y in 0..(r.h / size).ceil() as usize {
            for x in 0..(r.w / size).ceil() as usize {
                let w = (r.w - x as f32 * size).min(size);
                let h = (r.h - y as f32 * size).min(size);
                draw_texture_ex(
                    &self.backdrop,
                    r.x + x as f32 * size,
                    r.y + y as f32 * size,
                    WHITE,
                    DrawTextureParams {
                        dest_size: Some(vec2(w, h)),
                        source: Some(Rect::new(0., 0., w / size * 64., h / size * 64.)),
                        ..Default::default()
                    },
                );
            }
        }
    }
    pub fn center(&self, text: &str, r: Rect, size: f32, color: Color) {
        self.font.draw(
            Canvas {
                scale: 1.,
                offset: Vec2::ZERO,
            },
            text,
            r,
            size,
            color,
        );
    }
    pub fn label(&self, text: &str, x: f32, y: f32, size: f32, color: Color) {
        self.font.left(text, x + 1., y + 1., size, BLACK);
        self.font.left(text, x, y, size, color);
    }
    pub fn fit_label(&self, text: &str, x: f32, y: f32, size: f32, width: f32, color: Color) {
        self.label(
            text,
            x,
            y,
            size * (width / self.font.width(text, size).max(1.)).min(1.),
            color,
        );
    }
    pub(crate) fn prompt(&self, enabled: bool) -> PromptFont<'_> {
        PromptFont { font: &self.font, atlas: self.prompt_atlas.as_ref().filter(|_| enabled) }
    }
    pub(crate) fn prompt_body(&self, enabled: bool) -> PromptFont<'_> {
        PromptFont { font: &self.body, atlas: self.prompt_atlas.as_ref().filter(|_| enabled) }
    }
    pub fn toast(&self, text: &str, y: f32) {
        self.toast_prompt(text, y, false);
    }
    pub(crate) fn toast_prompt(&self, text: &str, y: f32, icons: bool) {
        let font = self.prompt(icons);
        let s = overlay_scale();
        let size = 22. * s;
        let w = (font.width(text, size) + 56. * s)
            .min(760. * s).min(screen_width() - 32. * s);
        let mut rows = crate::story::wrap(text, w - 44. * s, |t| font.width(t, size));
        if rows.len() > 4 {
            rows.truncate(4);
            let last = rows.last_mut().unwrap();
            while font.width(&format!("{last}..."), size) > w - 44. * s && !last.is_empty() {
                last.pop();
            }
            last.push_str("...");
        }
        let height = (18. + 26. * rows.len().max(1) as f32) * s;
        let y = y.clamp(12. * s, (screen_height() - height - 12. * s).max(12. * s));
        let r = Rect::new((screen_width() - w) * 0.5, y, w, height);
        self.dialog(r);
        for (i, row) in rows.iter().enumerate() {
            font.center(row, Rect::new(r.x + 22. * s, r.y + (8. + i as f32 * 26.) * s,
                r.w - 44. * s, 26. * s), size, WHITE);
        }
    }
    pub fn paused(&self, prompt: &str, icons: bool) {
        let s = (screen_height() / 600.).clamp(0.7, 1.5 * overlay_scale());
        draw_texture_ex(
            &self.pause,
            screen_width() * 0.5 - 48. * s,
            22. * s,
            WHITE,
            DrawTextureParams {
                dest_size: Some(vec2(96., 96.) * s),
                ..Default::default()
            },
        );
        self.center(
            "Paused",
            Rect::new(screen_width() * 0.5 - 80. * s, 126. * s, 160. * s, 28. * s),
            26. * s,
            PAPER_TEXT,
        );
        self.prompt(icons).center(
            prompt,
            Rect::new(screen_width() * 0.5 - 180. * s, 158. * s, 360. * s, 24. * s),
            20. * s,
            PAPER_TEXT,
        );
    }
    pub fn marker(&self, r: Rect) {
        draw_texture_ex(
            &self.arrow,
            r.x,
            r.y,
            WHITE,
            DrawTextureParams {
                dest_size: Some(r.size()),
                ..Default::default()
            },
        );
    }
    pub fn cursor(&self) {
        let p = mouse_position();
        let scale = (screen_height() / 600.).clamp(0.75, 2.);
        draw_texture_ex(
            &self.cursor,
            p.0,
            p.1,
            WHITE,
            DrawTextureParams {
                dest_size: Some(
                    vec2(24., 24. * self.cursor.height() / self.cursor.width()) * scale,
                ),
                ..Default::default()
            },
        );
    }
}
fn nine(t: &Texture2D, r: Rect, b: f32) {
    let dx = b.min(r.w * 0.25);
    let dy = b.min(r.h * 0.25);
    let sx = [0., b, t.width() - b, t.width()];
    let sy = [0., b, t.height() - b, t.height()];
    let x = [r.x, r.x + dx, r.right() - dx, r.right()];
    let y = [r.y, r.y + dy, r.bottom() - dy, r.bottom()];
    for row in 0..3 {
        for col in 0..3 {
            draw_texture_ex(
                t,
                x[col],
                y[row],
                WHITE,
                DrawTextureParams {
                    dest_size: Some(vec2(x[col + 1] - x[col], y[row + 1] - y[row])),
                    source: Some(Rect::new(
                        sx[col],
                        sy[row],
                        sx[col + 1] - sx[col],
                        sy[row + 1] - sy[row],
                    )),
                    ..Default::default()
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn synthetic_font(cp1251: bool) -> FontMetrics {
        // Glyph i sits at x = i, so a resolved rectangle names its table slot.
        FontMetrics {
            indices: (0..256).collect(),
            glyphs: (0..256).map(|i| Rect::new(i as f32, 0., 8., 12.)).collect(),
            height: 12.,
            cp1251_slots: if cp1251 { cp1251_slots() } else { Vec::new() },
        }
    }

    #[test]
    fn cp1251_pack_fonts_index_cyrillic_by_code_page_byte() {
        let slots = cp1251_slots();
        assert_eq!(slots.len(), 128);
        let font = synthetic_font(true);
        let slot = |c| font.glyph(c).map(|r| r.x as u32);
        for (i, c) in ('А'..='я').enumerate() {
            assert_eq!(slot(c), Some(0xc0 + i as u32), "{c:?}");
        }
        assert_eq!((slot('Ё'), slot('ё')), (Some(0xa8), Some(0xb8)));
        assert_eq!((slot('…'), slot('A'), slot('«')), (Some(0x85), Some(0x41), Some(0xab)));
        // Latin-1 letters whose byte holds a Cyrillic letter are not drawn from it.
        assert_eq!(slot('À'), None);
        let mut menu = synthetic_font(true);
        menu.strip_high_placeholders();
        assert_eq!(menu.glyph('Ж').map(|r| r.x as u32), Some(0xc6));
    }

    #[test]
    fn latin1_fonts_do_not_draw_cyrillic_from_latin_slots() {
        // Retail fonts have a Latin-1 indexed table, so Cyrillic text from a pack without
        // its own fonts falls back to '?', never to an unrelated Latin-1 letter.
        let font = synthetic_font(false);
        let question = font.resolve_glyph(None, '?');
        for c in "АлисаЖЁё".chars() {
            assert_eq!(font.glyph(c), None, "{c:?}");
            assert_eq!(font.resolve_glyph(None, c), question, "{c:?}");
        }
        assert_eq!(font.glyph('À').map(|r| r.x as u32), Some(0xc0));
    }

    #[test]
    fn retail_fonts_keep_exact_latin1_and_cover_central_european_letters() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else {
            eprintln!("Skipping retail font check without ALICE_BASE_DIR");
            return Ok(());
        };
        let mut assets = Assets::open(Path::new(&base))?;
        let body = FontMetrics::load(&mut assets, "verdana-12")?;
        let courier = FontMetrics::load(&mut assets, "courier-14")?;
        let mut menu = FontMetrics::load(&mut assets, "asrafel")?;
        menu.strip_high_placeholders();

        for primary in [&body, &menu] {
            for c in "ëïéàèìòùáíóúý".chars() {
                let expected = courier.glyph(c).with_context(|| format!("Missing exact Courier glyph for {c:?}"))?;
                assert!(expected.w > 0. && expected.h > 0.);
                assert_eq!(primary.resolve_glyph(Some(&courier), c), Some((FontFace::Fallback, expected)));
            }
            for (original, approximation) in "čďěňřšťůžőűłńśźżČĎĚŇŘŠŤŮŽŐŰŁŃŚŹŻ"
                .chars().zip("cdenrstuzöülnszzCDENRSTUZÖÜLNSZZ".chars())
            {
                let actual = primary.resolve_glyph(Some(&courier), original);
                assert!(actual.is_some(), "Missing fallback for {original:?}");
                assert_eq!(actual, primary.resolve_glyph(Some(&courier), approximation), "{original:?}");
            }
            let missing = primary.resolve_glyph(Some(&courier), '?');
            for c in crate::story::WINDOWS_1250_HIGH.into_iter().filter(|c| c.is_alphabetic()) {
                let actual = primary.resolve_glyph(Some(&courier), c);
                assert!(actual.is_some_and(|(_, r)| r.w > 0. && r.h > 0.), "Missing letter {c:?}");
                assert_ne!(actual, missing, "Generic fallback for {c:?}");
            }
        }
        Ok(())
    }
}
