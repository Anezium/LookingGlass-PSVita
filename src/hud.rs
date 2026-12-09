//! Compact HUD using the user's original meter and weapon artwork.
use crate::mesh::Mesh;
use crate::{
    assets::Assets,
    hud_view::HudView,
    inventory::{Catalog, Pickup, PickupKind, Stats, WEAPONS},
    texture,
};
use anyhow::Result;
use std::borrow::Cow;
use macroquad::prelude::*;
use crate::replay::input::{is_key_down, is_key_released, is_mouse_button_pressed, mouse_position};

const METER_SCALE: f32 = 0.78;

/// Encounter progress, drawn after returning to the screen-space camera.
pub fn boss_meter(ui: &crate::ui::Ui, label: &str, remaining: f32) {
    let s = crate::ui::overlay_scale();
    let w = (280. * s).min((screen_width() - 64. * s).max(1.));
    let x = (screen_width() - w) * 0.5;
    ui.dialog(Rect::new(x - 22. * s, 12. * s, w + 44. * s, 48. * s));
    ui.fit_label(label, x, 30. * s, 18. * s, w, WHITE);
    draw_rectangle(x, 39. * s, w, 7. * s, Color::new(0.12, 0.04, 0.05, 0.9));
    draw_rectangle(
        x,
        39. * s,
        w * remaining.clamp(0., 1.),
        7. * s,
        Color::new(0.65, 0.16, 0.21, 0.9),
    );
}

pub fn air(breath: &crate::water::Breath, ui: &crate::ui::Ui) {
    let text = format!("Air  {:.0}", breath.remaining().ceil());
    ui.toast(&text, screen_height() - 76.);
}

pub(crate) enum HudOp {
    Announce(Cow<'static, str>),
    Tick(f32),
    /// Alice's health after the frame's simulation. A drop is the damage the
    /// retail damage handler accumulates for the screen flash.
    Health(f32),
}

/// Retail damage flash (fgame `0x100a9700` feedback, `0x100a92b0` blend):
/// constants at `0x1015c7d8` (gain), `0x1015ca68` (floor), `0x101660d0`
/// (ceiling), `0x1015c1d8` (minimum count) and `0x101733b0` (decay).
const FLASH_GAIN: f32 = 0.001;
const FLASH_FLOOR: f32 = 0.2;
const FLASH_CEILING: f32 = 0.6;
const FLASH_MIN_COUNT: f32 = 10.;
const FLASH_DECAY: f32 = 0.06;
/// The decay runs once per server frame. 20 Hz is assumed, not re-read from
/// the binary (G0.2 section 5.1).
const SERVER_FRAME: f32 = 0.05;

/// Server-side damage flash state. The client draws `alpha()` as one red
/// full-screen quad in blend mode 0 (`SRC_ALPHA, ONE_MINUS_SRC_ALPHA`).
#[derive(Debug, Default)]
struct DamageFlash {
    health: Option<f32>,
    blood: f32,
    alpha: f32,
    shown: f32,
    clock: f32,
}

impl DamageFlash {
    fn observe(&mut self, health: f32) {
        if !health.is_finite() {
            return;
        }
        if let Some(before) = self.health.filter(|&before| health < before) {
            self.blood += before - health;
        }
        self.health = Some(health);
        if health <= 0. {
            *self = Self { health: Some(health), ..Self::default() };
        }
    }

    fn advance(&mut self, dt: f32) {
        if !(dt > 0.) {
            return;
        }
        // A long stall cannot owe more than one second of server frames.
        self.clock = (self.clock + dt).min(1.);
        // Summed frame times land a few ulps short of 50 ms; count those.
        while self.clock >= SERVER_FRAME - 1e-6 {
            self.clock -= SERVER_FRAME;
            self.server_frame();
        }
    }

    /// Feedback, then the blend: retail bumps the alpha by the frame's
    /// damage, decays it by 0.06 and publishes the decayed value.
    fn server_frame(&mut self) {
        if self.blood != 0. {
            let count = self.blood.max(FLASH_MIN_COUNT);
            self.alpha = (self.alpha.max(0.) + count * FLASH_GAIN).clamp(FLASH_FLOOR, FLASH_CEILING);
            self.blood = 0.;
        }
        if self.alpha > 0. {
            self.alpha = (self.alpha - FLASH_DECAY).max(0.);
        }
        self.shown = self.alpha;
    }

    fn alpha(&self) -> f32 {
        self.shown
    }
}

/// Retail letterbox (`alice.exe 0x459ee0`): two opaque black bars of
/// `H * frac` over an unchanged picture. Viewport, scissor and FOV stay put.
pub(crate) fn letterbox_bars(width: f32, height: f32, fraction: f32) -> Option<[Rect; 2]> {
    if !(fraction > 0.) || !(width > 0.) || !(height > 0.) {
        return None;
    }
    let bar = height * fraction.min(1.);
    Some([Rect::new(0., 0., width, bar), Rect::new(0., height - bar, width, bar)])
}

pub(crate) fn draw_letterbox(fraction: f32) {
    if let Some(bars) = letterbox_bars(screen_width(), screen_height(), fraction) {
        for bar in bars {
            draw_rectangle(bar.x, bar.y, bar.w, bar.h, BLACK);
        }
    }
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<HudOp>();
};

#[derive(Default)]
struct Notice {
    message: String,
    remaining: f32,
}

impl Notice {
    fn announce(&mut self, text: impl Into<String>) {
        self.message = text.into();
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        if hud_trace_enabled() {
            println!("HUD_ANNOUNCE {:?}", self.message);
        }
        self.remaining = (2.5 + self.message.chars().count() as f32 * 0.035).clamp(3.5, 8.);
    }
    fn update(&mut self, dt: f32) {
        self.remaining = (self.remaining - dt.max(0.)).max(0.);
    }
    fn apply(&mut self, ops: &mut Vec<HudOp>) {
        for op in ops.drain(..) {
            match op {
                HudOp::Announce(text) => self.announce(text),
                HudOp::Tick(dt) => self.update(dt),
                HudOp::Health(_) => {}
            }
        }
    }
}

/// The authored foldout is open at frames 0 and 100 and edge-on halfway.
#[derive(Default)]
struct Foldout {
    initialized: bool,
    displayed: Option<usize>,
    requested: Option<usize>,
    phase: f32,
}

impl Foldout {
    fn select(&mut self, requested: Option<usize>) {
        if !self.initialized {
            self.initialized = true;
            self.displayed = requested;
            self.requested = requested;
            self.phase = 1.;
        } else if self.requested != requested {
            self.requested = requested;
            if self.phase >= 0.5 {
                // Reverse an in-flight opening without moving the hinge.
                self.phase = 1. - self.phase;
            }
        }
    }

