//! Cosmetic world-space aim marker using the supplied target emitter.
use crate::{assets::Assets, combat, environment::Atmosphere, particles::Attached};
use anyhow::{ensure, Context, Result};
use macroquad::prelude::*;
use std::sync::Arc;

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct Rule {
    kind: u8,
    min_range: f32,
    range: f32,
    alternate: Option<(u8, f32, f32)>,
}
const _: fn() = || {
    fn send<T: Send>() {}
    send::<Vec<Rule>>();
};

impl Rule {
    fn read(text: &str) -> Result<Self> {
        let mut rule = Self {
            kind: 1,
            min_range: 0.,
            range: 1000.,
            alternate: None,
        };
        let lines = crate::materials::lines(text);
        for alternate in [false, true] {
            let mut selected = (rule.kind, rule.min_range, rule.range);
            for line in lines.iter() {
                let offset = usize::from(alternate);
                if (line[0] == "alternate") != alternate {
                    continue;
                }
                match line.get(offset).map(String::as_str) {
                    Some("reticle") => selected.0 = line.get(offset + 1).context("Missing reticle kind")?.parse()?,
                    Some("minrange") => selected.1 = line.get(offset + 1).context("Missing minimum aim range")?.parse()?,
                    Some("maxrange") => selected.2 = line.get(offset + 1).context("Missing maximum aim range")?.parse()?,
                    _ => {}
                }
            }
            ensure!(
                selected.0 <= 4 && (1. ..=30000.).contains(&selected.2)
                    && (0. ..=selected.2).contains(&selected.1),
                "Invalid aim marker rule"
            );
            if alternate {
                if selected != (rule.kind, rule.min_range, rule.range) {
                    rule.alternate = Some(selected);
                }
            } else {
                (rule.kind, rule.min_range, rule.range) = selected;
            }
        }
        Ok(rule)
    }
    fn for_mode(mut self, alternate: bool) -> Self {
        if alternate {
            if let Some(fields) = self.alternate {
                (self.kind, self.min_range, self.range) = fields;
            }
        }
        self
    }
}

pub(crate) fn weapon_autoaim(text: &str) -> bool {
    crate::materials::lines(text).iter().any(|line| {
        line[0] == "autoaim" && line.get(1).is_none_or(|value| value != "0")
    })
}

fn endpoint(ctx: &combat::Context<'_>, eye: Vec3, direction: Vec3, rule: Rule) -> Option<Vec3> {
    if rule.kind == 0 || !eye.is_finite() {
        return None;
    }
    let direction = direction.try_normalize()?;
    let end = eye + direction * rule.range;
    // Start at the player's sight origin so a nearby wall cannot be skipped by
    // an authored minimum range. The view camera may be behind or beside Alice.
    let wall = ctx.world.sweep(eye, end, Vec3::ZERO);
    if wall.start_solid || wall.all_solid {
        return None;
    }
    let fraction = combat::contact(ctx, eye, end, 0.).map_or(wall.fraction, |(_, f)| f);
    if fraction * rule.range < rule.min_range {
        return None;
    }
    // Native endpoint markers float in front of the contact rather than z-fight
    // with its surface. A ray without contact still has a bounded marker.
    Some(eye.lerp(end, fraction * 0.9))
}

