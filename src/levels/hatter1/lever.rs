use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Pull {
    pub lever: usize,
    pub pose: Transform,
    pub goal: Vec3,
    pub time: f64,
    // Preserve fixed feet for a legacy save already in flight, and keep the
    // selected policy stable even if the setting changes before restoring.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub authored_motion: bool,
    pub started: bool,
    #[serde(default)]
    accumulator: f32,
}
impl Pull {
    pub fn validate(&self, saved: &Saved) -> Result<()> {
        ensure!(
            self.lever < LEVERS.len()
                && self.pose.translation.is_finite()
                && self.pose.translation.abs().max_element() < 100_000.
                && self.goal.is_finite()
                && self.goal.abs().max_element() < 100_000.
                && self.pose.rotation.is_finite()
                && (self.pose.rotation.length() - 1.).abs() < 0.01
                && self.time.is_finite()
                && (0. ..=10.).contains(&self.time)
                && self.accumulator.is_finite()
                && (0. ..=1. / 120.).contains(&self.accumulator)
                && self.started == saved.levers[self.lever].is_some()
                && saved.scene.is_none(),
            "Invalid lever action"
        );
        Ok(())
    }
}
/// Approach budget from the farthest use distance; `Pull::validate` allows 10 s.
const APPROACH_TIMEOUT: f32 = 3.;
const ARRIVAL: f32 = 2.;

fn arrived(player: &Player, goal: Vec3) -> bool {
    player.grounded && player.feet.truncate().distance(goal.truncate()) < ARRIVAL
}

/// World-relative approach input. Run while far, then walk with a speed that
/// tapers toward the anchor but keeps a floor, so friction stops Alice there
/// without crawling. Ground friction alone brakes a run within about 36 units.
fn approach(feet: Vec3, goal: Vec3) -> crate::movement::Controls {
    let to = (goal - feet).truncate();
    let d = to.length();
    let wish = if d > 1e-3 {
        to / d * if d > 48. { 1. } else { (d / 16.).clamp(0.3, 1.) }
    } else {
        Vec2::ZERO
    };
    crate::movement::Controls {
        wish,
        run: d > 48.,
        ..Default::default()
    }
}

fn read_clip(a: &mut Assets) -> Result<(crate::skeletal::Skeleton, crate::skeletal::Animation)> {
    use crate::skeletal::{Animation, Definition, Skeleton};
    let def = Definition::load(a, "models/alice.tik")?;
    let rig = Skeleton::parse(&a.read(&format!("{}/{}", def.path, def.model))?)?;
    let file = def.animations.get("use_lever").context("Missing use_lever clip")?;
    let clip = Animation::parse(
        &a.read(&format!("{}/{file}", def.path))?,
        rig.bones.len(),
    )?;
    Ok((rig, clip))
}

pub(super) struct Motion {
    deltas: Vec<Vec3>,
    frame_time: f32,
    legacy_end: f32,
}

impl Motion {
    pub(super) fn load(a: &mut Assets) -> Result<Self> {
        let (_, clip) = read_clip(a)?;
        let (_, lever) = crate::weapons::read_model_clip(a, "lever", Some("move"))?;
        ensure!(
            (lever.frame_time - 0.05).abs() < 0.001,
            "Changed lever cue timing"
        );
        let legacy_end = clip.duration()
            .max(lever.surfaces[0].frames.len() as f32 * lever.frame_time);
        Ok(Self {
            deltas: clip.frames.into_iter().map(|frame| frame.delta).collect(),
            frame_time: clip.frame_time,
            legacy_end,
        })
    }

    pub(super) fn legacy_end(&self) -> f32 {
        self.legacy_end
    }

    fn legs_end(&self) -> f64 {
        // ANIMDONE_LEGS on the last pose, before the terminal export sample
        // could contribute any additional displacement.
        f64::from((self.deltas.len() - 1) as f32 * self.frame_time)
    }

    fn displacement(&self, from: f64, to: f64) -> Vec3 {
        crate::movement::signed_root_interval(
            self.deltas.len(), self.frame_time, from as f32, to as f32, false,
            |frame| self.deltas[frame],
        )
    }
}

pub(super) fn use_anchor(at: Transform) -> Vec3 {
    at.point(vec3(-2.65, 0., 0.2))
}