    fn advance(&mut self, dt: f32, duration: f32) {
        if self.phase >= 1. || !self.initialized { return; }
        self.phase = (self.phase + dt.max(0.) / duration).min(1.);
        if self.phase >= 0.5 { self.displayed = self.requested; }
    }

    fn frame(&self, frames: usize) -> f32 { self.phase * (frames - 1) as f32 }
}

fn riser_frame(value: f32, frames: usize) -> f32 {
    (1. - value.clamp(0., 100.) / 100.) * (frames - 1) as f32
}

pub struct Hud {
    pub ui: std::rc::Rc<crate::ui::Ui>,
    meters: [Texture2D; 2],
    icons: Vec<Texture2D>,
    /// Demon Dice foldout images for owning two and three dice.
    dice_icons: [Texture2D; 2],
    power_icons: [Texture2D; 3],
    pickup_models: std::cell::RefCell<Vec<crate::weapons::Prop>>,
    foldout: crate::tan::Model,
    item_foldout: crate::tan::Model,
    fold_states: std::cell::RefCell<[Foldout; 2]>,
    fold_duration: f32,
    bar: crate::tan::Model,
    riser: crate::tan::Model,
    back: crate::tan::Model,
    back_texture: Texture2D,
    /// `ui/ui_health` and `ui/ui_mana` stages, drawn on the riser surface.
    fluids: [Vec<FluidLayer>; 2],
    additive: Material,
    /// Shader time for the meter stages: the sum of HUD ticks.
    clock: f32,
    scratch: std::cell::RefCell<TanScratch>,
    flash: DamageFlash,
    notice: Notice,
}

/// One authored meter stage: pulse (`rgbGen wave`), scroll and scale
/// (`tcMod`), and an opaque base or an additive (`GL_ONE GL_ONE`) layer.
struct FluidLayer {
    texture: Texture2D,
    stage: FluidStage,
}

struct FluidStage {
    stage: crate::materials::Stage,
    additive: bool,
}

impl FluidStage {
    /// Retail clamps `rgbGen wave` to 0..1 and wraps the scroll offset.
    fn color(&self, time: f32) -> Color {
        let v = self.stage.rgb.as_ref().map_or(1., |wave| wave.sample(time).clamp(0., 1.));
        Color::new(v, v, v, 1.)
    }
    fn uv(&self, uv: Vec2, shift: Vec2, time: f32) -> Vec2 {
        self.stage.uv(uv, Vec3::ZERO, time) - shift
    }
    /// Whole-texel wrap of the stage offset; the textures repeat, so the
    /// picture is unchanged while the coordinates stay small.
    fn shift(&self, time: f32) -> Vec2 {
        self.stage.uv(Vec2::ZERO, Vec3::ZERO, time).floor()
    }
}

/// Reused HUD mesh buffers. Each frame rebuilds the geometry in place, so the
/// HUD meters and cards add no heap allocations once the buffers have grown.
#[derive(Default)]
struct TanScratch {
    positions: Vec<Vec3>,
    triangles: Vec<[u16; 3]>,
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
    fluid: [FluidMesh; 2],
}

/// The riser at the meter's current level (`base`, authored UVs) and the
/// copy each stage draws with its own texture coordinates and colour.
#[derive(Default)]
struct FluidMesh {
    base: Vec<Vertex>,
    vertices: Vec<Vertex>,
    indices: Vec<u16>,
}

const FLUID_VERTEX: &str = r#"#version 100
attribute vec3 position; attribute vec2 texcoord; attribute vec4 color0;
uniform mat4 Model; uniform mat4 Projection;
varying lowp vec4 color; varying mediump vec2 uv;
void main(){gl_Position=Projection*Model*vec4(position,1.0);uv=texcoord;color=color0/255.0;}
"#;
const FLUID_FRAGMENT: &str = r#"#version 100
precision mediump float;
varying lowp vec4 color; varying mediump vec2 uv;
uniform sampler2D Texture;
void main(){gl_FragColor=texture2D(Texture,uv)*color;}
"#;

fn additive_material() -> Result<Material> {
    use macroquad::miniquad::{BlendFactor, BlendState, Equation, PipelineParams, ShaderSource};
    crate::frame_profile::load_material(
        ShaderSource::Glsl { vertex: FLUID_VERTEX, fragment: FLUID_FRAGMENT },
        MaterialParams {
            pipeline_params: PipelineParams {
                color_blend: Some(BlendState::new(Equation::Add, BlendFactor::One, BlendFactor::One)),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .map_err(|e| anyhow::anyhow!("HUD meter material: {e:?}"))
}

/// The meter shader's stages, or the flat liquid texture when the shader is
/// absent from the data.
fn fluid_layers(
    assets: &mut Assets,
    specs: &std::collections::BTreeMap<String, texture::MaterialSpec>,
    shader: &str,
    flat: &str,
) -> Result<Vec<FluidLayer>> {
    let mut layers = Vec::new();
    for stage in specs.get(shader).map_or(&[][..], |spec| &spec.stages[..]) {
        let Some(image) = stage.images.first() else { continue };
        let ftx = image.strip_suffix(".tga").map(|stem| format!("{stem}.ftx"));
        let texture = match ftx.as_deref().map(|path| texture::decode_upload_shared_tiling(assets, path)) {
            Some(Ok(texture)) => texture,
            _ => texture::decode_upload_shared_tiling(assets, image)?,
        };
        let additive = stage.blend == crate::materials::Blend::Add;
        layers.push(FluidLayer { texture, stage: FluidStage { stage: stage.clone(), additive } });
    }
    if layers.is_empty() {
        layers.push(FluidLayer {
            texture: texture::decode_upload_shared_tiling(assets, flat)?,
            stage: FluidStage { stage: Default::default(), additive: false },
        });
    }
    Ok(layers)
}

/// Retail `hud_foldout_dice1/2/3` show `models/ui/dice1..3.ftx` by how many
/// dice Alice owns. Index into `Hud::dice_icons`, or `None` for the base icon.
fn dice_icon_tier(weapon: &str, copies: u8) -> Option<usize> {
    match (weapon, copies) {
        ("demondice", 2) => Some(0),
        ("demondice", 3..) => Some(1),
        _ => None,
    }
}

fn load(assets: &mut Assets, path: &str) -> Result<Texture2D> {
    let image = texture::decode(assets, path)?;
    let t = crate::texture::upload_rgba8(image.width, image.height, &image.pixels);
    t.set_filter(FilterMode::Linear);
    Ok(t)
}
impl Hud {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        let specs = texture::read_materials(assets)?;
        let pickup_models = WEAPONS
            .iter()
            .map(|(id, _)| crate::weapons::Prop::load(assets, &format!("w_{id}"), &specs))
            .collect::<Result<Vec<_>>>()?;
        let meters = [
            load(assets, "models/ui/pieces/main/health.ftx")?,
            load(assets, "models/ui/pieces/main/skin01.ftx")?,
        ];
        let mut icons = Vec::new();
        for (id, _) in WEAPONS {
            icons.push(load(
                assets,
                &format!(
                    "models/ui/{}.ftx",
                    if id == "demondice" { "dice1" } else { id }
                ),
            )?);
        }
        let switch = crate::tan::Model::parse(&assets.read("models/ui/pieces/foldout/switch.tan")?)?;
        let fold_duration = (switch.surfaces[0].frames.len() - 1) as f32 * switch.frame_time;
        Ok(Self {
            fold_duration,
            pickup_models: std::cell::RefCell::new(pickup_models),
            ui: crate::ui::Ui::load(assets)?,
            meters,
            icons,
            dice_icons: [
                load(assets, "models/ui/dice2.ftx")?,
                load(assets, "models/ui/dice3.ftx")?,
            ],
            power_icons: [
                load(assets, "models/ui/ragebox.ftx")?,
                load(assets, "models/ui/tea.ftx")?,
                load(assets, "models/ui/glass.ftx")?,
            ],
            foldout: crate::tan::Model::parse(&assets.read("models/ui/hud/foldout/folding.tan")?)?,
            item_foldout: crate::tan::Model::parse(&assets.read("models/ui/hud/itemfoldout/folding.tan")?)?,
            fold_states: Default::default(),
            bar: crate::tan::Model::parse(&assets.read("models/ui/hud/bar/notmoving.tan")?)?,
            riser: crate::tan::Model::parse(&assets.read("models/ui/hud/riser/rising.tan")?)?,
            back: crate::tan::Model::parse(&assets.read("models/ui/hud/back/notmoving.tan")?)?,
            back_texture: load(assets, "models/ui/pieces/main/skin_back01.ftx")?,
            fluids: [
                fluid_layers(assets, &specs, "ui/ui_health", "models/ui/pieces/main/skin_health02.ftx")?,
                fluid_layers(assets, &specs, "ui/ui_mana", "models/ui/pieces/main/skin_mana01.ftx")?,
            ],
            additive: additive_material()?,
            clock: 0.,
            scratch: Default::default(),
            flash: DamageFlash::default(),
            notice: Notice::default(),
        })
    }
    pub fn announce(&mut self, text: impl Into<String>) {
        self.notice.announce(text);
    }
    pub(crate) fn apply(&mut self, ops: &mut Vec<HudOp>) {
        let mut dt = 0.;
        let mut health = None;
        for op in ops.iter() {
            match op {
                HudOp::Tick(step) => dt += *step,
                HudOp::Health(value) => health = Some(*value),
                HudOp::Announce(_) => {}
            }
        }
        for state in self.fold_states.get_mut().iter_mut() {
            state.advance(dt, self.fold_duration);
        }
        if let Some(health) = health {
            self.flash.observe(health);
        }
        self.flash.advance(dt);
        if dt.is_finite() && dt > 0. {
            // Wrapped well past any stage period so the pulse stays precise.
            self.clock = (self.clock + dt) % 3600.;
        }
        self.notice.apply(ops);
    }
    /// The retail damage flash, drawn over the 3D view before the HUD.
    pub(crate) fn draw_damage_flash(&self) {
        let alpha = self.flash.alpha();
        if alpha > 0. {
            draw_rectangle(0., 0., screen_width(), screen_height(), Color::new(1., 0., 0., alpha));
        }
    }
    pub fn draw_notice(&self, view: &HudView, prefs: &crate::preferences::Preferences) {
        if self.notice.remaining > 0. && !self.notice.message.is_empty() {
            let text = crate::prompts::shown(&self.notice.message, view, prefs);
            // Leave the top-center encounter meter unobstructed.
            self.ui.toast_prompt(&text, 80. * crate::ui::overlay_scale(),
                view.prompt_icons(prefs) && crate::prompts::template(&self.notice.message).is_some());
        }
    }
    fn weapon_icon(&self, index: usize, copies: u8) -> &Texture2D {
        dice_icon_tier(WEAPONS[index].0, copies).map_or(&self.icons[index], |t| &self.dice_icons[t])
    }
    fn icon(&self, index: usize, copies: u8, r: Rect, color: Color) {
        self.foldout_icon(self.weapon_icon(index, copies), r, false, 0., color);
    }
    fn fold_model(&self, mirror: bool) -> &crate::tan::Model {
        if mirror { &self.item_foldout } else { &self.foldout }
    }

    fn foldout_icon(&self, texture: &Texture2D, r: Rect, mirror: bool, frame: f32, color: Color) {
        let model = self.fold_model(mirror);
        let points = &model.surfaces[0].frames[0];
        let (min, max) = bounds(points);
        let scale = (r.w / (max.x - min.x)).min(r.h / (max.y - min.y));
        let base = vec2(
            r.x + (r.w - (max.x - min.x) * scale) * 0.5,
            r.y + (r.h - (max.y - min.y) * scale) * 0.5,
        );
        tan_picture(model, frame, texture, base, min, max, scale, mirror, color, &mut self.scratch.borrow_mut());
    }
    /// Both meters, layer by layer: backs, the fluid stages, then the frames.
    /// The meters sit on opposite edges and never overlap, so drawing a stage
    /// for both before the next keeps one draw call per stage texture.
    fn meters(&self, values: [f32; 2], origins: [Vec2; 2], scale: f32) {
        let (min, max) = bounds(&self.bar.surfaces[0].frames[0]);
        let scale = scale * METER_SCALE;
        let mut scratch = self.scratch.borrow_mut();
        let scratch = &mut *scratch;
        for (index, base) in origins.into_iter().enumerate() {
            tan_picture(&self.back, 0., &self.back_texture, base, min, max, scale, index == 1, WHITE, scratch);
        }
        for (index, (value, base)) in values.into_iter().zip(origins).enumerate() {
            let TanScratch { positions, triangles, fluid, .. } = scratch;
            let mesh = &mut fluid[index];
            mesh.base.clear();
            mesh.indices.clear();
            let frame = riser_frame(value, self.riser.surfaces[0].frames.len());
            tan_geometry(&self.riser, frame, base, min, max, scale, index == 1, WHITE,
                positions, triangles, &mut mesh.base, &mut mesh.indices);
        }
        let layers = self.fluids.iter().map(Vec::len).max().unwrap_or(0);
        for layer in 0..layers {
            for (index, fluid) in self.fluids.iter().enumerate() {
                let Some(FluidLayer { texture, stage }) = fluid.get(layer) else { continue };
                let mesh = &mut scratch.fluid[index];
                let (color, shift) = (stage.color(self.clock).into(), stage.shift(self.clock));
                mesh.vertices.clear();
                mesh.vertices.extend(mesh.base.iter().map(|v| Vertex {
                    uv: stage.uv(v.uv, shift, self.clock),
                    color,
                    ..*v
                }));
                if stage.additive {
                    gl_use_material(&self.additive);
                }
                draw_buffers(&mut mesh.vertices, &mut mesh.indices, texture);
                if stage.additive {
                    gl_use_default_material();
                }
            }
        }
        for (index, base) in origins.into_iter().enumerate() {
            tan_picture(&self.bar, 0., &self.meters[index], base, min, max, scale, index == 1, WHITE, scratch);
        }
    }
    fn meter_icon_rect(&self, x: f32, y: f32, scale: f32, mirror: bool) -> Rect {
        // Bar and foldout use the same authored origin. Keep the hinge attached
        // to the handle instead of independently anchoring the card to the screen.
        let (bar_min, bar_max) = bounds(&self.bar.surfaces[0].frames[0]);
        let (min, max) = bounds(&self.fold_model(mirror).surfaces[0].frames[0]);
        let scale = scale * METER_SCALE;
        let left = if mirror {
            bar_max.x - max.x
        } else {
            min.x - bar_min.x
        };
        Rect::new(
            x + left * scale,
            y + (bar_max.y - max.y) * scale,
            (max.x - min.x) * scale,
            (max.y - min.y) * scale,
        )
    }
    pub fn draw(
        &self,
        stats: &Stats,
        catalog: &Catalog,
        inventory: bool,
        view: &HudView,
        prefs: &crate::preferences::Preferences,
    ) {
        let text_scale = crate::ui::overlay_scale();
        if !inventory {
            for (text, y, color) in timer_labels(stats, prefs) {
                self.ui.label(&text, 24. * text_scale, y * text_scale, 18. * text_scale, Color::from_hex(color));
            }
        }
        if inventory {
            self.draw_inventory(stats, catalog, view, prefs);
            return;
        }
        let (w, h) = (screen_width(), screen_height());
        let s = (h / 900.).clamp(0.55, 4.).min(w / 900.);
        let y = h - 64. * s - 385. * s;
        let mut states = self.fold_states.borrow_mut();
        states[0].select(stats.equipped());
        states[1].select(stats.active_power().map(|(kind, _)| kind as usize));
        let weapon_rect = self.meter_icon_rect(24. * s, y, s, false);
        if let Some(kind) = states[1].displayed {
            self.foldout_icon(
                &self.power_icons[kind],
                self.meter_icon_rect(w - 48. * s, y, s, true),
                true,
                states[1].frame(self.item_foldout.surfaces[0].frames.len()),
                WHITE,
            );
        }
        if let Some(selected) = states[0].displayed {
            self.foldout_icon(
                self.weapon_icon(selected, stats.copies(selected)), weapon_rect, false,
                states[0].frame(self.foldout.surfaces[0].frames.len()), WHITE,
            );
            self.ui.fit_label(
                WEAPONS[selected].1,
                weapon_rect.right() + 10. * s,
                weapon_rect.y + weapon_rect.h * 0.5 + 11. * s,
                25. * s,
                235. * s,
                Color::from_hex(0xeee4d4),
            );
        }
        // The handles cover the cards' hinges on both sides.
        self.meters([stats.sanity(), stats.will()], [vec2(24. * s, y), vec2(w - 48. * s, y)], s);
        if !stats.alive() {
            let r = Rect::new(
                (w - 440. * text_scale).max(16. * text_scale) * 0.5,
                h * 0.34,
                (w - 32. * text_scale).min(440. * text_scale),
                145. * text_scale,
            );
            self.ui.panel(r);
            self.ui.center(
                "Sanity lost",
                Rect::new(r.x + 20. * text_scale, r.y + 18. * text_scale, r.w - 40. * text_scale, 32. * text_scale),
                30. * text_scale,
                crate::ui::INK,
            );
            self.ui.prompt(view.prompt_icons(prefs)).center(
                &format!(
                    "{} - retry",
                    if view.desktop_pad() {
                        "A".into()
                    } else {
                        view.label(prefs, "Enter")
                    }
                ),
                Rect::new(r.x + 20. * text_scale, r.y + 64. * text_scale, r.w - 40. * text_scale, 26. * text_scale),
                22. * text_scale,
                crate::ui::INK,
            );
            self.ui.center(
                if view.desktop_pad() || view.handheld {
                    "Start - load a game or change options"
                } else {
                    "Esc - load a game or change options"
                },
                Rect::new(r.x + 20. * text_scale, r.y + 102. * text_scale, r.w - 40. * text_scale, 26. * text_scale),
                22. * text_scale,
                crate::ui::INK,
            );
        }
    }
    fn draw_inventory(
        &self,
        stats: &Stats,
        catalog: &Catalog,
        view: &HudView,
        prefs: &crate::preferences::Preferences,
    ) {
        let first = slot(0);
        let last = slot(9);
        let width = last.right() - first.x;
        let panel = Rect::new(
            first.x - 16.,
            first.y - 112.,
            width + 32.,
            last.bottom() - first.y + 214.,
        );
        self.ui.panel(panel);
        let ink = crate::ui::INK;
        self.ui.center(
            "Alice's Toys",
            Rect::new(first.x, first.y - 101., width, 30.),
            30.,
            ink,
        );
        self.ui.center(
            &stats.school_items.summary(),
            Rect::new(first.x, first.y - 68., width, 23.),
            20.,
            ink,
        );
        let hint = self.ui.prompt(view.prompt_icons(prefs));
        hint.center(
            &if view.handheld {
                "D-pad: select    Cross: equip    Circle: return".into()
            } else if view.desktop_pad() {
                "D-pad: select    A: equip    B: return".into()
            } else {
                format!(
                    "Arrows / click: select    {} / Esc: return",
                    view.label(prefs, "I")
                )
            },
            Rect::new(first.x, first.y - 39., width, 23.),
            20.,
            ink,
        );
        for (i, &(_, name)) in WEAPONS.iter().enumerate() {
            let r = slot(i);
            let owned = stats.copies(i) > 0;
            let current = stats.equipped() == Some(i);
            if current {
                self.ui
                    .marker(Rect::new(r.right() - 18., r.y + 6., 16., 16.));
            }
            let size = (r.h - 52.).min(r.w - 20.);
            self.icon(
                i,
                stats.copies(i),
                Rect::new(r.x + (r.w - size) * 0.5, r.y + 5., size, size),
                if owned {
                    WHITE
                } else {
                    Color::new(0.4, 0.4, 0.4, 0.55)
                },
            );
            self.ui.font.left(
                &if view.desktop_pad() || view.handheld {
                    String::new()
                } else {
                    view.label(prefs, &format!("{}", (i + 1) % 10))
                },
                r.x + 7.,
                r.y + 24.,
                16.,
                ink,
            );
            self.ui.center(
                name,
                Rect::new(r.x + 5., r.bottom() - 44., r.w - 10., 22.),
                20.,
                ink,
            );
            let detail = if i == 6 && owned {
                format!("{} dice", stats.copies(i))
            } else if current {
                "Selected".into()
            } else if !owned {
                "Unavailable".into()
            } else {
                String::new()
            };
            self.ui.center(
                &detail,
                Rect::new(r.x + 5., r.bottom() - 22., r.w - 10., 19.),
                17.,
                ink,
            );
        }
        let weapon = &catalog.weapons[stats.selected()];
        let details = if stats.equipped().is_none() {
            "Unarmed".into()
        } else if stats.selected() == 9 {
            "Pocket Watch - stops time".into()
        } else {
            format!(
                "Sanity {:.0}    Will {:.0}    Primary cost: {:.0}",
                stats.sanity(),
                stats.will(),
                weapon.primary
            )
        };
        self.ui.center(
            &details,
            Rect::new(first.x, last.bottom() + 11., width, 25.),
            22.,
            ink,
        );
        hint.center(
            &if stats.equipped().is_some() {
                format!(
                    "{} / {}: primary / alternate attack",
                    view.label(prefs, "Mouse 1"),
                    view.label(prefs, "Mouse 2")
                )
            } else {
                "Find a toy to equip".into()
            },
            Rect::new(first.x, last.bottom() + 39., width, 23.),
            20.,
            ink,
        );
        if self.notice.remaining > 0. {
            let text = crate::prompts::shown(&self.notice.message, view, prefs);
            self.ui.prompt(view.prompt_icons(prefs) && matches!(&text, std::borrow::Cow::Owned(_))).center(
                &text,
                Rect::new(first.x, last.bottom() + 65., width, 22.),
                19.,
                ink,
            );
        }
    }
    pub(crate) fn draw_pickup_markers(&self, input:&[(usize,Vec3)], clock:f32) {
        for &(slot,origin) in input { self.pickup_models.borrow_mut()[slot].draw_pickup(origin,clock*0.6); }
    }
    pub fn draw_pickups(&self, items: &[Pickup], stats: &Stats, camera: Vec3, clock: f32) {
        for item in items {
            if stats.collected.contains(&item.id)
                || camera.distance_squared(item.origin) > 1500. * 1500.
            {
                continue;
            }
            match item.kind {
                PickupKind::Power(_) => {}
                PickupKind::Weapon(i) => {
                    self.pickup_models.borrow_mut()[i].draw_pickup(
                        item.origin + Vec3::Z * (44. + (clock * 2.).sin() * 2.),
                        clock * 0.6,
                    );
                }
                _ => {} // Resource and powerup art shares the world item renderer.
            }
        }
    }
}
fn draw_mesh(mesh: &Mesh) {
    crate::render_fx::effect(mesh, crate::materials::Blend::Alpha);
}

/// Native layout fixtures use the same HUD, notices and subtitle drawing as play.
pub(crate) async fn check_presentation(assets: &mut Assets) -> Result<()> {
    let output = std::path::PathBuf::from(std::env::var_os("LOOKING_GLASS_PRESENTATION_CHECK").unwrap());
    std::fs::create_dir_all(&output)?;
    let mut hud = Hud::load(assets)?;
    let catalog = Catalog::load(assets)?;
    let prefs = crate::preferences::Preferences::default();
    for (width, height) in [(640, 480), (1200, 680), (1920, 1080), (3840, 2160)] {
        request_new_screen_size(width as f32, height as f32);
        for _ in 0..8 { next_frame().await; }
        anyhow::ensure!(screen_width() as u32 == width && screen_height() as u32 == height,
            "Presentation viewport was constrained to {} x {}", screen_width(), screen_height());
        for page in ["play", "pause", "death"] {
            let mut stats = Stats::preview();
            if page == "death" { stats.damage(10000.); }
            hud.announce("A new chapter is ready. Your toys and progress have been carried into this visit. Explore the room at your own pace; you can open the main menu whenever you need to save, load, or adjust your controls.");
            for frame in 0..3 {
                let view = HudView::capture(&crate::input::Input::default());
                set_default_camera();
                clear_background(Color::from_hex(0x242228));
                hud.draw(&stats, &catalog, false, &view, &prefs);
                if page == "pause" {
                    hud.ui.paused("P or click to resume", false);
                } else if page == "play" {
                    hud.draw_notice(&view, &prefs);
                    boss_meter(&hud.ui, "Encounter", 0.6);
                    crate::story::draw_subtitle(
                        "The path winds through the room. Look around carefully, then choose where to go next.",
                        "Alice", "E", false, 1., 8., prefs.subtitle_font, &hud.ui);
                }
                if frame == 2 {
                    crate::viewer::save_capture(&output.join(format!("{width}x{height}-{page}.png")))?;
                }
                next_frame().await;
            }
        }
        println!("PASS presentation layout {width}x{height}");
    }
    Ok(())
}
#[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
fn hud_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("LOOKING_GLASS_HUD_TRACE").is_some())
}

pub(crate) fn inventory_hit() -> Option<usize> {
    if !is_mouse_button_pressed(MouseButton::Left)
        || !crate::menu::pointer_input_allowed(
            crate::preferences::Preferences::vita_emulation(),
            is_key_down(KeyCode::Enter), is_key_released(KeyCode::Enter))
    {
        return None;
    }
    let p = Vec2::from(mouse_position());
    let hit = (0..10).find(|&i| slot(i).contains(p));
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    if hud_trace_enabled() {
        if let Some(index) = hit {
            println!("HUD_INVENTORY_HIT slot={index}");
        }
    }
    hit
}

fn slot(index: usize) -> Rect {
    let width = (screen_width() - 48.).clamp(400., 900.);
    let gap = 10.;
    let cell = (width - gap * 4.) / 5.;
    let height = (screen_height() * 0.23).clamp(100., 160.);
    let top = (screen_height() - height * 2. - gap) / 2. + 15.;
    Rect::new(
        (screen_width() - width) / 2. + (index % 5) as f32 * (cell + gap),
        top + (index / 5) as f32 * (height + gap),
        cell,
        height,
    )
}

// Project the original HUD meshes in their authored Y/Z plane. Using their UVs
// avoids drawing unused opaque atlas areas around the frames and glass.
fn bounds(points: &[Vec3]) -> (Vec2, Vec2) {
    points.iter().fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| {
            let q = vec2(p.y, p.z);
            (lo.min(q), hi.max(q))
        },
    )
}
#[allow(clippy::too_many_arguments)]
fn tan_picture(
    model: &crate::tan::Model,
    frame: f32,
    texture: &Texture2D,
    base: Vec2,
    min: Vec2,
    max: Vec2,
    scale: f32,
    mirror: bool,
    color: Color,
    scratch: &mut TanScratch,
) {
    for surface in &model.surfaces {
        let TanScratch { positions, triangles, vertices, indices, .. } = scratch;
        vertices.clear();
        indices.clear();
        surface_geometry(surface, frame, base, min, max, scale, mirror, color, positions, triangles, vertices, indices);
        draw_buffers(vertices, indices, texture);
    }
}