/// `sprites/meta.ftx` and `sprites/metared.ftx` are 16 x 16 px images.
const RETICLE_SPRITE_PIXELS: f32 = 16.;
/// Both `fx_emitter_target.tik` emitters draw their sprite at `scale 1.35`.
const RETICLE_TIKI_SCALE: f32 = 1.35;
/// A retail `.spr` quad is its image size in world units times the TIKI scale:
/// one sprite is 21.6 u wide. G0.1 capture 4 agrees: a single sprite there is
/// 12 of 81 px tall at 430 u of depth and 37 of 178 px at 210 u, so 16 to 23 u
/// against the 109 u span of the two sprites orbiting the Card Guard.
const RETICLE_WORLD_DIAMETER: f32 = RETICLE_SPRITE_PIXELS * RETICLE_TIKI_SCALE;
/// One scale for every distance; perspective alone sizes the marker on screen.
/// `use_sprite_dimensions` already maps the 16 px image onto the emitter's
/// 64-unit quad baseline. The `max(1, d * 8 / 8192)` rule at fgame
/// `0x100b0560` scales `crosshair.spr`, which the data does not contain.
const RETICLE_SCALE: f32 = 1.;
/// Births per second over the authored `spawnrate`. The cgame emitter loop
/// (`0x30017f06`) spawns `trunc(dt_ms / I)` births a frame with `I = 1000 / 150`
/// ms and drops the remainder: 4 births per 33 ms frame and 2 per 16 or 17 ms
/// frame, so `spawnrate 150` gives 120 births a second at 30 and 60 fps.
const RETICLE_BIRTH_RATIO: f32 = 120. / 150.;
/// TIKI `reticlesize` (fgame Sentient `+0x330`): the orbit radius of the paired
/// reticles around a target of that model. `reticle_sizes_match_the_stock_tikis`
/// checks every stock TIKI that sets it.
const RETICLE_SIZES: [(&str, f32); 10] = [
    ("c_centipede", 30.),
    ("c_jabberwock", 100.),
    ("c_madhatter", 64.),
    ("c_magmamen", 64.),
    ("c_q2_body", 512.),
    ("c_q2_t01", 96.),
    ("c_q2_t02", 96.),
    ("c_q2_t03", 96.),
    ("c_q2_t04", 96.),
    ("c_queen1", 128.),
];
/// The `reticlesize` of a stock TIKI model.
pub(crate) fn reticle_size(model: &str) -> Option<f32> {
    RETICLE_SIZES.iter().find(|(name, _)| *name == model).map(|(_, size)| *size)
}
/// Seconds after the last lock that the reticle keeps full alpha.
const LOCK_HOLD: f32 = 10.;
/// Alpha the reticle settles at long after the last lock.
const LOCK_FLOOR: f32 = 0.15;
/// The reticle entity alpha (fgame `0x10064d50`), fed to the emitters as their
/// parent alpha: 1 while locked and for 10 s after, then down 0.1 a second to
/// 0.15. `since_lock` counts from the last frame with a target lock, or from the
/// visit start before any lock, as retail counts from `level.time` 0.
///
/// Brightness: `meta` and `metared` draw `GL_ONE GL_ONE` with `rgbGen vertex`, so
/// a particle adds `texture.rgb * alpha * fade`. With 120 births a second and
/// `life 0.15`, about 18 particles overlap on one point and their fades sum to
/// about 9, so a fresh lock adds nine times the dark `meta` texel (centre
/// 0x24 0x2e 0x7e) and the centre clips. At the 0.15 floor the stack adds about
/// 1.35 times the texel. The quad stays 21.6 u wide either way; only the
/// summed colour changes.
fn lock_alpha(since_lock: f32) -> f32 {
    if since_lock < LOCK_HOLD {
        1.
    } else {
        (1. - (since_lock - LOCK_HOLD) * 0.1).max(LOCK_FLOOR)
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq))]
struct Marker {
    origin: Vec3,
    direction: Vec3,
    scale: f32,
    orbit: Option<(usize, f32)>,
    red: bool,
}

impl Marker {
    fn resolve(ctx: &combat::Context<'_>, sight: &Sight, rule: Rule) -> Option<Self> {
        let direction = sight.direction.try_normalize()?;
        let origin = endpoint(ctx, sight.eye, direction, rule)?;
        // Kind 2 uses paired target markers when a candidate is available; the
        // retail function has no facing gate for it. Kind 3 first applies the
        // mallet facing test (cosine .95). The port picks the best-aligned visible
        // candidate in range; the retail candidate choice upstream is not traced.
        let orbit = match rule.kind {
            2 | 3 => ctx.targets.iter().copied().filter_map(|t| {
                let offset = t.center - sight.eye;
                let distance = offset.length();
                let alignment = direction.dot(offset.try_normalize()?);
                (crate::weapons::enemy_candidate(&t)
                    && (rule.min_range..=rule.range.min(2048.)).contains(&distance)
                    && (rule.kind != 3 || alignment >= 0.95)
                    && crate::weapons::trace_candidate(ctx, sight.eye, t))
                    .then_some((t, alignment))
            }).max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.id.cmp(&a.0.id))),
            _ => None,
        };
        // The orbit radius is the target's TIKI `reticlesize`. Without one, retail
        // takes half of an unidentified edict field (`+0x24c`); the port keeps the
        // larger horizontal half extent of the target box.
        let (origin, orbit) = orbit.map_or((origin, None), |(t, _)| {
            (t.center, Some((t.id, (sight.reticle)(t.id).unwrap_or(t.half.x.max(t.half.y)))))
        });
        Some(Self { origin, direction, scale: RETICLE_SCALE, orbit, red: rule.kind == 4 })
    }

    fn pose(self, clock: f32, opposite: bool) -> crate::skeletal::Transform {
        let offset = self.orbit.map_or(Vec3::ZERO, |(_, radius)| {
            let (sin, cos) = (clock * 8.).sin_cos();
            let sign = if opposite { -1. } else { 1. };
            vec3(sin, cos, 0.) * (radius * sign)
        });
        crate::skeletal::Transform {
            translation: self.origin + offset,
            rotation: Quat::from_rotation_arc(Vec3::X, self.direction),
        }
    }
}