// Keep only the reachable part. A blocked interval is spent, not banked
// for later, so the subsequent authored step back can always reverse.
fn resolve_body(world: &World, from: Vec3, to: Vec3) -> Vec3 {
    let trace = world.body_trace(from, to);
    if !trace.start_solid && !trace.all_solid {
        let resolved = from.lerp(to, trace.fraction);
        if world.body_clear(resolved) {
            return resolved;
        }
    }
    from
}
impl Clockwork {
    pub(super) fn start_pull(&mut self, k: usize, world: &World, player: &Player) {
        if !self.can_lever(k) || !player.grounded || player.ledge.is_some() || player.rope.is_some()
        {
            return;
        }
        let at = self.levers[k];
        let anchor = use_anchor(at);
        let Some(goal) =
            world.actor_footing(anchor + Vec3::Z * 16., PLAYER_CENTER, PLAYER_HALF, 64.)
        else {
            return;
        };
        self.saved.pull = Some(Pull {
            lever: k,
            pose: Transform {
                translation: player.feet,
                rotation: at.rotation,
            },
            goal,
            time: 0.,
            started: false,
            accumulator: 0.,
            authored_motion: crate::vita_sim::effective().hatter1_lever_motion(),
        });
    }
    pub(super) fn advance_pull(&mut self, dt: f32, world: &World, player: &mut Player) {
        let Some(mut pull) = self.saved.pull.take() else {
            return;
        };
        let _bodies = world.player_body_scope();
        if !pull.started {
            pull.time = f64::from(pull.time as f32 + dt);
            pull.accumulator += dt;
            while pull.accumulator + 0.000001 >= crate::movement::FIXED_DT {
                pull.accumulator = (pull.accumulator - crate::movement::FIXED_DT).max(0.);
                if !arrived(player, pull.goal) {
                    player.tick_world_relative(world, approach(player.feet, pull.goal));
                }
            }
            pull.pose.translation = player.feet;
            if arrived(player, pull.goal) {
                if pull.authored_motion {
                    let at = self.levers[pull.lever];
                    let anchor = use_anchor(at);
                    let trace = world.body_trace(player.feet, anchor);
                    if trace.start_solid || trace.fraction < 1. || !world.body_clear(anchor) {
                        // Do not fire the prop or leave the player locked if the
                        // use transform became obstructed during the approach.
                        return;
                    }
                    player.feet = anchor;
                    pull.pose = Transform { translation: anchor, rotation: at.rotation };
                    player.script_facing = pull.pose.rotation.to_euler(EulerRot::ZYX).0;
                }
                player.velocity = Vec3::ZERO;
                self.press(pull.lever);
                // The final camera sequence follows the hand action.
                if pull.lever == 4 {
                    self.saved.scene = None;
                }
                pull.started = true;
                pull.time = 0.;
            } else if pull.time >= f64::from(APPROACH_TIMEOUT) {
                return;
            }
        } else {
            player.velocity = Vec3::ZERO;
            let end = if pull.authored_motion {
                let end = self.pull_motion.legs_end();
                let next = pull.time + f64::from(dt);
                let next = if next + 1e-6 >= end { end } else { next };
                let delta = pull.pose.rotation * self.pull_motion.displacement(pull.time, next);
                player.feet = resolve_body(world, player.feet, player.feet + delta);
                pull.time = next;
                end
            } else {
                let end = self.pull_motion.legacy_end;
                pull.time = f64::from((pull.time as f32 + dt).min(end));
                f64::from(end)
            };
            pull.pose.translation = player.feet;
            if pull.time >= end {
                if pull.lever == 4 {
                    self.begin(Kind::Stop);
                }
                return;
            }
        }
        self.saved.pull = Some(pull);
    }
    /// One prop clock for drawing and the 1.05 s cue. An authored pull drives
    /// it with the legs phase. Once that pull has released, the phase never
    /// drops below the legs-complete boundary, so neither the f32 machinery
    /// age nor a rolled-back mover update can step the prop back or replay
    /// the cue. A fixed-feet pull keeps its original machinery clock while it
    /// runs. The floor covers every used lever without an active pull, so a
    /// lever pressed directly through its event, with no pull at all, starts
    /// on the final frame without the cue. No stock map trigger does that.
    pub(super) fn lever_phase(&self, k: usize) -> Option<f32> {
        let start = self.saved.levers[k]?;
        let age = self.saved.age - start;
        Some(match self.saved.pull.as_ref().filter(|pull| pull.lever == k && pull.started) {
            Some(pull) if pull.authored_motion => pull.time as f32,
            Some(_) => age,
            None => age.max(self.pull_motion.legs_end() as f32),
        })
    }
    /// Lever-relative yaw from the authored use transform through release,
    /// including a pull resumed from a save.
    pub(super) fn pull_facing(&self) -> Option<f32> {
        self.saved.pull.as_ref()
            .filter(|pull| pull.started && pull.authored_motion)
            .map(|pull| pull.pose.rotation.to_euler(EulerRot::ZYX).0)
    }
    pub(super) fn pull_camera(&self, world: &World) -> Option<Camera> {
        let pull = self.saved.pull.as_ref()?;
        let target = pull.pose.translation + Vec3::Z * 32.;
        let eyes: Vec<_> = [
            vec3(-110., 95., 80.),
            vec3(-110., -95., 80.),
            vec3(-160., 0., 90.),
            vec3(30., 140., 80.),
            vec3(30., -140., 80.),
        ]
        .into_iter()
        .filter_map(|offset| {
            let desired = pull.pose.point(offset);
            let tr = world.sweep(target, desired, Vec3::splat(4.));
            (!tr.start_solid).then_some(target.lerp(desired, tr.fraction * 0.95))
        })
        .collect();
        // Prefer an oblique view that shows the hand and handle together.
        let eye = eyes
            .iter()
            .copied()
            .find(|p| p.distance(target) > 95.)
            .or_else(|| {
                eyes.into_iter().max_by(|a, b| {
                    a.distance_squared(target)
                        .total_cmp(&b.distance_squared(target))
                })
            })?;
        Some(Camera::look(eye, target))
    }
}