/// Every surface of one model frame, appended to the given buffers.
#[allow(clippy::too_many_arguments)]
fn tan_geometry(
    model: &crate::tan::Model,
    frame: f32,
    base: Vec2,
    min: Vec2,
    max: Vec2,
    scale: f32,
    mirror: bool,
    color: Color,
    positions: &mut Vec<Vec3>,
    triangles: &mut Vec<[u16; 3]>,
    vertices: &mut Vec<Vertex>,
    indices: &mut Vec<u16>,
) {
    for surface in &model.surfaces {
        surface_geometry(surface, frame, base, min, max, scale, mirror, color, positions, triangles, vertices, indices);
    }
}

/// Interpolate one surface, sort its triangles back to front along the
/// authored depth axis and append it in screen space.
#[allow(clippy::too_many_arguments)]
fn surface_geometry(
    surface: &crate::tan::Surface,
    frame: f32,
    base: Vec2,
    min: Vec2,
    max: Vec2,
    scale: f32,
    mirror: bool,
    color: Color,
    positions: &mut Vec<Vec3>,
    triangles: &mut Vec<[u16; 3]>,
    vertices: &mut Vec<Vertex>,
    indices: &mut Vec<u16>,
) {
    let f = frame.clamp(0., (surface.frames.len() - 1) as f32);
    let lo = f.floor() as usize;
    let hi = (lo + 1).min(surface.frames.len() - 1);
    positions.clear();
    positions.extend(surface.frames[lo].iter().zip(&surface.frames[hi]).map(|(a, b)| a.lerp(*b, f.fract())));
    triangles.clear();
    triangles.extend(surface.indices.chunks_exact(3).map(|t| [t[0], t[1], t[2]]));
    let depth = |t: &[u16; 3]| t.iter().map(|&i| positions[i as usize].x).sum::<f32>();
    triangles.sort_by(|a, b| depth(a).total_cmp(&depth(b)));
    let Ok(offset) = u16::try_from(vertices.len()) else { return };
    indices.extend(triangles.iter().flatten().map(|&i| i + offset));
    vertices.extend(positions.iter().zip(&surface.uv).map(|(p, &uv)| {
        let x = if mirror { max.x - p.y } else { p.y - min.x };
        Vertex {
            position: vec3(base.x + x * scale, base.y + (max.y - p.z) * scale, 0.),
            uv,
            color: color.into(),
            normal: Vec4::ZERO,
        }
    }));
}

