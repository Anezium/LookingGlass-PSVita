//! Runtime-only player poisoning from scripts/utils.scr and textures/special/drugfade.
//! Adapted from upstream PR #22 by periodicalpanda (21a536c6).
use crate::assets::Assets;
use macroquad::miniquad::{
    BlendFactor, BlendState, BlendValue, Equation, PipelineParams, TextureWrap,
};
use macroquad::prelude::*;

const WARP_ON: f32 = 0.1;
const BUILD: f32 = 0.6;
const WARP_OFF: f32 = 4.6;
const END: f32 = 4.8;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct State(Option<f32>);

impl State {
    pub(crate) fn trigger(&mut self) {
        // DrugFade's fadeisactive guard excludes re-entry for the entire sequence.
        if self.0.is_none() {
            self.0 = Some(0.);
        }
    }

    pub(crate) fn advance(&mut self, dt: f32) {
        if let Some(t) = self.0 {
            let time = t + dt;
            self.0 = (time < END).then_some(time);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    pub(crate) fn sample(self) -> Option<Sample> {
        self.0.map(|t| Sample {
            warp: (WARP_ON..WARP_OFF).contains(&t),
            // fgamex86 100a9603 writes the fade amount into all four style-2
            // color channels. alice.exe 45a406 passes that RGBA to the renderer.
            tint: if (WARP_ON..BUILD).contains(&t) {
                Some(1. - (t - WARP_ON) / 0.6)
            } else if (BUILD..WARP_OFF).contains(&t) && t > BUILD {
                Some((t - BUILD) / 10.)
            } else {
                None
            },
            black: if t < WARP_ON {
                t / 0.15
            } else if t >= WARP_OFF {
                1. - (t - WARP_OFF) / (END - WARP_OFF)
            } else {
                0.
            },
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Sample {
    warp: bool,
    tint: Option<f32>,
    black: f32,
}

impl Sample {
    /// cgamex86 30026710 modifies both axes using the game clock, not the
    /// hit clock. An adjusted projection aspect preserves both independent FOVs.
    pub(crate) fn warp_camera(self, camera: &mut Camera3D, game_seconds: f32) {
        if !self.warp {
            return;
        }
        let aspect = camera
            .aspect
            .unwrap_or_else(|| screen_width() / screen_height());
        let a = std::f32::consts::TAU * 0.23 * game_seconds;
        let x = 2. * ((camera.fovy * 0.5).tan() * aspect).atan();
        let x = (x + (18. * a.sin()).to_radians()).clamp(0.01, 3.13);
        let y = (camera.fovy - (21. * (a * 0.5).sin()).to_radians()).clamp(0.01, 3.13);
        camera.fovy = y;
        camera.aspect = Some((x * 0.5).tan() / (y * 0.5).tan());
    }
}

pub(crate) const fn platform_default() -> bool {
    !cfg!(target_os = "vita")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Off,
    TwoPass,
    SinglePass,
}

impl Mode {
    fn new(enabled: bool, single_pass: bool) -> Self {
        match (enabled, single_pass) {
            (false, _) => Self::Off,
            (true, false) => Self::TwoPass,
            (true, true) => Self::SinglePass,
        }
    }

    #[cfg(feature = "vita_renderer")]
    fn read() -> Self {
        let c = crate::render::vita_renderer::config();
        Self::new(c.drug_fade_enabled(), c.drug_fade_single_pass)
    }

    #[cfg(not(feature = "vita_renderer"))]
    fn read() -> Self {
        // The desktop renderer doesn't otherwise load vita_renderer.json.
        #[derive(serde::Deserialize)]
        struct Flags {
            drug_fade: Option<bool>,
            drug_fade_single_pass: Option<bool>,
        }
        let flags = std::fs::read("private/vita_renderer.json")
            .ok()
            .and_then(|b| serde_json::from_slice::<Flags>(&b).ok());
        Self::new(
            flags
                .as_ref()
                .and_then(|f| f.drug_fade)
                .unwrap_or_else(platform_default),
            flags.and_then(|f| f.drug_fade_single_pass).unwrap_or(false),
        )
    }
}

const VERTEX: &str = r#"#version 100
attribute vec3 position;
attribute vec2 texcoord;
attribute vec4 color0;
uniform mat4 Model;
uniform mat4 Projection;
uniform vec2 UvOrigin;
uniform vec2 UvX;
uniform vec2 UvY;
varying highp vec2 uv;
varying highp vec2 swirl_uv;
varying mediump float tint;
void main() {
    gl_Position = Projection * Model * vec4(position, 1.0);
    uv = texcoord;
    swirl_uv = UvOrigin + texcoord.x * UvX + texcoord.y * UvY;
    tint = color0.r / 255.0;
}
"#;

const SWIRL: &str = r#"#version 100
precision mediump float;
varying highp vec2 swirl_uv;
varying mediump float tint;
uniform sampler2D Texture;
void main() {
    gl_FragColor = vec4(texture2D(Texture, swirl_uv).rgb * tint, 1.0);
}
"#;

const VIGNETTE: &str = r#"#version 100
precision mediump float;
varying highp vec2 uv;
varying mediump float tint;
uniform sampler2D Texture;
void main() {
    gl_FragColor = vec4(1.0, 1.0, 1.0, texture2D(Texture, uv).a * tint);
}
"#;

const COMBINED: &str = r#"#version 100
precision mediump float;
varying highp vec2 uv;
varying highp vec2 swirl_uv;
varying mediump float tint;
uniform sampler2D Texture;
uniform sampler2D Vignette;
void main() {
    vec3 swirl = texture2D(Texture, swirl_uv).rgb * tint;
    gl_FragColor = vec4(swirl * (texture2D(Vignette, uv).a * tint), 1.0);
}
"#;

fn material(fragment: &str, swirl: bool, combined: bool) -> anyhow::Result<Material> {
    use BlendFactor::{Value, Zero};
    use BlendValue::{DestinationColor, SourceAlpha, SourceColor};
    let (src, dst) = if swirl {
        (Value(DestinationColor), Value(SourceColor))
    } else {
        (Zero, Value(SourceAlpha))
    };
    Ok(crate::frame_profile::load_material(
        ShaderSource::Glsl {
            vertex: VERTEX,
            fragment,
        },
        MaterialParams {
            uniforms: if swirl {
                ["UvOrigin", "UvX", "UvY"]
                    .into_iter()
                    .map(|name| UniformDesc::new(name, UniformType::Float2))
                    .collect()
            } else {
                Vec::new()
            },
            textures: if combined {
                vec!["Vignette".into()]
            } else {
                Vec::new()
            },
            pipeline_params: PipelineParams {
                color_blend: Some(BlendState::new(Equation::Add, src, dst)),
                ..Default::default()
            },
        },
    )?)
}

enum Passes {
    Two(Material, Material),
    One(Material),
}

pub(crate) struct Art {
    swirl: Texture2D,
    vignette: Texture2D,
    passes: Passes,
}

impl Art {
    pub(crate) fn load(assets: &mut Assets) -> Option<Self> {
        let result = match Mode::read() {
            Mode::Off => return None,
            mode => Self::load_mode(assets, mode),
        };
        match result {
            Ok(art) => Some(art),
            Err(err) => {
                eprintln!("[lg/drug-fade] effect unavailable: {err:#}");
                None
            }
        }
    }

    fn load_mode(assets: &mut Assets, mode: Mode) -> anyhow::Result<Self> {
        let swirl = crate::ui::load_texture(assets, "textures/special/drugfade.ftx")?;
        let vignette = crate::ui::load_texture(assets, "textures/special/drugfade2.ftx")?;
        unsafe { get_internal_gl() }.quad_context.texture_set_wrap(
            swirl.raw_miniquad_id(),
            TextureWrap::Repeat,
            TextureWrap::Repeat,
        );
        let passes = if mode == Mode::SinglePass {
            // Fixed-function fold: 2 * swirl * dst * vignette. Two-pass can
            // clamp/round the intermediate RGB, so this is not bit-exact.
            let combined = material(COMBINED, true, true)?;
            combined.set_texture("Vignette", vignette.clone());
            Passes::One(combined)
        } else {
            Passes::Two(
                material(SWIRL, true, false)?,
                material(VIGNETTE, false, false)?,
            )
        };
        Ok(Self {
            swirl,
            vignette,
            passes,
        })
    }

    /// The authored turb offsets the four screen-quad vertices before rotation.
    /// Both operations are affine across this quad, so pass just its UV basis.
    fn swirl_uv(material: &Material, w: f32, h: f32, time: f32) {
        let phase = 0.1 + 0.08 * time;
        let turb = |p: f32| 0.05 * ((p / 1024. + phase) * std::f32::consts::TAU).sin();
        let (s, c) = (-8. * time).to_radians().sin_cos();
        let rotate = |uv: Vec2| {
            let p = uv - Vec2::splat(0.5);
            vec2(c * p.x - s * p.y, s * p.x + c * p.y) + Vec2::splat(0.5)
        };
        let o = rotate(Vec2::splat(turb(0.)));
        let x = rotate(vec2(1. + turb(w), turb(0.)));
        let y = rotate(vec2(turb(0.), 1. + turb(h)));
        material.set_uniform("UvOrigin", o);
        material.set_uniform("UvX", x - o);
        material.set_uniform("UvY", y - o);
    }

    pub(crate) fn draw(&self, sample: Sample, game_seconds: f32) {
        let (w, h) = (screen_width(), screen_height());
        if let Some(tint) = sample.tint {
            let color = Color::new(tint, tint, tint, tint);
            let draw = |material, texture| {
                gl_use_material(material);
                draw_texture_ex(
                    texture,
                    0.,
                    0.,
                    color,
                    DrawTextureParams {
                        dest_size: Some(vec2(w, h)),
                        ..Default::default()
                    },
                );
            };
            match &self.passes {
                Passes::Two(swirl, vignette) => {
                    Self::swirl_uv(swirl, w, h, game_seconds);
                    draw(swirl, &self.swirl);
                    draw(vignette, &self.vignette);
                }
                Passes::One(combined) => {
                    Self::swirl_uv(combined, w, h, game_seconds);
                    draw(combined, &self.swirl);
                }
            }
            gl_use_default_material();
        } else if sample.black > 0. {
            draw_rectangle(0., 0., w, h, Color::new(0., 0., 0., sample.black));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drug_fade_script_timing_and_reentry() {
        let mut fade = State::default();
        assert!(fade.sample().is_none());
        fade.trigger();
        assert_eq!(fade.sample().unwrap().black, 0.);
        fade.advance(0.075);
        assert_eq!(fade.sample().unwrap().black, 0.5);
        assert!(!fade.sample().unwrap().warp);

        let at = |t| State(Some(t)).sample().unwrap();
        assert!(at(WARP_ON).warp);
        assert_eq!(at(WARP_ON).tint, Some(1.));
        assert!((at(0.4).tint.unwrap() - 0.5).abs() < 1e-6);
        assert!(at(BUILD).tint.is_none());
        assert!((at(1.6).tint.unwrap() - 0.1).abs() < 1e-6);
        assert!(at(WARP_OFF - 0.001).warp);
        assert!(!at(WARP_OFF).warp);
        assert_eq!(at(WARP_OFF).black, 1.);
        assert!((at(4.7).black - 0.5).abs() < 1e-5);

        fade.trigger();
        fade.advance(0.);
        assert_eq!(fade.sample().unwrap().black, 0.5, "repeat hit and pause");
        fade.advance(END);
        assert!(fade.sample().is_none());
        fade.trigger();
        assert!(fade.sample().is_some(), "new hit after clearfade");
    }

    #[test]
    fn drug_fade_warps_both_projection_axes_only_in_window() {
        let aspect = 960. / 544.;
        let mut camera = Camera3D {
            aspect: Some(aspect),
            fovy: 65_f32.to_radians(),
            ..Default::default()
        };
        let x =
            |c: &Camera3D| (2. * ((c.fovy * 0.5).tan() * c.aspect.unwrap()).atan()).to_degrees();
        let base_x = x(&camera);
        State(Some(0.05))
            .sample()
            .unwrap()
            .warp_camera(&mut camera, 1.);
        assert_eq!(camera.fovy, 65_f32.to_radians());
        State(Some(1.))
            .sample()
            .unwrap()
            .warp_camera(&mut camera, 1. / (4. * 0.23));
        assert!((x(&camera) - (base_x + 18.)).abs() < 1e-4);
        assert!((camera.fovy.to_degrees() - (65. - 21. * 0.5_f32.sqrt())).abs() < 1e-4);
    }

    #[test]
    fn drug_fade_single_pass_requires_primary_opt_in() {
        assert_eq!(Mode::new(false, true), Mode::Off);
        assert_eq!(Mode::new(true, false), Mode::TwoPass);
        assert_eq!(Mode::new(true, true), Mode::SinglePass);
    }
}