fn staged(a: &mut Assets, map: &Bsp, k: usize) -> Result<Clockwork> {
    let mut o = Clockwork::load(a, map)?;
    o.saved.initialized = true;
    o.saved.age = 100.;
    if k >= 2 {
        o.saved.levers[0] = Some(1.);
        o.saved.levers[1] = Some(2.);
    }
    if k >= 3 {
        o.saved.levers[2] = Some(5.);
        o.saved.hare = Some(10.);
    }
    if k == 4 {
        o.saved.levers[3] = Some(12.);
        o.saved.port = Some(30.);
        o.saved.gryphon = Some(40.);
        o.saved.extendo = Some(60.);
        o.saved.cubes = [true; 4];
        o.saved.clock = Some(90.);
    }
    o.rebuild(map)?;
    Ok(o)
}

fn begin_fixture(
    o: &mut Clockwork, map: &Bsp, w: &mut World, k: usize, hz: u32,
    authored: bool,
) -> Result<Player> {
    w.set_dynamic(o.colliders());
    let at = o.levers[k];
    let feet = w.actor_footing(at.point(vec3(-64., 0., 60.)), PLAYER_CENTER, PLAYER_HALF, 128.)
        .context("Lever approach unsupported")?;
    let mut p = Player::new(feet);
    p.grounded = true;
    let aim = (at.translation + Vec3::Z * 20. - p.eye()).normalize();
    ensure!(o.use_lever(w, p.eye(), aim) == Some(k), "Lever {k} unavailable");
    o.update(w, &p, aim, true);
    ensure!(o.controlled() && o.blocks_weapons(), "Lever {k} did not start approach");
    o.saved.pull.as_mut().unwrap().authored_motion = authored;
    for _ in 0..hz * 3 {
        if o.saved.pull.as_ref().is_some_and(|p| p.started) {
            break;
        }
        o.advance(1. / hz as f32, map, w, &mut p, &[])?;
    }
    ensure!(o.saved.pull.as_ref().is_some_and(|p| p.started), "Lever {k} approach blocked at {:?}", p.feet);
    if authored {
        let pull = o.saved.pull.as_ref().unwrap();
        ensure!(p.feet == use_anchor(at) && pull.pose.translation == p.feet
            && pull.pose.rotation == at.rotation
            && Quat::from_rotation_z(p.script_facing).dot(at.rotation).abs() > 0.99999,
            "Lever {k} did not snap to the exact use transform");
    }
    Ok(p)
}

struct GripCheck {
    rig: crate::skeletal::Skeleton,
    clip: crate::skeletal::Animation,
    fingers: [usize; 3],
    model: crate::tan::Model,
}

impl GripCheck {
    fn load(a: &mut Assets) -> Result<Self> {
        let (rig, clip) = read_clip(a)?;
        let (_, model) = crate::weapons::read_model_clip(a, "lever", Some("move"))?;
        let mut fingers = [0; 3];
        for (finger, name) in fingers.iter_mut().zip(["Bip01 R Finger01", "Bip01 R Finger11", "Bip01 R Finger21"]) {
            *finger = rig.bones.iter().position(|b| b.name == name).context("Missing finger joint")?;
        }
        Ok(Self { rig, clip, fingers, model })
    }

    fn distance(&self, at: Transform, pull: &Pull) -> f32 {
        let time = pull.time as f32;
        let joints = self.rig.global_pose(&self.clip.sample(time, false));
        let fingers = self.fingers.map(|i| pull.pose.point(joints[i].translation));
        let mut gap = f32::INFINITY;
        for surface in &self.model.surfaces {
            let frame = (time / self.model.frame_time).min((surface.frames.len() - 1) as f32);
            let start = frame.floor() as usize;
            let end = (start + 1).min(surface.frames.len() - 1);
            // The handle tips move farthest from the first to last pose.
            // Use this same moving-vertex proxy in each lever's local frame.
            for (i, start_vertex) in surface.frames[0].iter().enumerate() {
                if start_vertex.distance(surface.frames.last().unwrap()[i]) > 30. {
                    let vertex = at.point(surface.frames[start][i].lerp(surface.frames[end][i], frame.fract()));
                    for finger in fingers {
                        gap = gap.min(finger.distance(vertex));
                    }
                }
            }
        }
        gap
    }
}