/// Draw reused buffers without giving them up: the mesh borrows their
/// storage for the call and hands it back.
fn draw_buffers(vertices: &mut Vec<Vertex>, indices: &mut Vec<u16>, texture: &Texture2D) {
    crate::sim_maps::count("imm_hud_mesh", 1);
    let mesh = Mesh::new(crate::mesh::MeshData {
        upload_identity: None,
        surface: None,
        vertices: std::mem::take(vertices),
        indices: std::mem::take(indices),
        texture: Some(texture.clone()),
    });
    draw_mesh(&mesh);
    let data = mesh.into_data();
    *vertices = data.vertices;
    *indices = data.indices;
}

/// The port's power countdown text as `(text, y, colour)`, with `y` in overlay units. The 2011
/// release draws no numeric countdown for the Rage Box, the other power-ups or the Pocket
/// Watch; `hud_timers` off hides all of these labels to match it.
fn timer_labels(stats: &Stats, prefs: &crate::preferences::Preferences) -> Vec<(String, f32, u32)> {
    let mut labels = Vec::new();
    if !prefs.hud_timers {
        return labels;
    }
    if let Some((kind, time)) = stats.active_power() {
        labels.push((format!("{}  {:.0}s", kind.name(), time.ceil()), 76., 0xc2cce8));
    }
    if stats.powers.stopped > 0. {
        labels.push((format!("Time stopped  {:.0}s", stats.powers.stopped.ceil()), 100., 0xd8c09c));
    } else if stats.selected() == 9 && stats.powers.recharge > 0. {
        labels.push((format!("Watch ready in {:.0}s", stats.powers.recharge.ceil()), 100., 0xd8c09c));
    }
    labels
}