pub struct Sight<'a> {
    pub eye: Vec3,
    pub direction: Vec3,
    /// None suppresses the marker for menus, performances and unavailable weapons.
    pub weapon: Option<usize>,
    pub alternate: bool,
    /// The `reticlesize` behind a target id, from its level or NPC owner.
    pub reticle: &'a dyn Fn(usize) -> Option<f32>,
}
/// A sight lookup for targets without a `reticlesize`.
pub(crate) fn no_reticle_size(_: usize) -> Option<f32> {
    None
}
#[cfg_attr(test, derive(Debug, PartialEq))]
pub(crate) struct Input { generation:u64, scene_visit:u64, point:Option<(usize,Marker)> }

impl Input {
    pub(crate) fn capture(
        rules: &[Rule],
        ctx: &combat::Context<'_>,
        sight: &Sight<'_>,
        generation: u64,
        scene_visit: u64,
    ) -> Self {
        let point = sight.weapon.and_then(|weapon| {
            let rule = rules.get(weapon)?.for_mode(sight.alternate);
            Some((weapon, Marker::resolve(ctx, sight, rule)?))
        });
        Self { generation, scene_visit, point }
    }
}
pub struct Pointer {
    visit:crate::render_snapshot::RenderVisit,
    effects: [Attached; 2],
    rules: Arc<[Rule]>,
    age: f32,
    previous: Option<(usize, Marker)>,
    /// Seconds since the last target lock, for `lock_alpha`.
    since_lock: f32,
}
impl Pointer {
    pub fn load(assets: &mut Assets) -> Result<Self> {
        let mut rules = Vec::new();
        for (name, _) in crate::inventory::WEAPONS {
            rules.push(Rule::read(&String::from_utf8_lossy(
                &assets.read(&format!("models/w_{name}.tik"))?,
            ))?);
        }
        let materials = crate::texture::read_materials(assets)?;
        let mut effect = Attached::load(assets, "fx_emitter_target", &materials)?
            .context("Missing aim marker emitters")?;
        effect.use_sprite_dimensions();
        effect.scale_rate(RETICLE_BIRTH_RATIO);
        Ok(Self {
            visit: Default::default(),
            effects: [effect.fork(), effect],
            rules: rules.into(),
            age: 0.,
            previous: None,
            since_lock: 0.,
        })
    }
    pub fn draw(
        &mut self,
        ctx: &combat::Context<'_>,
        sight: Sight<'_>,
        dt: f32,
        camera: Vec3,
        atmosphere: &Atmosphere,
    ) {
        let input=self.resolve(ctx,&sight,self.visit.id());
        self.draw_input(&input,self.visit.id(),dt,camera,atmosphere);
    }
    /// Copy the CPU inputs once while the pointer is on the owner.
    pub(crate) fn capture_rules(&self) -> (u64, Arc<[Rule]>) {
        (self.visit.id(), Arc::clone(&self.rules))
    }