fn first_input(o: &Clockwork, w: &World, p: &mut Player) -> Result<f32> {
    ensure!(!o.controlled() && !o.scripted() && !o.blocks_weapons() && !o.hides_player(),
        "Lever or cinematic still owns player controls");
    let before = p.feet;
    let wish = Vec2::from_angle(p.script_facing + std::f32::consts::PI);
    let mut clock = crate::movement::FixedClock::default();
    clock.advance(1. / 120., w, p, crate::movement::Controls { wish, ..Default::default() });
    let moved = (p.feet - before).truncate().dot(wish);
    ensure!(clock.ticks == 1 && moved > 0.01, "First ordinary input tick moved only {moved}");
    Ok(moved)
}

pub(super) fn check(a: &mut Assets) -> Result<()> {
    let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
    let contact = GripCheck::load(a)?;
    for hz in [30u32, 60, 144] {
        let dt = 1. / hz as f32;
        for k in 0..LEVERS.len() {
            let mut o = staged(a, &map, k)?;
            let mut w = World::from_bsp(&map)?;
            let mut p = begin_fixture(&mut o, &map, &mut w, k, hz, true)?;
            let at = o.levers[k];
            let entry = p.feet;
            let forward = at.rotation * Vec3::X;
            let along = |feet: Vec3| (feet - entry).dot(forward);
            let end = o.pull_motion.legs_end();
            ensure!(end == 3.75, "Changed legs-complete boundary {end}");
            let finish_tick = (end * f64::from(hz)).ceil() as u32;
            for _ in 0..hz {
                o.advance(dt, &map, &mut w, &mut p, &[])?;
            }
            let saved = o.snapshot();
            let saved_player = serde_json::to_vec(&p)?;
            if k == 4 && hz == 30 {
                let mut interrupted = Clockwork::load(a, &map)?;
                interrupted.restore(&saved, &map)?;
                let mut stats = Stats::for_level("hatter1", None);
                stats.set_health(0.)?;
                interrupted.prepare_player(&mut stats, &mut p.clone());
                ensure!(!interrupted.controlled() && interrupted.saved.levers[4].is_none(),
                    "Death locked the final lever");
            }
            o.advance(0., &map, &mut w, &mut p, &[])?;
            ensure!(saved == o.snapshot() && saved_player == serde_json::to_vec(&p)?,
                "Paused lever changed");
            let mut r = Clockwork::load(a, &map)?;
            r.restore(&saved, &map)?;
            let mut rp: Player = serde_json::from_slice(&saved_player)?;
            let mut rw = World::from_bsp(&map)?;
            rw.set_dynamic(r.colliders());
            let mut gap = 0.;
            let mut back = 0.;
            for tick in (hz + 1)..=finish_tick {
                o.advance(dt, &map, &mut w, &mut p, &[])?;
                r.advance(dt, &map, &mut rw, &mut rp, &[])?;
                ensure!(o.snapshot() == r.snapshot() && p.feet == rp.feet && p.velocity == rp.velocity,
                    "Lever {k} at {hz} Hz diverged after restoring phase and feet");
                ensure!(w.body_clear(p.feet), "Lever {k} entered solid at tick {tick}");
                ensure!(o.controlled() == (tick < finish_tick), "Lever {k} released at the wrong tick {tick}/{finish_tick}");
                if let Some(pull) = &o.saved.pull {
                    ensure!(pull.pose.translation == p.feet, "Puppet left the resolved feet");
                    if tick * 2 == hz * 3 {
                        gap = contact.distance(at, pull);
                        ensure!(gap <= 1.5, "Lever {k} at {hz} Hz: hand gap {gap:.3}");
                    }
                    if tick == (hz * 11) / 4 {
                        back = along(p.feet);
                        ensure!(back < -8., "Lever {k} at {hz} Hz: no authored step back ({back:.3})");
                    }
                }
            }
            ensure!(gap > 0. && back < -8., "Missing contact or backward measurement");
            let finish = along(p.feet);
            ensure!((finish + 4.925).abs() < 0.15 && o.saved.levers[k].is_some(),
                "Lever {k} released at the wrong feet ({finish:.3})");
            ensure!(!o.controlled() && !o.blocks_weapons() && !o.hides_player(), "Pull did not relinquish control");
            ensure!(o.scripted() == (k == 4), "Wrong scene at lever release");
            if k == 4 {
                // The required end cinematic is a separate owner of input.
                // Exercise its actual skip/fade handoff, then the first tick.
                let mut story = Story::load(a, "hatter1");
                ensure!(o.skip(&map, &mut w, &mut p, &mut story)?, "Stop scene could not be skipped");
                for _ in 0..=hz {
                    if !o.scripted() { break; }
                    o.advance(dt, &map, &mut w, &mut p, &[])?;
                }
                ensure!(o.saved.stopped, "Stop scene did not commit");
            }
            let moved = first_input(&o, &w, &mut p)?;
            if k == 3 {
                for _ in 0..hz {
                    if o.scripted() { break; }
                    o.advance(dt, &map, &mut w, &mut p, &[])?;
                }
                ensure!(o.saved.scene.as_ref().is_some_and(|s| s.kind == Kind::Port),
                    "Port cinematic lost its independent cue");
            }
            println!("PASS lever {k} {hz} Hz: hand={gap:.3} back={back:.3} end={finish:.3} release_tick={finish_tick} first_input={moved:.3} restore=exact");
        }
    }
    Ok(())
}