#[cfg(test)]
mod timer_label_tests {
    use super::*;
    use crate::preferences::Preferences;

    #[test]
    fn countdown_text_follows_the_hud_timers_preference() {
        let shown = Preferences::default();
        let hidden = Preferences { hud_timers: false, ..Preferences::default() };
        assert!(shown.hud_timers, "on by default: existing HUD output is unchanged");
        let mut stats = Stats::default();
        assert!(timer_labels(&stats, &shown).is_empty(), "nothing to count down");
        stats.powers.rage = 12.3;
        stats.powers.stopped = 4.2;
        let texts: Vec<_> = timer_labels(&stats, &shown).into_iter().map(|(t, y, _)| (t, y)).collect();
        assert_eq!(texts, [(format!("{}  13s", crate::powerups::Kind::Rage.name()), 76.),
            ("Time stopped  5s".to_owned(), 100.)]);
        assert!(timer_labels(&stats, &hidden).is_empty());
        // The recharge line shows only with the Pocket Watch selected.
        stats.powers = Default::default();
        stats.powers.recharge = 7.5;
        assert!(timer_labels(&stats, &shown).is_empty());
        stats.grant_weapons();
        assert!(stats.select(9));
        assert_eq!(timer_labels(&stats, &shown)[0].0, "Watch ready in 8s");
        assert!(timer_labels(&stats, &hidden).is_empty());
    }
}