    pub(crate) fn resolve(&self,ctx:&combat::Context<'_>,sight:&Sight<'_>,scene_visit:u64)->Input {
        Input::capture(&self.rules, ctx, sight, self.visit.id(), scene_visit)
    }
    pub(crate) fn valid_input(&self,input:&Input,scene_visit:u64)->bool {
        input.generation==self.visit.id() && input.scene_visit==scene_visit && input.point.as_ref().is_none_or(|(slot,_)|*slot<self.rules.len())
    }
    pub(crate) fn draw_input(&mut self,input:&Input,scene_visit:u64,dt:f32,camera:Vec3,atmosphere:&Atmosphere) {
        assert!(self.valid_input(input,scene_visit));
        let point=input.point;
        let dt = dt.clamp(0., 0.1);
        self.since_lock = if point.is_some_and(|(_, m)| m.orbit.is_some()) { 0. } else { self.since_lock + dt };
        let Some((weapon, marker)) = point else {
            self.previous = None;
            self.age = 0.;
            return;
        };
        if self.previous.is_none_or(|(w, old)| {
            w != weapon || old.red != marker.red || old.orbit.map(|t| t.0) != marker.orbit.map(|t| t.0)
                || old.origin.distance(marker.origin) > 256.
        }) {
            self.effects = self.effects.each_ref().map(Attached::fork);
            self.age = 0.;
        }
        self.previous = Some((weapon, marker));
        self.age += dt;
        let alpha = lock_alpha(self.since_lock);
        let color = if marker.red { "red" } else { "blue" };
        let count = if marker.orbit.is_some() { 2 } else { 1 };
        for (i, effect) in self.effects[..count].iter_mut().enumerate() {
            effect.parent_alpha(alpha);
            effect.draw(
                self.age, marker.scale, |at, _| marker.pose(at, i != 0),
                |name, _, _| name == color, camera, atmosphere,
            );
        }

    }
}