pub(super) async fn render(
    a: &mut Assets,
    scene: &mut crate::render::Scene,
    world: &mut World,
    art: &mut super::art::Art,
) -> Result<()> {
    let authored = crate::vita_sim::effective().hatter1_lever_motion();
    let contact = GripCheck::load(a)?;
    let mut o = staged(a, &scene.map, 0)?;
    o.saved.age = 0.;
    let mut p = begin_fixture(&mut o, &scene.map, world, 0, 120, authored)?;
    // Fixed camera relative to the lever, independent of body travel.
    let mut framing = o.saved.pull.clone().unwrap();
    framing.pose.translation = use_anchor(o.levers[0]);
    let live = o.saved.pull.replace(framing);
    let camera = o.pull_camera(world).context("Lever camera missing")?;
    o.saved.pull = live;
    let mut tick = 0;
    for (name, time) in [
        ("lever-075", 0.75),
        ("lever-150", 1.50),
        ("lever-275", 2.75),
        ("lever-375", 3.75),
    ] {
        let mut terminal = None;
        while tick < (time * 120.) as u32 {
            let last = o.saved.pull.clone();
            o.advance(1. / 120., &scene.map, world, &mut p, &[])?;
            tick += 1;
            if o.saved.pull.is_none() {
                // At the release boundary show the last authored pose at
                // the released feet, for a like-for-like animation still.
                let mut last = last.context("Lever released before the terminal capture")?;
                last.time = o.pull_motion.legs_end();
                last.pose.translation = p.feet;
                terminal = Some(last);
            }
        }
        ensure!(terminal.is_some() == (authored && time == 3.75),
            "Wrong release boundary in lever render fixture");
        if terminal.is_some() {
            o.saved.pull = terminal;
        }
        let pull = o.saved.pull.as_ref().context("Missing lever capture pose")?;
        ensure!((pull.time - time).abs() < 0.0001, "Wrong lever capture phase");
        if time == 1.50 {
            let gap = contact.distance(o.levers[0], pull);
            ensure!(gap.is_finite() && (gap <= 1.5) == authored,
                "Unexpected grip proxy distance {gap:.3} at 1.50 s");
            println!("PASS gear lever at 1.50 s: authored_motion={authored} hand={gap:.3}");
        }
        let eye = camera.eye;
        let cam = Camera3D {
            position: eye,
            target: camera.target,
            up: Vec3::Z,
            fovy: 65_f32.to_radians(),
            z_near: 2.,
            z_far: 20000.,
            ..Default::default()
        };
        for frame in 0..3 {
            clear_background(BLACK);
            set_camera(&cam);
            crate::render_fx::begin_view(&cam, time as f32, &scene.atmosphere, false);
            scene.draw(eye, time as f32, false, false, &o.transforms());
            art.draw(&o, &scene.atmosphere, eye, false);
            crate::render::depth_read_only(|| {
                scene.draw(eye, time as f32, false, true, &o.transforms())
            });
            crate::render_fx::finish();
            set_default_camera();
            if frame == 2 {
                crate::viewer::save_capture(std::path::Path::new(&format!(
                    "private/hatter1-work/captures/{name}.png"
                )))?;
            }
            next_frame().await;
        }
        if authored && time == 3.75 {
            o.saved.pull = None;
        }
    }
    println!("PASS Clockwork lever clip-phase captures at 0.75/1.50/2.75/3.75 s");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_snap_does_not_press_and_blocked_motion_can_reverse() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut o = staged(&mut a, &map, 0)?;
        let mut w = World::from_bsp(&map)?;
        let at = o.levers[0];
        let anchor = use_anchor(at);
        let forward = at.rotation * Vec3::X;
        let wall = |distance: f32| {
            let face = anchor + forward * (PLAYER_HALF.x + distance);
            let back = face + forward * 16.;
            Collider::box_bounds(
                vec3(face.x.min(back.x), anchor.y - 30., anchor.z - 1.),
                vec3(face.x.max(back.x), anchor.y + 30., anchor.z + 75.),
            )
        };

        // Open at admission, obstruct only the exact transform before entry.
        w.set_dynamic(o.colliders());
        let mut p = Player::new(anchor - forward);
        p.grounded = true;
        o.start_pull(0, &w, &p);
        o.saved.pull.as_mut().unwrap().authored_motion = true;
        w.set_dynamic(o.colliders().into_iter().chain([wall(-0.5)]).collect());
        let before = p.feet;
        assert!(w.body_clear(before) && !w.body_clear(anchor));
        o.advance_pull(1. / 60., &w, &mut p);
        assert_eq!(p.feet, before);
        assert!(!o.controlled() && o.saved.levers[0].is_none());

        // Block the outward travel eight units into the clip. Collision
        // spends this part of the interval but must not prevent reversal.
        let mut p = begin_fixture(&mut o, &map, &mut w, 0, 60, true)?;
        w.set_dynamic(o.colliders().into_iter().chain([wall(8.)]).collect());
        let mut peak = 0_f32;
        for _ in 0..225 {
            o.advance_pull(1. / 60., &w, &mut p);
            assert!(w.body_clear(p.feet));
            peak = peak.max((p.feet - anchor).dot(forward));
        }
        let finish = (p.feet - anchor).dot(forward);
        assert!((7.5..=8.01).contains(&peak), "{peak}");
        assert!(finish < -10. && !o.controlled(), "{finish}");
        Ok(())
    }

    fn clockwork(i: &crate::interaction::Interactions) -> &Clockwork {
        i.levels[0].ctl.downcast_ref::<Clockwork>().unwrap()
    }

    fn same_yaw(a: f32, b: f32) -> bool {
        (a - b).cos() > 0.99999
    }

    /// One fixed ordinary tick with the stick held back, built from the view
    /// yaw the way the simulation step builds its input basis.
    fn back_step(w: &World, p: &mut Player, yaw: f32) -> Vec2 {
        let flat = vec2(yaw.cos(), yaw.sin());
        let before = p.feet;
        let mut clock = crate::movement::FixedClock::default();
        clock.advance(1. / 120., w, p, crate::movement::Controls { wish: -flat, ..Default::default() });
        (p.feet - before).truncate()
    }

    // The live viewer's facing rule around an off-axis pull: the view keeps
    // turning (mouse look) until the hand action starts, the held facing then
    // pins the view through the pull, a resumed pull and the final clock
    // scene, and ordinary input after release is lever-relative.
    #[test]
    fn off_axis_pull_hands_control_back_facing_the_lever() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        for k in [0, 4] {
            for resume in [false, true] {
                let mut o = staged(&mut a, &map, k)?;
                let mut w = World::from_bsp(&map)?;
                w.set_dynamic(o.colliders());
                let at = o.levers[k];
                let lever_yaw = at.rotation.to_euler(EulerRot::ZYX).0;
                let forward = (at.rotation * Vec3::X).truncate();
                let target = at.translation + Vec3::Z * 20.;
                // An off-axis use spot: the view toward the lever is at least
                // about 25 degrees from the lever yaw.
                let (mut p, mut yaw) = [60_f32, -60., 45., -45., 30., -30.].into_iter()
                    .flat_map(|side| [40_f32, 64., 24.].map(|d| (side, d)))
                    .find_map(|(side, d)| {
                        let (sin, cos) = side.to_radians().sin_cos();
                        let feet = w.actor_footing(at.point(vec3(-2.65 - d * cos, d * sin, 60.)), PLAYER_CENTER, PLAYER_HALF, 128.)?;
                        let mut p = Player::new(feet);
                        p.tick(&w, crate::movement::Controls::default());
                        let look = (target - p.eye()).truncate();
                        let yaw = look.y.atan2(look.x);
                        (p.grounded && (yaw - lever_yaw).cos() < 0.9
                            && o.use_lever(&w, p.eye(), target - p.eye()) == Some(k)).then_some((p, yaw))
                    })
                    .with_context(|| format!("Lever {k} has no off-axis use spot"))?;
                let approach_yaw = yaw;
                o.update(&mut w, &p, target - p.eye(), true);
                o.saved.pull.as_mut().context("Pull did not start")?.authored_motion = true;
                let mut i = crate::interaction::Interactions::empty();
                i.levels.push(crate::level::Slot { reg: &super::super::REGISTRATION, ctl: Box::new(o) });
                let mut story = Story::load(&mut a, "hatter1");
                let mut started = false;
                let mut resumed = !resume;
                let mut home_checked = k != 4;
                let mut done = false;
                for frame in 0..60 * 40 {
                    // Windowed loop: facing rule, then mouse look if allowed.
                    let scripted = i.scripted();
                    if i.sync_view_facing(scripted, &mut yaw, &mut p) {
                        yaw += 0.02;
                    }
                    // Simulation step: the held facing pins the view again
                    // before stick look; then movers, then the cinematic handoff.
                    let held = i.hold_view_facing(&mut yaw, &mut p);
                    let was_cinematic = i.scripted();
                    i.advance_school(1. / 60., &map, &mut w, &mut p)?;
                    if was_cinematic && !i.scripted() {
                        yaw = p.script_facing;
                    }
                    let o = clockwork(&i);
                    if o.saved.pull.as_ref().is_some_and(|pull| pull.started) {
                        started = true;
                    }
                    if held {
                        ensure!(yaw == lever_yaw && p.script_facing == lever_yaw,
                            "Lever {k} frame {frame}: view {yaw} / facing {} left the lever yaw {lever_yaw}", p.script_facing);
                    }
                    if !resumed && o.saved.pull.as_ref().is_some_and(|pull| pull.started && pull.time >= 1.5) {
                        // Resume from a save whose view yaw is off-axis.
                        let saved = o.snapshot();
                        let mut r = Clockwork::load(&mut a, &map)?;
                        r.restore(&saved, &map)?;
                        w.set_dynamic(r.colliders());
                        i.levels[0].ctl = Box::new(r);
                        p = serde_json::from_slice(&serde_json::to_vec(&p)?)?;
                        yaw = lever_yaw + 1.2;
                        p.script_facing = yaw;
                        resumed = true;
                    }
                    let o = clockwork(&i);
                    if !home_checked {
                        if let Some(home) = o.saved.scene.as_ref().and_then(|s| s.home) {
                            ensure!(same_yaw(home.rotation.to_euler(EulerRot::ZYX).0, lever_yaw),
                                "Stop scene captured a non-lever facing");
                            home_checked = true;
                            if resume {
                                ensure!(i.skip_cinematic(&map, &mut w, &mut p, &mut story)?, "Stop scene could not be skipped");
                                // The windowed loop's skip handoff.
                                yaw = p.script_facing;
                            }
                        }
                    }
                    let o = clockwork(&i);
                    if started && o.saved.pull.is_none() && !i.scripted() && !i.levels_controlled() {
                        ensure!(o.saved.levers[k].is_some() && (k != 4 || o.saved.stopped), "Lever {k} did not commit");
                        done = true;
                        break;
                    }
                }
                ensure!(done && resumed && home_checked, "Lever {k} resume={resume} did not hand control back");
                ensure!(same_yaw(yaw, lever_yaw) && same_yaw(p.script_facing, lever_yaw),
                    "Lever {k} resume={resume}: control returned with view {yaw} / facing {} instead of {lever_yaw}", p.script_facing);
                let moved = back_step(&w, &mut p, yaw);
                ensure!(moved.length() > 0.01 && moved.normalize().dot(-forward) > 0.999,
                    "Lever {k} resume={resume}: first back step {moved:?} is not lever-relative");
                eprintln!("PASS off-axis lever {k} resume={resume}: approach view {:.1} deg from lever yaw, first back step {:.3}",
                    (approach_yaw - lever_yaw).sin().atan2((approach_yaw - lever_yaw).cos()).to_degrees(), moved.length());
            }
        }
        Ok(())
    }

    // One clock drives the prop and its 1.05 s cue: it equals the legs phase
    // during the pull, never steps back at release and fires the cue once,
    // even at a large f32 machinery age with rolled-back mover updates. The
    // cue must be the lever sound at the lever origin, on the very update
    // whose clock crosses 1.05 s.
    #[test]
    fn prop_clock_is_continuous_across_release() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        for (age, rollback) in [(100_f32, false), (32_768., false), (32_768., true)] {
            let mut o = staged(&mut a, &map, 0)?;
            o.saved.age = age;
            let mut w = World::from_bsp(&map)?;
            let mut p = begin_fixture(&mut o, &map, &mut w, 0, 60, true)?;
            let lever_clock = |o: &Clockwork| {
                let mut clocks = Vec::new();
                o.sound_state(&mut Vec::new(), &mut clocks);
                clocks.retain(|c| c.key == "hatter1/lever0");
                clocks
            };
            let mut audio = crate::audio::world::State::default();
            audio.update(lever_clock(&o));
            let mut last = f32::NEG_INFINITY;
            let mut cues = 0;
            let mut released = 0;
            for tick in 0..60 * 6 {
                let before = o.saved.age;
                o.advance(1. / 60., &map, &mut w, &mut p, &[])?;
                if rollback && tick % 7 == 3 {
                    // A blocked mover update restores the machinery age.
                    o.saved.age = before;
                }
                let clocks = lever_clock(&o);
                let time = clocks.first().context("Missing lever clock")?.time;
                let fired = audio.update(clocks);
                for (path, origin) in &fired {
                    ensure!(*path == "sound/world/machine/lever1.wav" && *origin == o.levers[0].translation,
                        "age {age} rollback {rollback}: unexpected cue {path} at {origin:?}");
                    ensure!(last < 1.05 && time >= 1.05,
                        "age {age} rollback {rollback}: cue fired at tick {tick} on {last} -> {time}, not on the 1.05 s crossing");
                }
                cues += fired.len();
                ensure!(time >= last, "age {age} rollback {rollback}: lever clock stepped back from {last} to {time} at tick {tick}");
                ensure!(o.lever_phase(0) == Some(time), "Prop and cue clocks differ");
                match &o.saved.pull {
                    Some(pull) => ensure!(time == pull.time as f32, "Prop left the legs phase at tick {tick}"),
                    None => released += 1,
                }
                last = time;
            }
            ensure!(released > 60 && last >= 3.75 && cues == 1,
                "age {age} rollback {rollback}: released {released}, last {last}, cues {cues}");
        }
        Ok(())
    }

    #[test]
    fn legacy_in_flight_save_finishes_in_place() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()); };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut o = staged(&mut a, &map, 0)?;
        let mut w = World::from_bsp(&map)?;
        let mut p = begin_fixture(&mut o, &map, &mut w, 0, 60, false)?;
        let feet = p.feet;
        for _ in 0..60 {
            o.advance(1. / 60., &map, &mut w, &mut p, &[])?;
        }
        let save = o.snapshot();
        assert!(!serde_json::to_string(&save)?.contains("authored_motion"));
        let mut o = Clockwork::load(&mut a, &map)?;
        o.restore(&save, &map)?;
        w.set_dynamic(o.colliders());
        for _ in 0..165 {
            o.advance(1. / 60., &map, &mut w, &mut p, &[])?;
        }
        assert!(o.controlled());
        for _ in 0..5 {
            o.advance(1. / 60., &map, &mut w, &mut p, &[])?;
        }
        assert!(!o.controlled() && o.saved.levers[0].is_some());
        assert_eq!(p.feet, feet);
        Ok(())
    }

    #[test]
    fn approach_reaches_the_anchor_from_any_use_distance_and_facing() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else {
            eprintln!("Skipping hatter1 lever approach without ALICE_BASE_DIR");
            return Ok(());
        };
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        // The game loads Alice's gait clips, which turn full-input ground
        // ticks into root motion; cover both that and the velocity path.
        let def = crate::skeletal::Definition::alice(&mut a)?;
        let rig =
            crate::skeletal::Skeleton::parse(&a.read(&format!("{}/{}", def.path, def.model))?)?;
        let mut rooted = Vec::new();
        for name in crate::character::CLIPS {
            let path = format!("{}/{name}.ska", def.path);
            rooted.push(crate::skeletal::Animation::parse(&a.read(&path)?, rig.bones.len())?);
        }
        let rooted: std::sync::Arc<[crate::skeletal::Animation]> = rooted.into();
        let none: std::sync::Arc<[crate::skeletal::Animation]> = std::sync::Arc::from([]);
        let mut covered = Vec::new();
        for (retail, clips) in [(false, &none), (true, &none), (true, &rooted)] {
            for k in 0..5 {
                let mut farthest = 0_f32;
                for dist in [3_f32, 6., 12., 24., 64., 96., 120.] {
                    // Stand in front of the lever where a real use press could
                    // start: lever-local offsets fanning from straight ahead.
                    let mut starts = 0;
                    for side in [0_f32, 30., -30., 60., -60., 90., -90.] {
                        let mut o = staged(&mut a, &map, k)?;
                        let mut w = World::from_bsp(&map)?;
                        w.set_dynamic(o.colliders());
                        let at = o.levers[k];
                        let (sin, cos) = side.to_radians().sin_cos();
                        let probe = at.point(vec3(-2.65 - dist * cos, dist * sin, 60.));
                        let Some(feet) = w.actor_footing(probe, PLAYER_CENTER, PLAYER_HALF, 128.)
                        else {
                            continue;
                        };
                        let mut p = if retail { Player::retail(feet) } else { Player::legacy(feet) };
                        p.tick(&w, crate::movement::Controls::default());
                        let target = at.translation + Vec3::Z * 20.;
                        if !p.grounded || o.use_lever(&w, p.eye(), target - p.eye()) != Some(k) {
                            continue;
                        }
                        let anchor = (at.point(vec3(-2.65, 0., 0.)) - p.feet).truncate();
                        if (anchor.length() - dist).abs() > 8. {
                            continue;
                        }
                        starts += 1;
                        for yaw in [0_f32, 45., 90., 180.] {
                            let mut o = staged(&mut a, &map, k)?;
                            let mut w = World::from_bsp(&map)?;
                            w.set_dynamic(o.colliders());
                            let mut p = p.clone();
                            let face = anchor.y.atan2(anchor.x) + yaw.to_radians();
                            p.set_gait_context(face, 0., None, clips.clone());
                            o.start_pull(k, &w, &p);
                            ensure!(o.saved.pull.is_some(), "Lever {k} at {dist} did not start");
                            let goal = o.saved.pull.as_ref().unwrap().goal;
                            let hz = 30;
                            for _ in 0..hz * 3 {
                                if o.saved.pull.as_ref().is_none_or(|p| p.started) {
                                    break;
                                }
                                o.advance(1. / hz as f32, &map, &mut w, &mut p, &[])?;
                            }
                            ensure!(
                                o.saved.pull.as_ref().is_some_and(|p| p.started)
                                    && o.saved.levers[k].is_some(),
                                "retail={retail} clips={} lever {k} dist {dist} side {side} yaw {yaw}: \
                                 stuck at {:?}, goal {goal:?}",
                                clips.len(),
                                p.feet
                            );
                        }
                    }
                    if starts > 0 {
                        farthest = farthest.max(dist);
                    } else {
                        ensure!(dist > 24., "Lever {k} has no use spot at {dist}");
                    }
                }
                ensure!(farthest >= 96., "Lever {k} reaches only {farthest}");
                covered.push((retail, clips.len(), k, farthest));
            }
        }
        eprintln!("hatter1 lever approach coverage (retail, clips, lever, farthest): {covered:?}");
        Ok(())
    }
}
