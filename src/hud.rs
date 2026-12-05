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
    liquids: [Texture2D; 2],
    notice: Notice,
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
            liquids: [
                load(assets, "models/ui/pieces/main/skin_health02.ftx")?,
                load(assets, "models/ui/pieces/main/skin_mana01.ftx")?,
            ],
            notice: Notice::default(),
        })
    }
    pub fn announce(&mut self, text: impl Into<String>) {
        self.notice.announce(text);
    }
    pub(crate) fn apply(&mut self, ops: &mut Vec<HudOp>) {
        let dt: f32 = ops.iter().filter_map(|op| match op {
            HudOp::Tick(dt) => Some(*dt),
            _ => None,
        }).sum();
        for state in self.fold_states.get_mut().iter_mut() {
            state.advance(dt, self.fold_duration);
        }
        self.notice.apply(ops);
    }
    pub fn draw_notice(&self, view: &HudView, prefs: &crate::preferences::Preferences) {
        if self.notice.remaining > 0. && !self.notice.message.is_empty() {
            let text = crate::prompts::shown(&self.notice.message, view, prefs);
            // Leave the top-center encounter meter unobstructed.
            self.ui.toast(&text, 80. * crate::ui::overlay_scale());
        }
    }
    fn icon(&self, index: usize, r: Rect, color: Color) {
        self.foldout_icon(&self.icons[index], r, false, 0., color);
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
        tan_picture(
            model,
            frame,
            texture,
            base,
            min,
            max,
            scale,
            mirror,
            color,
        );
    }
    fn meter(&self, index: usize, value: f32, x: f32, y: f32, scale: f32) {
        let (min, max) = bounds(&self.bar.surfaces[0].frames[0]);
        let base = vec2(x, y);
        let scale = scale * METER_SCALE;
        tan_picture(
            &self.back,
            0.,
            &self.back_texture,
            base,
            min,
            max,
            scale,
            index == 1,
            WHITE,
        );
        tan_picture(
            &self.riser,
            riser_frame(value, self.riser.surfaces[0].frames.len()),
            &self.liquids[index],
            base,
            min,
            max,
            scale,
            index == 1,
            WHITE,
        );
        tan_picture(
            &self.bar,
            0.,
            &self.meters[index],
            base,
            min,
            max,
            scale,
            index == 1,
            WHITE,
        );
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
            if let Some((kind, time)) = stats.active_power() {
                self.ui.label(
                    &format!("{}  {:.0}s", kind.name(), time.ceil()),
                    24. * text_scale,
                    76. * text_scale,
                    18. * text_scale,
                    Color::from_hex(0xc2cce8),
                );
            }
            if stats.powers.stopped > 0. {
                self.ui.label(
                    &format!("Time stopped  {:.0}s", stats.powers.stopped.ceil()),
                    24. * text_scale,
                    100. * text_scale,
                    18. * text_scale,
                    Color::from_hex(0xd8c09c),
                );
            } else if stats.selected() == 9 && stats.powers.recharge > 0. {
                self.ui.label(
                    &format!("Watch ready in {:.0}s", stats.powers.recharge.ceil()),
                    24. * text_scale,
                    100. * text_scale,
                    18. * text_scale,
                    Color::from_hex(0xd8c09c),
                );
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
                &self.icons[selected], weapon_rect, false,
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
        self.meter(0, stats.sanity(), 24. * s, y, s);
        self.meter(1, stats.will(), w - 48. * s, y, s);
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
            self.ui.center(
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
        self.ui.center(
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
        self.ui.center(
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
            self.ui.center(
                &self.notice.message,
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
                    hud.ui.paused("P or click to resume");
                } else if page == "play" {
                    hud.draw_notice(&view, &prefs);
                    boss_meter(&hud.ui, "Encounter", 0.6);
                    crate::story::draw_subtitle(
                        "The path winds through the room. Look around carefully, then choose where to go next.",
                        "Alice", "E", 1., 8., &hud.ui);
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
) {
    for surface in &model.surfaces {
        let f = frame.clamp(0., (surface.frames.len() - 1) as f32);
        let lo = f.floor() as usize;
        let hi = (lo + 1).min(surface.frames.len() - 1);
        let positions = surface.frames[lo]
            .iter()
            .zip(&surface.frames[hi])
            .map(|(a, b)| a.lerp(*b, f.fract()))
            .collect::<Vec<_>>();
        let mut triangles = surface.indices.chunks_exact(3).collect::<Vec<_>>();
        triangles.sort_by(|a, b| {
            let depth = |t: &&[u16]| t.iter().map(|&i| positions[i as usize].x).sum::<f32>();
            depth(a).total_cmp(&depth(b))
        });
        let indices = triangles.into_iter().flatten().copied().collect();
        let vertices = positions
            .iter()
            .zip(&surface.uv)
            .map(|(p, &uv)| {
                let x = if mirror { max.x - p.y } else { p.y - min.x };
                Vertex {
                    position: vec3(base.x + x * scale, base.y + (max.y - p.z) * scale, 0.),
                    uv,
                    color: color.into(),
                    normal: Vec4::ZERO,
                }
            })
            .collect();
        crate::sim_maps::count("imm_hud_mesh", 1);
        draw_mesh(&Mesh::new(crate::mesh::MeshData { upload_identity: None, surface: None,
            vertices,
            indices,
            texture: Some(texture.clone()),
        }));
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