#[cfg(test)]
mod presentation_tests {
    use super::*;

    fn flash_after_hit(damage: f32) -> Vec<f32> {
        let mut flash = DamageFlash::default();
        flash.observe(10000.);
        flash.observe(10000. - damage);
        (0..12).map(|_| {
            flash.advance(SERVER_FRAME);
            flash.alpha()
        }).collect()
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn damage_flash_follows_the_retail_alpha_law() {
        // Small hits count as 10: max(0, 0) + 10 * 0.001 clamps to the 0.2
        // floor, then one 0.06 decay before the frame is published.
        let small = flash_after_hit(3.);
        assert!(close(small[0], 0.14), "{small:?}");
        assert!(close(small[1], 0.08) && close(small[2], 0.02), "{small:?}");
        assert_eq!(small[3], 0.);
        // 250 damage: 0.25, decayed to 0.19.
        assert!(close(flash_after_hit(250.)[0], 0.19));
        // The ceiling holds whatever the hit.
        assert!(close(flash_after_hit(5000.)[0], 0.54));
        // Decay is 0.06 per 50 ms server frame, 1.2 alpha per second.
        let big = flash_after_hit(5000.);
        assert!(close(big[0] - big[1], FLASH_DECAY) && close(big[8], 0.06), "{big:?}");
        // Float decay leaves a residue of a few 1e-9 for one more frame.
        assert!(big[9] < 1e-6 && big[10] == 0., "{big:?}");
    }

    #[test]
    fn damage_flash_stacks_runs_on_server_frames_and_clears_on_death() {
        let mut flash = DamageFlash::default();
        flash.observe(100.);
        flash.observe(70.);
        flash.advance(0.03);
        assert_eq!(flash.alpha(), 0., "no server frame has run yet");
        flash.advance(0.02);
        assert!(close(flash.alpha(), 0.14));
        // A second hit adds to the decayed alpha before clamping.
        flash.observe(10.);
        flash.advance(SERVER_FRAME);
        assert!(close(flash.alpha(), (0.14_f32 + 0.06).clamp(0.2, 0.6) - 0.06));
        // Healing never flashes; death zeroes the state.
        flash.observe(100.);
        flash.observe(0.);
        flash.advance(SERVER_FRAME);
        assert_eq!(flash.alpha(), 0.);
        // Paused frames hold the flash.
        let mut held = DamageFlash::default();
        held.observe(50.);
        held.observe(20.);
        held.advance(SERVER_FRAME);
        held.advance(0.);
        assert!(close(held.alpha(), 0.14));
    }

    #[test]
    fn letterbox_bars_cover_the_unchanged_picture() {
        assert_eq!(letterbox_bars(960., 544., 0.), None);
        let fraction = 4095. / 32767.;
        let [top, bottom] = letterbox_bars(960., 544., fraction).unwrap();
        assert!((top.h - 68.).abs() < 0.05, "68 px per bar at 544");
        assert_eq!((top.x, top.y, top.w), (0., 0., 960.));
        assert_eq!((bottom.x, bottom.w, bottom.h), (0., 960., top.h));
        assert!((bottom.y + bottom.h - 544.).abs() < 1e-4);
        // Halfway through `letterbox 1` the bars are half height.
        let [half, _] = letterbox_bars(960., 544., fraction * 0.5).unwrap();
        assert!((half.h - 34.).abs() < 0.05);
    }

    #[test]
    fn meter_stages_pulse_scroll_and_layer_as_authored() {
        let specs = crate::materials::parse(
            "ui/ui_health\n{\nsort decal\ncull disable\n{\nnodepthtest\nmap models/ui/pieces/main/skin_health02.tga\n\
             rgbGen wave sin 1 .4 0 .1\ntcMod scroll -0.2 -0.2\n}\n{\nnodepthtest\nmap textures/liquid/grey1.tga\n\
             blendfunc gl_one gl_one\ntcmod scale .5 1.5\ntcmod scroll .3 .3\n}\n}\n",
        ).unwrap();
        let stages = &specs["ui/ui_health"].stages;
        assert_eq!(stages.len(), 2);
        let layer = |stage: &crate::materials::Stage| FluidStage {
            stage: stage.clone(),
            additive: stage.blend == crate::materials::Blend::Add,
        };
        let (pulse, liquid) = (layer(&stages[0]), layer(&stages[1]));
        assert!(!pulse.additive && liquid.additive);
        // rgbGen wave sin 1 .4 0 .1, clamped to 0..1: a 10 s pulse down to 0.6.
        assert_eq!(pulse.color(0.).r, 1.);
        assert!(close(pulse.color(7.5).r, 0.6));
        assert_eq!(pulse.color(2.5).r, 1., "the crest clamps at 1");
        assert_eq!(liquid.color(3.).r, 1.);
        // Scale, then scroll, wrapped to whole texels.
        let t = 10.;
        let shift = liquid.shift(t);
        assert_eq!(shift, vec2(3., 3.));
        let uv = liquid.uv(vec2(1., 1.), shift, t);
        assert!((uv - vec2(0.5, 1.5)).length() < 1e-5, "{uv:?}");
        let base = pulse.uv(vec2(0.25, 0.5), pulse.shift(t), t);
        assert!((base - vec2(0.25, 0.5)).length() < 1e-5, "-0.2 * 10 is a whole wrap: {base:?}");
    }
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn foldout_swaps_at_the_hinge_while_riser_remains_value_driven() {
        let mut card = Foldout::default();
        card.select(Some(0));
        assert_eq!(card.frame(101), 100.);
        card.select(Some(1));
        card.advance(0.25, 1.);
        assert_eq!((card.displayed, card.frame(101)), (Some(0), 25.));
        card.select(Some(7));
        card.advance(0.25, 1.);
        assert_eq!((card.displayed, card.frame(101)), (Some(7), 50.));
        card.advance(0.25, 1.);
        card.select(None);
        assert_eq!(card.frame(101), 25.);
        card.advance(1., 1.);
        assert_eq!(card.displayed, None);
        assert_eq!(riser_frame(75., 101), 25.);
        assert_eq!(riser_frame(0., 21), 20.);
        assert_eq!(riser_frame(250., 21), 0.);
    }

    #[test]
    fn demon_dice_icon_follows_the_owned_dice_count() {
        let dice = WEAPONS.iter().position(|(id, _)| *id == "demondice").unwrap();
        assert_eq!(dice, 6);
        assert_eq!(dice_icon_tier("demondice", 0), None);
        assert_eq!(dice_icon_tier("demondice", 1), None);
        assert_eq!(dice_icon_tier("demondice", 2), Some(0));
        assert_eq!(dice_icon_tier("demondice", 3), Some(1));
        assert_eq!(dice_icon_tier("demondice", 9), Some(1));
        for (id, _) in WEAPONS.iter().filter(|(id, _)| *id != "demondice") {
            assert_eq!(dice_icon_tier(id, 3), None, "{id}");
        }
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return };
        let mut assets = Assets::open(std::path::Path::new(&base)).unwrap();
        for n in 1..=3 {
            let image = texture::decode(&mut assets, &format!("models/ui/dice{n}.ftx")).unwrap();
            assert!(image.width > 0 && image.height > 0, "dice{n}");
        }
    }

