//! Menu art drawn from `scripts/ui.shader`: every stage of a shader, with its blend,
//! `rgbGen`/`alphaGen wave` (sin, noise, ...), `tcMod scroll`, `tcMod rotate` and `animMap`.
//! The waves are the level renderer's (`materials::Wave`, `materials::wave_table`). Each stage is
//! one 2D quad (two to four for a scrolling stage). The art lookup lowercases its name, one
//! small `String` per call, as the old menu art did.
use super::*;
use crate::materials::{Blend, TcMod, Wave};
use macroquad::miniquad::{PipelineParams, ShaderSource};

/// Shaders whose stage animation stays off until a retail capture checks it. `deleteconfirm`
/// rotates its "Delete? yes no" art 20 degrees a second, which would move the words off the
/// DeleteYES and DeleteNO hit boxes the save screen places over them.
const HELD_STILL: [&str; 1] = ["ui/loadgame/deleteconfirm"];

#[derive(Clone, Debug)]
pub(super) struct ArtStage {
    /// Texture keys (lowercase image paths); more than one for `animMap`.
    pub(super) images: Vec<String>,
    pub(super) fps: f32,
    pub(super) blend: Blend,
    pub(super) rgb: Option<Wave>,
    pub(super) alpha: Option<Wave>,
    /// `tcMod scroll`, texture widths per second.
    pub(super) scroll: Vec2,
    /// `tcMod rotate`, degrees per second.
    pub(super) rotate: f32,
}

/// One stage's values at a given time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct StageFrame {
    pub(super) rgb: f32,
    pub(super) alpha: f32,
    /// Texture offset in `[0, 1)` on each axis.
    pub(super) scroll: Vec2,
    /// Radians, clockwise on screen.
    pub(super) angle: f32,
    pub(super) image: usize,
}

impl ArtStage {
    pub(super) fn still(image: String) -> Self {
        Self {
            images: vec![image],
            fps: 0.,
            blend: Blend::Alpha,
            rgb: None,
            alpha: None,
            scroll: Vec2::ZERO,
            rotate: 0.,
        }
    }
    /// Retail clamps both generators to `[0, 1]`: `wave sin .7 .35` breathes between 0.35 and 1,
    /// and `wave noise 0 1` flickers between dark and full.
    pub(super) fn frame(&self, time: f32) -> StageFrame {
        let sample = |w: &Option<Wave>| w.as_ref().map_or(1., |w| w.sample(time).clamp(0., 1.));
        StageFrame {
            rgb: sample(&self.rgb),
            alpha: sample(&self.alpha),
            scroll: vec2((self.scroll.x * time).rem_euclid(1.), (self.scroll.y * time).rem_euclid(1.)),
            angle: (self.rotate * time).rem_euclid(360.).to_radians(),
            image: if self.images.len() > 1 && self.fps > 0. {
                (time.max(0.) * self.fps) as usize % self.images.len()
            } else {
                0
            },
        }
    }
    /// Whether the stage draws at `fade`. A `Filter` or `DoubleFilter` stage multiplies the
    /// framebuffer by the texture, and a vertex colour cannot fade that toward "no change"
    /// (`lerp(1, tex, fade)`): at fade 0 the texture would still darken. Such a stage is skipped
    /// below full fade. Only `ui/credits/bill` uses `Filter` today, at fade 1.
    pub(super) fn draws_at(&self, fade: f32) -> bool {
        fade >= 1. || !matches!(self.blend, Blend::Filter | Blend::DoubleFilter)
    }
    /// The vertex colour for this frame. Blends that ignore the source alpha carry the
    /// caller's fade in the colour instead; filter stages are drawn only at full fade
    /// ([`ArtStage::draws_at`]).
    pub(super) fn color(&self, frame: StageFrame, fade: f32) -> Color {
        match self.blend {
            Blend::Add | Blend::ColorAdd => {
                let c = frame.rgb * frame.alpha * fade;
                Color::new(c, c, c, 1.)
            }
            Blend::Filter | Blend::DoubleFilter => Color::new(frame.rgb, frame.rgb, frame.rgb, 1.),
            _ => Color::new(frame.rgb, frame.rgb, frame.rgb, frame.alpha * fade),
        }
    }
}

