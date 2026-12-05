//! The 640x480 World Map composition from the original PC loader. Only the
//! layout is built in. Every pixel comes from the mounted game archives.
use crate::{assets::Assets, ui::{Canvas, Ui}};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use std::rc::Rc;

const TILES: [Placement; 6] = [
    ("worldmapa", [0., 0., 256., 256.]),
    ("worldmapb", [256., 0., 256., 256.]),
    ("worldmapc", [512., 0., 128., 256.]),
    ("worldmapd", [0., 256., 256., 224.]),
    ("worldmape", [256., 256., 256., 224.]),
    ("worldmapf", [512., 256., 128., 224.]),
];
type Placement = (&'static str, [f32; 4]);

// The PC draws these opaque/faded regions OVER the badges for chapters the
// player has not reached. Chapter one never has a cover.
const COVERS: [(u8, Placement); 13] = [
    (2, ("region2_1", [107., 210., 256., 256.])),
    (2, ("region2_2", [363., 210., 256., 256.])),
    (3, ("region3", [97., 223., 128., 128.])),
    (4, ("region4_1", [14., 207., 64., 128.])),
    (4, ("region4_2", [78., 116., 256., 256.])),
    (5, ("region5", [13., 36., 256., 256.])),
    (6, ("region6_1", [13., 16., 256., 128.])),
    (6, ("region6_2", [269., 16., 64., 128.])),
    (7, ("region7", [269., 158., 256., 256.])),
    (8, ("region8_1", [372., 210., 256., 256.])),
    (8, ("region8_2", [372., 10., 256., 200.])),
    (9, ("region9_1", [349., 16., 256., 256.])),
    (9, ("region9_2", [222., 16., 128., 256.])),
];
const BADGES: [[f32; 2]; 9] = [
    [20., 318.], [237., 354.], [69., 225.], [179., 188.], [23., 135.],
    [76., 1.], [285., 219.], [495., 243.], [430., 40.],
];
const INDICATOR: [f32; 4] = [370., 401., 256., 64.];
const LIGHTS: [f32; 9] = [426., 444., 462., 479., 496., 514., 532., 550., 567.];
const TITLE_INK: Color = Color::new(0.10, 0.04, 0.04, 1.);

#[derive(Debug, PartialEq)]
struct Destination<'a> {
    chapter: u8,
    scale: f32,
    title: &'a str,
}

fn destination<'a>(list: &'a str, map: &str) -> Option<Destination<'a>> {
    list.lines().find_map(|line| {
        let (header, quoted) = line.split_once('"')?;
        let (title, _) = quoted.split_once('"')?;
        let mut words = header.split_whitespace();
        let chapter: u8 = words.next()?.parse().ok()?;
        let scale: f32 = words.next()?.parse().ok()?;
        let name = words.next()?;
        (name.eq_ignore_ascii_case(map)
            && (1..=9).contains(&chapter)
            && (0.25..=2.).contains(&scale)
            && !title.trim().is_empty())
            .then_some(Destination { chapter, scale, title })
    })
}

fn light_count(done: u32) -> usize {
    LIGHTS.len() * done.min(super::STEPS) as usize / super::STEPS as usize
}

// These original sprites are at most 256x256. Keep a damaged/replaced asset
// from requesting scene-sized staging memory on a low-memory transition.
fn sprite(assets: &mut Assets, stem: &str) -> Result<Texture2D> {
    let path = format!("ui/worldmap/{stem}.tga");
    let bytes = assets.read_limited(&path, 512 * 1024)?;
    let size = bytes.get(12..16).context("Truncated World Map TGA")?;
    let w = u16::from_le_bytes([size[0], size[1]]);
    let h = u16::from_le_bytes([size[2], size[3]]);
    ensure!((1..=256).contains(&w) && (1..=256).contains(&h), "Invalid World Map sprite dimensions: {path}");
    let pixels = image::load_from_memory_with_format(&bytes, image::ImageFormat::Tga)
        .with_context(|| path.clone())?
        .into_rgba8();
    let tex = crate::texture::upload_rgba8(w, h, pixels.as_raw());
    tex.set_filter(FilterMode::Linear);
    Ok(tex)
}

struct Layer {
    texture: Texture2D,
    rect: [f32; 4],
    alpha: f32,
}