    #[test]
    fn announce_before_and_after_tick() {
        let mut notice = Notice::default();
        let mut ops = vec![HudOp::Announce("first".into()), HudOp::Tick(1.)];
        notice.apply(&mut ops);
        assert_eq!(notice.message, "first");
        assert_eq!(notice.remaining, 2.5);

        ops.extend([HudOp::Tick(1.), HudOp::Announce("second".into())]);
        notice.apply(&mut ops);
        assert_eq!(notice.message, "second");
        assert_eq!(notice.remaining, 3.5);
        assert!(ops.is_empty());
    }

    #[test]
    fn two_announces_in_one_frame_keep_the_last_duration() {
        let mut notice = Notice::default();
        let mut ops = vec![
            HudOp::Announce("x".repeat(200).into()),
            HudOp::Announce("last".into()),
            HudOp::Tick(0.5),
        ];
        notice.apply(&mut ops);
        assert_eq!(notice.message, "last");
        assert_eq!(notice.remaining, 3.);
    }

    #[test]
    fn early_exit_keeps_the_notice_until_the_next_hud_pass() {
        let mut notice = Notice::default();
        let mut ops = vec![HudOp::Announce("early".into())];
        // The first iteration exits before its tick and before HUD apply.
        assert!(notice.message.is_empty());

        ops.push(HudOp::Tick(0.25));
        notice.apply(&mut ops);
        assert_eq!(notice.message, "early");
        assert_eq!(notice.remaining, 3.25);
        assert!(ops.is_empty());
    }
}