/// The stages of menu art `name`. A shader stage is kept when its image exists; a name with no
/// usable stage draws `fallback` as one plain alpha-blended stage.
pub(super) fn stages(
    name: &str,
    spec: Option<&crate::texture::MaterialSpec>,
    exists: impl Fn(&str) -> bool,
    fallback: impl FnOnce() -> Option<String>,
) -> Vec<ArtStage> {
    let still = HELD_STILL.contains(&name);
    let stages = spec
        .into_iter()
        .flat_map(|s| &s.stages)
        .filter_map(|stage| {
            let images = stage
                .images
                .iter()
                .map(|i| i.to_ascii_lowercase())
                .filter(|i| exists(i))
                .collect::<Vec<_>>();
            if images.is_empty() {
                return None;
            }
            let mut out = ArtStage::still(String::new());
            out.images = images;
            out.fps = stage.fps;
            out.blend = stage.blend;
            if !still {
                out.rgb = stage.rgb.clone();
                out.alpha = stage.alpha.clone();
                for m in &stage.mods {
                    match m {
                        TcMod::Scroll(v) => out.scroll += *v,
                        TcMod::Rotate(deg) => out.rotate += *deg,
                        _ => (),
                    }
                }
            } else {
                out.fps = 0.;
            }
            Some(out)
        })
        .collect::<Vec<_>>();
    if stages.is_empty() {
        fallback().map(ArtStage::still).into_iter().collect()
    } else {
        stages
    }
}

/// Splits one texture axis scrolled by `offset` into the two spans that tile it:
/// `(texture start, length, destination start)`, all as fractions.
pub(super) fn scroll_spans(offset: f32) -> [(f32, f32, f32); 2] {
    [(offset, 1. - offset, 0.), (0., offset, 1. - offset)]
}

/// One material per blend that is not the default alpha blend, built once with the menu.
#[derive(Default)]
pub(super) struct BlendMaterials(BTreeMap<usize, Material>);
impl BlendMaterials {
    pub(super) fn load<'a>(stages: impl Iterator<Item = &'a ArtStage>) -> Result<Self> {
        let mut out = BTreeMap::new();
        for stage in stages {
            let index = crate::render::blend_index(stage.blend);
            if default_blend(stage.blend) || out.contains_key(&index) {
                continue;
            }
            let Some(blend) = crate::render::blend(index) else { continue };
            // The save screen's sources: one shader program, one pipeline per blend.
            let material = crate::frame_profile::load_material(
                ShaderSource::Glsl { vertex: save_screen::VERTEX, fragment: save_screen::FRAGMENT },
                MaterialParams {
                    pipeline_params: PipelineParams { color_blend: Some(blend), ..Default::default() },
                    ..Default::default()
                },
            )
            .map_err(|e| anyhow::anyhow!("Menu blend material: {e:?}"))?;
            out.insert(index, material);
        }
        Ok(Self(out))
    }
    pub(super) fn bind(&self, blend: Blend) -> bool {
        match self.0.get(&crate::render::blend_index(blend)) {
            Some(material) if !default_blend(blend) => {
                gl_use_material(material);
                true
            }
            _ => false,
        }
    }
}
/// The menu draws opaque and alpha stages with the stock alpha pipeline, as it always did.
fn default_blend(blend: Blend) -> bool {
    matches!(blend, Blend::Alpha | Blend::Opaque)
}

impl Menu {
    /// Draws every stage of menu art `name` over `rect`, `fade` scaling its opacity.
    pub(super) fn art(&self, canvas: Canvas, name: &str, rect: Rect, fade: f32) {
        let Some(stages) = self.arts.get(&name.to_ascii_lowercase()) else { return };
        let time = get_time() as f32;
        let dest = canvas.rect(rect);
        for stage in stages.iter().filter(|stage| stage.draws_at(fade)) {
            let frame = stage.frame(time);
            let Some(texture) = self.textures.get(&stage.images[frame.image]) else { continue };
            let bound = self.blends.bind(stage.blend);
            draw_stage(texture, dest, stage.color(frame, fade), frame);
            if bound {
                gl_use_default_material();
            }
        }
    }
    /// The first image of menu art `name`, for callers that crop it themselves.
    pub(super) fn first_texture(&self, name: &str) -> Option<&Texture2D> {
        self.arts
            .get(&name.to_ascii_lowercase())
            .and_then(|stages| stages.first())
            .and_then(|stage| self.textures.get(&stage.images[0]))
    }
}