impl Layer {
    fn load(assets: &mut Assets, stem: &str, rect: [f32; 4], alpha: f32) -> Result<Self> {
        Ok(Self { texture: sprite(assets, stem)?, rect, alpha })
    }

    fn draw(&self, canvas: Canvas) {
        draw(&self.texture, canvas, self.rect, self.alpha);
    }
}

fn draw(texture: &Texture2D, canvas: Canvas, [x, y, w, h]: [f32; 4], alpha: f32) {
    let rect = canvas.rect(Rect::new(x, y, w, h));
    draw_texture_ex(texture, rect.x, rect.y, Color::new(1., 1., 1., alpha),
        DrawTextureParams { dest_size: Some(rect.size()), ..Default::default() });
}

pub(super) struct WorldMap {
    layers: Vec<Layer>,
    glow: Texture2D,
    title: Option<(String, f32)>,
    ui: Rc<Ui>,
}

impl WorldMap {
    pub(super) fn load(assets: &mut Assets, map: &str, ui: &Rc<Ui>) -> Result<Self> {
        let list = assets.read_limited("ui/maplist.scr", 64 * 1024)?;
        // Unlike dialogue, maplist uses quotes as a field delimiter. Decode
        // without typography normalization so quotes inside a title stay intact.
        let list = std::str::from_utf8(&list).map_or_else(
            |_| encoding_rs::WINDOWS_1252.decode_without_bom_handling(&list).0,
            |s| s.trim_start_matches('\u{feff}').into(),
        );
        let entry = destination(&list, map);
        let mut layers = Vec::with_capacity(TILES.len() + BADGES.len() + COVERS.len() + 1);
        for (stem, rect) in TILES {
            layers.push(Layer::load(assets, stem, rect, 1.)?);
        }
        if let Some(entry) = &entry {
            for (i, &[x, y]) in BADGES.iter().take(usize::from(entry.chapter)).enumerate() {
                let badge = i + 1;
                let alpha = if badge == usize::from(entry.chapter) { 1. } else { 0.5 };
                layers.push(Layer::load(assets, &format!("zone_{badge}"), [x, y, 128., 128.], alpha)?);
            }
            for (chapter, (stem, rect)) in COVERS {
                if chapter > entry.chapter {
                    layers.push(Layer::load(assets, stem, rect, 1.)?);
                }
            }
        }
        layers.push(Layer::load(assets, "indicator", INDICATOR, 1.)?);
        Ok(Self {
            layers,
            glow: sprite(assets, "indicator_glow")?,
            title: entry.map(|d| (d.title.to_owned(), d.scale)),
            ui: Rc::clone(ui),
        })
    }

    pub(super) fn draw(&self, done: u32) {
        let canvas = Canvas::new(screen_width(), screen_height());
        for layer in &self.layers {
            layer.draw(canvas);
        }
        for &x in &LIGHTS[..light_count(done)] {
            draw(&self.glow, canvas, [x, 418., 16., 16.], 1.);
        }
        if let Some((title, scale)) = &self.title {
            let size = self.ui.font.height() * scale;
            self.ui.font.draw_world_map_title(canvas, title, Rect::new(400., 440., 240., size), TITLE_INK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_quoted_localized_titles_and_rejects_bad_rows() {
        let script = "// comment \"ignored\"\n0 0.9 bad \"Zero\"\n9 NaN bad \"Bad scale\"\n2 0.9 fortress2 \"Derrière le mur\"\r\n";
        assert_eq!(destination(script, "Fortress2"), Some(Destination { chapter: 2, scale: 0.9, title: "Derrière le mur" }));
        assert_eq!(destination(script, "bad"), None);
        assert_eq!(destination(script, "fortress"), None);
    }

    #[test]
    fn destination_lights_are_bounded_and_do_not_fill_early() {
        assert_eq!((0..=super::super::STEPS).map(light_count).collect::<Vec<_>>(), [0, 1, 3, 4, 6, 7, 9]);
        assert_eq!(light_count(u32::MAX), 9);
        assert!(LIGHTS.iter().all(|x| (INDICATOR[0]..INDICATOR[0] + INDICATOR[2] - 16.).contains(x)));
    }
}