pub async fn render_check(assets: &mut Assets) -> Result<()> {
    use crate::{collision::World, environment::Atmosphere};
    std::fs::create_dir_all("private/aim-pointer-captures")?;
    let world = World::fixture(&[(vec3(300., -300., -100.), vec3(310., 300., 300.))]);
    let ctx = combat::Context {
        world: &world,
        targets: &[],
    };
    let camera = Camera3D {
        position: vec3(-120., -100., 80.),
        target: vec3(270., 0., 48.),
        up: Vec3::Z,
        fovy: 60_f32.to_radians(),
        z_near: 1.,
        z_far: 10000.,
        ..Default::default()
    };
    let atmosphere = Atmosphere::default();
    let mut pointer = Pointer::load(assets)?;
    for (name, weapon, blocked, visible) in [
        ("blue", Some(0), false, true),
        ("red", Some(8), false, true),
        ("disabled-weapon", Some(6), false, false),
        ("hidden-context", None, false, false),
        ("occluded", Some(0), true, false),
    ] {
        let mut images = Vec::new();
        for draw_pointer in [false, true] {
            gl_use_default_material();
            clear_background(BLACK);
            crate::render::clear_view_depth();
            set_camera(&camera);
            crate::render_fx::begin_view(&camera, 1., &atmosphere, false);
            draw_cube(vec3(305., 0., 100.), vec3(10., 600., 400.), None, GRAY);
            if blocked {
                draw_cube(vec3(210., 0., 80.), vec3(10., 500., 400.), None, GRAY);
            }
            if draw_pointer {
                pointer.draw(
                    &ctx,
                    Sight {
                        eye: vec3(0., 0., 48.),
                        direction: Vec3::X,
                        weapon,
                        alternate: false,
                        reticle: &no_reticle_size,
                    },
                    0.1,
                    camera.position,
                    &atmosphere,
                );
            }
            crate::render_fx::finish();
            images.push(crate::character::visibility_image());
            if draw_pointer {
                crate::viewer::save_capture(std::path::Path::new(&format!(
                    "private/aim-pointer-captures/{name}.png"
                )))?;
            }
            set_default_camera();
            next_frame().await;
        }
        let pixels = crate::character::visible_pixels(&images[0], &images[1]);
        ensure!(
            if visible { pixels > 20 } else { pixels == 0 },
            "Aim marker {name}: unexpected {pixels} pixels"
        );
        println!("PASS aim marker {name}: {pixels} pixels");
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_pure_capture(assets: &mut Assets) {
    let pointer = Pointer::load(assets).unwrap();
    let (generation, rules) = pointer.capture_rules();
    assert!(Arc::ptr_eq(&rules, &pointer.capture_rules().1));
    let world = crate::collision::World::fixture(&[(vec3(100., -20., -20.), vec3(110., 20., 20.))]);
    let ctx = combat::Context { world: &world, targets: &[] };
    let visit = crate::render_snapshot::RenderVisit::default().id();
    for (eye, direction) in [(Vec3::ZERO, Vec3::X), (Vec3::ZERO, Vec3::ZERO), (Vec3::X * 105., Vec3::X)] {
        for weapon in (0..=rules.len()).map(Some).chain([None]) {
            for alternate in [false, true] {
                let sight = || Sight { eye, direction, weapon, alternate, reticle: &no_reticle_size };
                let captured = Input::capture(&rules, &ctx, &sight(), generation, visit);
                assert_eq!(captured, pointer.resolve(&ctx, &sight(), visit));
                assert!(pointer.valid_input(&captured, visit));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::World;
    #[test]
    fn marker_stops_at_the_first_world_or_actor_contact() {
        let world = World::fixture(&[(vec3(100., -100., -100.), vec3(110., 100., 100.))]);
        let mut ctx = combat::Context {
            world: &world,
            targets: &[],
        };
        let rule = Rule {
            kind: 1,
            min_range: 0.,
            range: 1000.,
            alternate: None,
        };
        let wall = endpoint(&ctx, Vec3::ZERO, Vec3::X, rule).unwrap();
        assert!((wall.x - 90.).abs() < 0.1);
        let actors = [combat::Target {
            id: 1,
            center: vec3(60., 0., 0.),
            half: Vec3::splat(10.),
        }];
        ctx.targets = &actors;
        assert!((endpoint(&ctx, Vec3::ZERO, Vec3::X, rule).unwrap().x - 45.).abs() < 0.1);
        let hidden = [combat::Target {
            center: vec3(200., 0., 0.),
            ..actors[0]
        }];
        ctx.targets = &hidden;
        assert_eq!(endpoint(&ctx, Vec3::ZERO, Vec3::X, rule), Some(wall));
        assert!(endpoint(&ctx, vec3(105., 0., 0.), Vec3::X, rule).is_none());
        assert!(endpoint(&ctx, Vec3::ZERO, Vec3::ZERO, rule).is_none());
        assert!(endpoint(&ctx, Vec3::ZERO, Vec3::X, Rule { kind: 0, ..rule }).is_none());
        assert_eq!(
            endpoint(&ctx, Vec3::ZERO, Vec3::Y, rule),
            Some(Vec3::Y * 900.)
        );
    }
    #[test]
    fn marker_modes_inherit_fields_and_use_authored_minimum_range() {
        let rule = Rule::read(
            "// reticle 0\nreticle 2\nalternate reticle 3\nmaxrange 3000\nalternate maxrange 6000\nminrange 50\nalternate minrange 300",
        )
        .unwrap();
        assert_eq!(rule.kind, 2);
        assert_eq!(rule.range, 3000.);
        let alt = rule.for_mode(true);
        assert_eq!((alt.kind, alt.min_range, alt.range), (3, 300., 6000.));
        let world = World::fixture(&[(vec3(100., -50., -50.), vec3(105., 50., 50.))]);
        let ctx = combat::Context { world: &world, targets: &[] };
        assert!(endpoint(&ctx, Vec3::ZERO, Vec3::X, rule).is_some());
        assert!(endpoint(&ctx, Vec3::ZERO, Vec3::X, alt).is_none());
        assert_eq!(Rule::read("").unwrap().kind, 1);
        assert!(Rule::read("maxrange NaN").is_err());
    }
    #[test]
    fn trace_and_paired_target_reticles_have_distinct_poses() {
        let world = World::fixture(&[]);
        let targets = [combat::Target { id: 2, center: vec3(400., 160., 0.), half: Vec3::splat(18.) }];
        let ctx = combat::Context { world: &world, targets: &targets };
        let sight = Sight { eye: Vec3::ZERO, direction: Vec3::X, weapon: Some(0), alternate: false, reticle: &no_reticle_size };
        let base = Rule::read("").unwrap();
        let marker = |kind| Marker::resolve(&ctx, &sight, Rule { kind, ..base }).unwrap();
        assert_eq!(marker(1).origin, Vec3::X * 900.);
        assert!(marker(4).red);
        assert!(marker(3).orbit.is_none());
        let pair = marker(2);
        assert_eq!(pair.orbit, Some((2, 18.)));
        assert_eq!(pair.pose(0., false).translation, targets[0].center + Vec3::Y * 18.);
        assert_eq!(pair.pose(0., true).translation, targets[0].center - Vec3::Y * 18.);
        assert_eq!(pair.scale, RETICLE_SCALE);
    }

    /// Screen width in pixels of a world-space width at a camera depth.
    fn projected(width: f32, depth: f32, screen_height: f32, fovy_degrees: f32) -> f32 {
        width * (screen_height * 0.5) / ((fovy_degrees.to_radians() * 0.5).tan() * depth)
    }

    /// Quad width the port draws: `Attached` radius `32 * scale * size`, with
    /// `use_sprite_dimensions` scaling `size` by the image width over 64.
    fn drawn_width(sprite_pixels: f32, tiki_scale: f32, scale: f32) -> f32 {
        2. * 32. * tiki_scale * (sprite_pixels / 64.) * scale
    }

    #[test]
    fn reticle_is_one_retail_sprite_wide() {
        let width = drawn_width(RETICLE_SPRITE_PIXELS, RETICLE_TIKI_SCALE, RETICLE_SCALE);
        assert!((width - RETICLE_WORLD_DIAMETER).abs() < 1e-4, "{width}");
        assert!((width - 21.6).abs() < 1e-4, "{width}");
        // G0.1 capture 4 single-sprite height: 12/81 and 37/178 of the 109 u span.
        let (far, near): (f32, f32) = (12. / 81. * 109., 37. / 178. * 109.);
        assert!((16. ..=23.).contains(&far) && (16. ..=23.).contains(&near), "{far} {near}");
        assert!(width >= far.min(near) * 0.95 && width <= far.max(near) * 1.05, "{width}");
        assert!(width < 30., "the 109 u orbit span is not one sprite");
    }

    /// The cgame emitter count loop (`0x30017f06`) for `spawnrate 150` over one
    /// second of equal integer-millisecond frames.
    fn retail_births(frame_ms: &[i64]) -> usize {
        let interval = 1000. / 150.;
        let (mut now, mut last, mut births) = (0_i64, 0_i64, 0);
        while now < 1000 {
            for &step in frame_ms {
                now += step;
                let mut dt = (now - last) as f64;
                let count = (dt / interval) as usize;
                if count == 1 {
                    births += 1;
                    last = now;
                } else if count >= 2 {
                    while dt > interval {
                        last = now;
                        dt = (dt - interval).trunc();
                        births += 1;
                    }
                }
            }
        }
        births
    }

    #[test]
    fn reticle_births_follow_the_retail_frame_loop() {
        assert_eq!(retail_births(&[33, 33, 34]), 120);
        assert_eq!(retail_births(&[16, 17, 17]), 120);
        assert!((150. * RETICLE_BIRTH_RATIO - 120.).abs() < 1e-4);
    }

    #[test]
    fn reticle_alpha_follows_the_lock_age() {
        assert_eq!(lock_alpha(0.), 1.);
        assert_eq!(lock_alpha(9.99), 1.);
        assert_eq!(lock_alpha(10.), 1.);
        assert!((lock_alpha(15.) - 0.5).abs() < 1e-6);
        assert!((lock_alpha(18.4) - 0.16).abs() < 1e-5);
        assert_eq!(lock_alpha(18.5), LOCK_FLOOR);
        assert_eq!(lock_alpha(1e6), LOCK_FLOOR);
        // About 18 particles at mean fade 0.5 overlap on one point under GL_ONE GL_ONE.
        let stacked = 150. * RETICLE_BIRTH_RATIO * 0.15 * 0.5;
        assert!((stacked - 9.).abs() < 1e-4, "{stacked}");
        assert!((stacked * LOCK_FLOOR - 1.35).abs() < 1e-4);
    }

    #[test]
    fn paired_reticles_orbit_at_the_target_reticlesize() {
        let world = World::fixture(&[]);
        // A target to the side: kind 2 has no facing gate, kind 3 keeps cosine .95.
        let targets = [combat::Target { id: 7, center: vec3(300., 300., 0.), half: Vec3::splat(20.) }];
        let ctx = combat::Context { world: &world, targets: &targets };
        let boss = |id: usize| (id == 7).then_some(100.);
        let sight = Sight { eye: Vec3::ZERO, direction: Vec3::X, weapon: Some(0), alternate: false, reticle: &boss };
        let base = Rule::read("").unwrap();
        let pair = Marker::resolve(&ctx, &sight, Rule { kind: 2, ..base }).unwrap();
        assert_eq!(pair.orbit, Some((7, 100.)));
        assert!((pair.pose(0., false).translation - (targets[0].center + Vec3::Y * 100.)).length() < 1e-4);
        assert!(Marker::resolve(&ctx, &sight, Rule { kind: 3, ..base }).unwrap().orbit.is_none());
        assert_eq!(reticle_size("c_q2_body"), Some(512.));
        assert_eq!(reticle_size("c_cardguard"), None);
    }

    #[test]
    fn reticle_sizes_match_the_stock_tikis() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let names: Vec<String> = assets.names().filter(|n| n.ends_with(".tik")).map(str::to_owned).collect();
        let mut found = Vec::new();
        for name in names {
            let text = String::from_utf8_lossy(&assets.read(&name)?).into_owned();
            for line in crate::materials::lines(&text) {
                if line[0].eq_ignore_ascii_case("reticlesize") {
                    let model = name.trim_start_matches("models/").trim_end_matches(".tik").to_owned();
                    found.push((model, line[1].parse::<f32>()?));
                }
            }
        }
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let table: Vec<(String, f32)> = RETICLE_SIZES.iter().map(|(m, r)| (m.to_string(), *r)).collect();
        assert_eq!(found, table);
        Ok(())
    }

    #[test]
    fn retail_reticle_data_matches_the_sprite_constants() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else {
            eprintln!("Skipping retail reticle check without ALICE_BASE_DIR");
            return Ok(());
        };
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let tik = String::from_utf8_lossy(&assets.read("models/fx_emitter_target.tik")?).into_owned();
        let lines = crate::materials::lines(&tik);
        let models: Vec<_> = lines.iter().filter(|l| l[0] == "model").filter_map(|l| l.get(1).cloned()).collect();
        assert_eq!(models, ["meta.spr", "metared.spr"]);
        let scales: Vec<f32> = lines.iter().filter(|l| l[0] == "scale")
            .filter_map(|l| l.get(1)?.parse().ok()).collect();
        // The setup block's model scale, then one per emitter.
        assert_eq!(scales, [1., RETICLE_TIKI_SCALE, RETICLE_TIKI_SCALE]);
        for image in ["sprites/meta.ftx", "sprites/metared.ftx"] {
            let bytes = assets.read(image)?;
            let size = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as f32;
            assert_eq!((size(0), size(4)), (RETICLE_SPRITE_PIXELS, RETICLE_SPRITE_PIXELS), "{image}");
        }
        Ok(())
    }

    #[test]
    fn reticle_keeps_one_world_width_and_perspective_sizes_it() {
        let world = World::fixture(&[]);
        let base = Rule::read("").unwrap();
        let at = |distance: f32| {
            let targets = [combat::Target { id: 3, center: vec3(distance, 0., 0.), half: Vec3::splat(20.) }];
            let ctx = combat::Context { world: &world, targets: &targets };
            let sight = Sight { eye: Vec3::ZERO, direction: Vec3::X, weapon: Some(0), alternate: false, reticle: &no_reticle_size };
            let near_rule = Rule { kind: 2, ..base };
            let paired = Marker::resolve(&ctx, &sight, near_rule).unwrap();
            let traced = Marker::resolve(&ctx, &sight, Rule { kind: 1, ..base }).unwrap();
            (paired.scale, traced.scale)
        };
        // Alice's distance from the target no longer changes the marker size.
        for distance in [64., 210., 430., 1024., 1900.] {
            assert_eq!(at(distance), (RETICLE_SCALE, RETICLE_SCALE), "{distance}");
        }
        let width = drawn_width(RETICLE_SPRITE_PIXELS, RETICLE_TIKI_SCALE, RETICLE_SCALE);
        assert!((width - RETICLE_WORLD_DIAMETER).abs() < 1e-4);
        // Capture 4 depths: the near marker is about twice as tall on screen.
        let (near, far) = (projected(width, 210., 544., 75.), projected(width, 430., 544., 75.));
        assert!((near / far - 430. / 210.).abs() < 1e-4, "{near} {far}");
        assert!((near / far - 2.05).abs() < 0.01, "{}", near / far);
        let measured = 178. / 81.;
        assert!((near / far - measured).abs() / measured < 0.08, "retail ratio {measured}");
    }

    #[test]
    fn weapon_autoaim_requires_an_active_opt_in() {
        assert!(!weapon_autoaim("//autoaim\n/*autoaim*/\nautoaim 0"));
        assert!(weapon_autoaim("//autoaim 0\nautoaim"));
    }
}