fn draw_stage(texture: &Texture2D, dest: Rect, color: Color, frame: StageFrame) {
    let size = vec2(texture.width(), texture.height());
    if frame.scroll == Vec2::ZERO {
        draw_texture_ex(
            texture,
            dest.x,
            dest.y,
            color,
            DrawTextureParams {
                dest_size: Some(dest.size()),
                rotation: frame.angle,
                ..Default::default()
            },
        );
        return;
    }
    // A scrolled texture wraps: draw it as up to four tiles instead of relying on a repeat
    // sampler, which the menu's clamped textures do not have.
    for (u, w, x) in scroll_spans(frame.scroll.x) {
        for (v, h, y) in scroll_spans(frame.scroll.y) {
            if w <= 0. || h <= 0. {
                continue;
            }
            draw_texture_ex(
                texture,
                dest.x + x * dest.w,
                dest.y + y * dest.h,
                color,
                DrawTextureParams {
                    dest_size: Some(vec2(w * dest.w, h * dest.h)),
                    source: Some(Rect::new(u * size.x, v * size.y, w * size.x, h * size.y)),
                    ..Default::default()
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui_shader() -> Option<BTreeMap<String, crate::texture::MaterialSpec>> {
        let base = std::env::var_os("ALICE_BASE_DIR")?;
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base)).ok()?;
        let text = assets.read("scripts/ui.shader").ok()?;
        Some(crate::materials::parse(&String::from_utf8_lossy(&text)).unwrap())
    }
    fn stock(specs: &BTreeMap<String, crate::texture::MaterialSpec>, name: &str) -> Vec<ArtStage> {
        stages(name, specs.get(name), |_| true, || None)
    }

    #[test]
    fn filter_stages_draw_only_at_full_fade() {
        let mut stage = ArtStage::still("ui/credits/bill".into());
        for blend in [Blend::Filter, Blend::DoubleFilter] {
            stage.blend = blend;
            assert!(stage.draws_at(1.));
            assert!(!stage.draws_at(0.) && !stage.draws_at(0.99), "a fading filter would still darken");
            assert_eq!(stage.color(stage.frame(0.), 1.), Color::new(1., 1., 1., 1.));
        }
        for blend in [Blend::Alpha, Blend::Add] {
            stage.blend = blend;
            assert!(stage.draws_at(0.) && stage.draws_at(0.5));
        }
    }

    #[test]
    fn scroll_spans_tile_the_texture_once() {
        for offset in [0., 0.25, 0.5, 0.999] {
            let spans = scroll_spans(offset);
            assert!((spans.iter().map(|s| s.1).sum::<f32>() - 1.).abs() < 1e-6);
            // The first span starts at the offset and is drawn at the top; the second fills the rest.
            assert_eq!(spans[0].0, offset);
            assert!((spans[1].2 - spans[0].1).abs() < 1e-6);
        }
    }

    #[test]
    fn a_name_without_a_usable_stage_falls_back_to_one_still_image() {
        let none = stages("ui/control/head_2_video", None, |_| true, || Some("ui/control/head_2_video.tga".into()));
        assert_eq!(none.len(), 1);
        assert_eq!(none[0].blend, Blend::Alpha);
        assert_eq!(none[0].frame(12.3), StageFrame { rgb: 1., alpha: 1., scroll: Vec2::ZERO, angle: 0., image: 0 });
        assert!(stages("missing", None, |_| true, || None).is_empty());
    }

    #[test]
    fn stock_menu_shaders_animate_as_scripts_ui_shader_says() {
        let Some(specs) = ui_shader() else { return };
        // Candle glow over the main backdrop: alphaGen wave noise 0 1 0 3, alpha blend.
        for letter in ["a", "b", "c", "d", "e", "f"] {
            let glow = stock(&specs, &format!("ui/main/glow{letter}"));
            assert_eq!(glow.len(), 1);
            assert_eq!(glow[0].blend, Blend::Alpha);
            let w = glow[0].alpha.as_ref().unwrap();
            assert_eq!((w.kind.as_str(), w.values), ("noise", [0., 1., 0., 3.]));
        }
        let glow = stock(&specs, "ui/main/glowa");
        let samples = (0..300).map(|i| glow[0].frame(i as f32 / 30.).alpha).collect::<Vec<_>>();
        assert!(samples.iter().all(|a| (0. ..=1.).contains(a)));
        // A real flicker: dark and bright moments within ten seconds, not one regular pulse.
        let (low, high) = samples.iter().fold((1f32, 0f32), |(l, h), &a| (l.min(a), h.max(a)));
        assert!(low < 0.2 && high > 0.7, "{low} {high}");
        assert!(samples.windows(2).any(|w| (w[1] - w[0]).abs() > 0.02));

        // Wick: alphaGen wave sin .7 .35 0 .2, a 5 s breath between 0.35 and 1 (clamped).
        let wick = stock(&specs, "ui/main/wick");
        assert_eq!(wick[0].blend, Blend::Alpha);
        assert!((wick[0].frame(0.).alpha - 0.7).abs() < 1e-3);
        assert!((wick[0].frame(1.25).alpha - 1.).abs() < 1e-3, "peak a quarter period in");
        assert!((wick[0].frame(3.75).alpha - 0.35).abs() < 1e-3, "trough three quarters in");
        assert!((wick[0].frame(5.).alpha - wick[0].frame(0.).alpha).abs() < 1e-3, "5 s period");

        // Smoke: tcMod scroll 0 0.1, additive GL_ONE GL_ONE: the trail rises one texture in 10 s.
        let smoke = stock(&specs, "ui/main/smoke");
        assert_eq!(smoke[0].blend, Blend::Add);
        assert_eq!(smoke[0].scroll, vec2(0., 0.1));
        assert!((smoke[0].frame(2.5).scroll.y - 0.25).abs() < 1e-5);
        assert!(smoke[0].frame(10.).scroll.y < 1e-4);
        assert_eq!(smoke[0].frame(2.5).alpha, 1.);

        // smokeMask keeps both stages: the mask and its noise-lit glow.
        let mask = stock(&specs, "ui/main/smokemask");
        assert_eq!(mask.len(), 2);
        assert!(mask[0].alpha.is_none());
        assert_eq!(mask[1].alpha.as_ref().unwrap().kind, "noise");

        // Main and Quit hover glows: additive, rgbGen wave sin .7 .35 0 .2 (the later rgbGen wins).
        for name in ["ui/main/newgame_glow", "ui/main/loadgame_glow", "ui/main/settings_glow",
                     "ui/main/quit_glow", "ui/quit/yes_glow", "ui/quit/no_glow", "ui/quit/credits_glow"] {
            let s = stock(&specs, name);
            assert_eq!(s[0].blend, Blend::Add, "{name}");
            let rgb = s[0].rgb.as_ref().unwrap();
            assert_eq!((rgb.kind.as_str(), rgb.values), ("sin", [0.7, 0.35, 0., 0.2]), "{name}");
            assert!((s[0].frame(3.75).rgb - 0.35).abs() < 1e-3);
            // Additive stages carry the breath in the colour.
            let c = s[0].color(s[0].frame(3.75), 1.);
            assert!((c.r - 0.35).abs() < 1e-3 && c.a == 1.);
        }
        // New Game glows: alphaGen sine, GL_SRC_ALPHA GL_ONE.
        for name in ["ui/newgame/easy_glow", "ui/newgame/nightmare_glow"] {
            let s = stock(&specs, name);
            assert_eq!(s[0].blend, Blend::AlphaAdd);
            assert!((s[0].color(s[0].frame(3.75), 1.).a - 0.35).abs() < 1e-3);
        }
        // The back button keeps its second, pulsing glow stage.
        assert_eq!(stock(&specs, "ui/back_button").len(), 2);
        // Settings mirror: reflect_1 plus reflect_1_glow flickering by noise.
        let mirror = stock(&specs, "ui/control/reflect_lightning");
        assert_eq!(mirror.len(), 2);
        assert!(mirror[0].alpha.is_none());
        let w = mirror[1].alpha.as_ref().unwrap();
        assert_eq!((w.kind.as_str(), w.values), ("noise", [0., 1., 0., 3.]));
        // Settings tab labels pulse out of step: phases 0, .1, .3, .5.
        let phases = ["game", "video", "audio", "control"]
            .map(|n| stock(&specs, &format!("ui/control/{n}_options"))[0].alpha.as_ref().unwrap().values[2]);
        assert_eq!(phases, [0., 0.1, 0.3, 0.5]);
        // Credits logos: alphaGen wave sin .7 .35 {0, .4} .8.
        let rogue = stock(&specs, "ui/credits/rogue_glow");
        let ea = stock(&specs, "ui/credits/ea_glow");
        assert_eq!(rogue[0].alpha.as_ref().unwrap().values, [0.7, 0.35, 0., 0.8]);
        assert_eq!(ea[0].alpha.as_ref().unwrap().values, [0.7, 0.35, 0.4, 0.8]);
        // Bill multiplies the page: GL_ZERO GL_SRC_COLOR.
        assert_eq!(stock(&specs, "ui/credits/bill")[0].blend, Blend::Filter);
        // The save screen's lit button pulse (sin .9 .1 0 0.5) now comes from the shader.
        let lit = stock(&specs, "ui/loadgame/pushbtn_med_lit");
        for t in [0., 0.3, 0.77, 1.4] {
            let hand_written = 0.9 + (t * std::f32::consts::PI).sin() * 0.1;
            assert!((lit[0].frame(t).alpha - hand_written.min(1.)).abs() < 5e-3, "{t}");
        }
        // Held still: the delete confirmation keeps its words on the hit boxes.
        let confirm = stock(&specs, "ui/loadgame/deleteconfirm");
        assert_eq!(confirm[0].frame(3.).angle, 0.);
    }

    #[test]
    fn rotation_and_anim_map_follow_the_stage() {
        let mut stage = ArtStage::still("a".into());
        stage.rotate = 20.;
        assert!((stage.frame(4.5).angle - 90f32.to_radians()).abs() < 1e-5);
        assert!((stage.frame(18.).angle).abs() < 1e-4, "one turn in 18 s");
        stage.images = vec!["a".into(), "b".into(), "c".into()];
        stage.fps = 10.;
        assert_eq!([0., 0.15, 0.25, 0.31].map(|t| stage.frame(t).image), [0, 1, 2, 0]);
    }
}
