#[cfg(not(target_os = "vita"))]
pub(super) mod door_fixture;
use super::*;
pub(super) struct Object {
    pub id: usize,
    pub model: usize,
    pub name: String,
    pub base: Transform,
    pub pose: Transform,
    pub collider: Collider,
    shape: crate::collision::model_shape::Template,
    pub draw: bool,
    pub solid: bool,
    class: String,
    flags: u32,
    bounds: (Vec3, Vec3),
    slide: Vec3,
    swing_normal: Vec3,
    touch_field: Option<(Vec3, Vec3)>,
    duration: f32,
    wait: f32,
    speed: f32,
    limit: f32,
    sink_index: Option<usize>,
    key: Option<crate::sim_maps::MechanismKey>,
}
pub(super) fn owns(e: &super::super::Entity) -> bool {
    matches!(
        e.get("classname").map(String::as_str),
        Some("script_object" | "func_door" | "func_rotatingdoor" | "func_sinkobject")
    )
}
pub(super) fn fake(n: &str) -> bool {
    n.strip_prefix("fake")
        .is_some_and(|s| s.parse::<usize>().is_ok_and(|v| (1..=8).contains(&v)))
}
fn num(e: &super::super::Entity, n: &str, d: f32) -> f32 {
    e.get(n).and_then(|s| s.parse().ok()).unwrap_or(d)
}
pub(super) fn load(map: &Bsp) -> Result<Vec<Object>> {
    let mut objects = map.entities
        .iter()
        .enumerate()
        .filter(|(_, e)| owns(e))
        .map(|(id, e)| {
            let model = e["model"].trim_start_matches('*').parse::<usize>()?;
            let mut base = at(e);
            base.rotation = Quat::IDENTITY;
            let m = &map.models[model];
            let angle = num(e, "angle", 0.);
            let dir = if angle == -1. {
                Vec3::Z
            } else if angle == -2. {
                -Vec3::Z
            } else {
                vec3(angle.to_radians().cos(), angle.to_radians().sin(), 0.)
            };
            let slide = dir * ((m.max - m.min).dot(dir.abs()) - num(e, "lip", 8.)).max(0.);
            let class = e["classname"].clone();
            let speed = num(
                e,
                "speed",
                if class == "func_sinkobject" { 8. } else { 100. },
            );
            // Cache local brush geometry once. Placing it only transforms the
            // bounds until a collision query actually reaches the machine.
            let shape = crate::collision::model_shape::Template::brush_model(map, model)?;
            Ok(Object {
                id,
                model,
                name: e.get("targetname").cloned().unwrap_or_default(),
                base,
                pose: base,
                collider: shape.at_for_npcs(base.translation, base.rotation),
                shape,
                draw: true,
                solid: true,
                bounds: (base.translation + m.min, base.translation + m.max),
                flags: num(e, "spawnflags", 0.) as u32,
                duration: num(
                    e,
                    "time",
                    if class == "func_door" {
                        slide.length() / speed.max(1.)
                    } else {
                        1.5
                    },
                )
                .max(0.01),
                wait: num(e, "wait", 3.),
                speed,
                limit: num(
                    e,
                    "limit",
                    if (961..=964).contains(&id) { 16. } else { 192. },
                ),
                sink_index: e.get("targetname").filter(|n| fake(n)).and_then(|n| {
                    let name = n.replacen("fake", "sink", 1);
                    map.entities.iter().position(|e| e.get("targetname") == Some(&name))
                        .map(|j| map.entities.iter().take(j).filter(|e| owns(e)).count())
                }),
                key: None,
                class,
                slide,
                swing_normal: vec3(-dir.y, dir.x, 0.),
                touch_field: None,
            })
        })
        .collect::<Result<Vec<Object>>>()?;
    link_touch_fields(&mut objects);
    Ok(objects)
}

/// The clockwork room has eight usable double doors. Link closed leaves of
/// the same class that meet on a seam, respecting the independent-door bit.
/// Use the closed bounds once, before any animation moves the colliders.
fn link_touch_fields(objects: &mut [Object]) {
    let automatic = |o: &Object| {
        o.class == "func_rotatingdoor" && o.flags & (64 | 8 | 128) == 64
    };
    for i in 0..objects.len() {
        let o = &objects[i];
        if !automatic(o) { continue; }
        let (mut lo, mut hi) = o.bounds;
        if o.flags & 4 == 0 {
            for other in objects.iter().filter(|x| automatic(x) && x.flags & 4 == 0) {
                if o.bounds.0.cmple(other.bounds.1).all() && o.bounds.1.cmpge(other.bounds.0).all() {
                    lo = lo.min(other.bounds.0);
                    hi = hi.max(other.bounds.1);
                }
            }
        }
        // Brush extent to contact threshold, measured against the player centre.
        let reach = vec3(64., 64., 8.) + PLAYER_HALF;
        objects[i].touch_field = Some((lo - reach, hi + reach));
    }
}

fn approach(v: f32, t: f32, d: f32) -> f32 {
    if v < t {
        (v + d).min(t)
    } else {
        (v - d).max(t)
    }
}
impl Object {
    fn in_touch_field(&self, center: Vec3) -> bool {
        self.touch_field.is_some_and(|(lo, hi)| center.cmpge(lo).all() && center.cmple(hi).all())
    }

    fn hinge_sign(&self) -> f32 {
        let local = (self.bounds.0 + self.bounds.1) * 0.5 - self.base.translation;
        let hinge = if local.x.abs() > local.y.abs() { local.x } else { -local.y };
        if (hinge < 0.) != (self.flags & 2 != 0) { -1. } else { 1. }
    }

    fn swing(&self, saved: &Saved, i: usize) -> f32 {
        let arc = saved.doors[i] * self.hinge_sign();
        if saved.reverse_swing.contains(&(i as u16)) { -arc } else { arc }
    }

    fn inputs(&self, s: &Saved, i: usize, stop: f32, stop_time: f32) -> crate::sim_maps::MechanismKey {
        let mut k = crate::sim_maps::MechanismKey::new();
        if self.class == "func_rotatingdoor" { k.f(self.swing(s, i)); }
        if self.class == "func_door" { k.f(s.doors[i]); }
        if self.class == "func_sinkobject" { k.f(s.sinks[i]); }
        if let Some(j) = self.sink_index { k.f(s.sinks[j]); }
        match self.name.as_str() {
            "astralmonkey" => { k.f(s.age); k.option(s.levers[0]); k.option(s.levers[1]); }
            "no_return" => { k.f(s.age); k.option(s.both()); k.option(s.no_return); }
            "no_more_cheating" | "extendo" => { k.f(s.age); k.option(s.extendo); }
            "Lift1" => k.f(s.lift),
            "floater1" => { k.option(s.floater); if s.floater.is_some() { k.f(s.age); } }
            "ClockDoor_Right" | "ClockDoor_Left" => { k.f(s.age); k.option(s.levers[2]); k.option(s.clockroom_closed); }
            "donna_hunt" | "post_gryph_door" => k.u(s.gryphon.is_some() as u32),
            "rage_gear" => { k.f(s.age); k.option(s.gryphon); }
            "float_clock" | "clockdoor" => { k.f(s.age); k.option(s.clock); }
            "monkey3" => { k.f(s.age); k.option(s.clock); }
            "spiral_o_doom" | "cam_gear1" | "plunger" | "brk_pend" => k.f(s.age),
            "gear1" | "gear2" => k.f(stop_time),
            "clockmin" | "clockhr" | "monkeyass666" | "monkeyass667" => { k.f(stop); k.f(stop_time); }
            "clock_minute_hand" | "clock_hour_hand" => {
                k.f(stop); k.f(stop_time); k.f(s.age); k.option(s.gryphon);
                k.option(s.scene.as_ref().filter(|sc| sc.kind == Kind::Gryphon).map(|sc| sc.time));
            }
            "loco_hatter_key" => { k.u(s.port.is_some() as u32); k.option(s.scene.as_ref().filter(|sc| sc.kind == Kind::Port).map(|sc| sc.time)); }
            "dunkpanel" | "dormouse_beam_wand" => { k.option(s.hare); if s.hare.is_some() { k.f(s.age); } }
            _ => (),
        }
        k
    }
}
impl Clockwork {
    pub(super) fn rebuild(&mut self, map: &Bsp) -> Result<()> {
        let s = &self.saved;
        let ct = s.elapsed(s.clock, 5.);
        let scene = s.scene.as_ref();
        let stop = scene
            .filter(|s| s.kind == Kind::Stop)
            .map(|s| ((s.time - 1.5) / 6.).clamp(0., 1.))
            .unwrap_or(if s.stopped { 1. } else { 0. });
        // Capture the turning phase at the stop cue; continually resampling it
        // during the six-second settle would reverse and jitter the hands.
        let stop_time = if s.stopped {
            s.levers[4].unwrap_or(s.age) + 1.5
        } else {
            scene
                .filter(|sc| sc.kind == Kind::Stop && sc.time >= 1.5)
                .map_or(s.age, |sc| s.age - sc.time + 1.5)
        };
        let mut rebuilt = false;
        for (k, o) in self.objects.iter_mut().enumerate() {
            if crate::sim_maps::mechanism_state() {
                let key = o.inputs(s, k, stop, stop_time);
                if o.key.as_ref() == Some(&key) { continue; }
                o.key = Some(key);
            }
            rebuilt = true;
            crate::sim_maps::count("mechanism_objects_rebuilt", 1);
            let old = o.pose;
            o.pose = o.base;
            o.draw = true;
            o.solid = true;
            let t = s.age;
            if o.class == "func_rotatingdoor" {
                o.pose.rotation =
                    Quat::from_rotation_z(o.swing(s, k) * std::f32::consts::FRAC_PI_2);
            } else if o.class == "func_door" {
                o.pose.translation += o.slide * s.doors[k];
            }
            if o.class == "func_sinkobject" {
                o.pose.translation.z -= s.sinks[k];
            }
            if fake(&o.name) {
                o.draw = false;
                o.solid = false;
                let index = if crate::sim_maps::mechanism_state() { o.sink_index } else {
                    let name = o.name.replacen("fake", "sink", 1);
                    map.entities.iter().position(|e| e.get("targetname") == Some(&name))
                        .map(|j| map.entities.iter().take(j).filter(|e| owns(e)).count())
                };
                if let Some(index) = index { o.pose.translation.z -= s.sinks[index]; }
            }
            match o.name.as_str() {
                "astralmonkey" => {
                    o.pose.translation.z += 440. * (1. - s.elapsed(s.both(), 1.));
                    let first = s.levers[0]
                        .into_iter()
                        .chain(s.levers[1])
                        .min_by(|a, b| a.total_cmp(b));
                    o.pose.rotation = Quat::from_rotation_z(
                        first
                            .map_or(0., |a| (t - a - 2.).max(0.) * 50.)
                            .to_radians(),
                    );
                }
                "no_return" => {
                    o.pose.translation.z +=
                        300. * s.elapsed(s.both(), 1.) * (1. - s.elapsed(s.no_return, 0.2));
                }
                "no_more_cheating" => {
                    o.pose.rotation =
                        Quat::from_rotation_y((120. * (1. - s.elapsed(s.extendo, 4.))).to_radians())
                }
                "extendo" => o.pose.translation.x += 332. * (1. - s.elapsed(s.extendo, 4.)),
                "Lift1" => o.pose.translation.z -= s.lift,
                "floater1" => {
                    if let Some(t) = s.floater {
                        o.pose.translation = self.floater.sample(s.age - t, false).translation;
                    }
                }
                "ClockDoor_Right" => {
                    o.pose.translation.y += 100.
                        * s.elapsed(s.levers[2], 1.)
                        * (1. - s.elapsed(s.clockroom_closed, 0.1))
                }
                "ClockDoor_Left" => {
                    o.pose.translation.y -= 100.
                        * s.elapsed(s.levers[2], 1.)
                        * (1. - s.elapsed(s.clockroom_closed, 0.1))
                }
                "donna_hunt" | "post_gryph_door" => {
                    o.draw = o.name != "donna_hunt" && s.gryphon.is_none();
                    o.solid = s.gryphon.is_none();
                }
                "rage_gear" => o.pose.translation.z -= 400. * s.elapsed(s.gryphon, 8.),
                "float_clock" | "clockdoor" | "monkey3" => {
                    o.pose.translation += vec3(0., 70., -360.) * ct;
                    if o.name == "clockdoor" {
                        o.pose.rotation = Quat::from_rotation_z(-std::f32::consts::FRAC_PI_2 * ct);
                    } else if o.name == "monkey3" {
                        o.pose.rotation = Quat::from_rotation_y(
                            (15. * (t * std::f32::consts::PI).sin()).to_radians(),
                        );
                    }
                }
                "spiral_o_doom" => {
                    o.pose.rotation = Quat::from_rotation_z(
                        ((-60. * (t / 4.).floor())
                            + if t.rem_euclid(4.) < 3. {
                                -30. * t.rem_euclid(4.)
                            } else {
                                -90. + 30. * (t.rem_euclid(4.) - 3.)
                            })
                        .to_radians(),
                    )
                }
                "cam_gear1" => o.pose.rotation = Quat::from_rotation_y((t * 90.).to_radians()),
                "plunger" => {
                    let a = t.rem_euclid(4.);
                    o.pose.translation.z += if a < 3. { 40. * a } else { 120. * (4. - a) };
                }
                "brk_pend" => {
                    o.pose.rotation = Quat::from_rotation_x(
                        (15. * (t * std::f32::consts::TAU).sin()).to_radians(),
                    )
                }
                "gear1" | "gear2" => {
                    o.pose.rotation = Quat::from_rotation_x(
                        (if o.name == "gear1" { 30. } else { -30. } * stop_time).to_radians(),
                    )
                }
                "clockmin" | "clockhr" | "monkeyass666" | "monkeyass667" => {
                    let (speed, end) = match o.name.as_str() {
                        "clockmin" => (60., 0.),
                        "clockhr" => (-10., -90.),
                        "monkeyass666" => (30., 0.),
                        _ => (-70., 0.),
                    };
                    let angle = (speed * stop_time).rem_euclid(360.);
                    o.pose.rotation =
                        Quat::from_rotation_y((angle + (end - angle) * stop).to_radians());
                }
                "clock_minute_hand" | "clock_hour_hand" => {
                    let (speed, end) = if o.name == "clock_minute_hand" {
                        (-32., 0.)
                    } else {
                        (17., 90.)
                    };
                    let start = s.gryphon.or_else(|| {
                        scene
                            .filter(|s| s.kind == Kind::Gryphon)
                            .map(|v| t - v.time)
                    });
                    let angle = start.map_or(0., |a| ((stop_time - a) * speed).rem_euclid(360.));
                    o.pose.rotation =
                        Quat::from_rotation_z((angle + (end - angle) * stop).to_radians());
                }
                "loco_hatter_key" => {
                    let pt = scene
                        .filter(|s| s.kind == Kind::Port)
                        .map_or(0., |s| s.time);
                    let spin = (if s.port.is_some() {
                        540.
                    } else {
                        (pt - 11.25).clamp(0., 0.5) * 1080.
                    })
                    .to_radians();
                    o.pose.rotation = Quat::from_rotation_z(std::f32::consts::PI + spin);
                    o.pose.translation.z -= 130.
                        * if s.port.is_some() {
                            1.
                        } else {
                            ((pt - 12.65) / 1.).clamp(0., 1.)
                        };
                }
                "dunkpanel" => {
                    if let Some(a) = s.hare {
                        o.pose.translation.z -= dunk(t - a);
                    }
                }
                "dormouse_beam_wand" => {
                    if let Some(a) = s.hare {
                        o.pose.rotation = Quat::from_rotation_z(
                            (60. * (((t - a).rem_euclid(8.) / 0.5).min(1.))).to_radians(),
                        );
                    }
                }
                n if n.contains("sky") || n.ends_with("_light") || n == "clock_light" => {
                    o.draw = false;
                    o.solid = false;
                }
                _ => {}
            }
            if old.translation != o.pose.translation || old.rotation != o.pose.rotation {
                o.collider = o.shape.at_for_npcs(o.pose.translation, o.pose.rotation);
            }
        }
        if rebuilt { crate::sim_maps::count("mechanism_rebuild_passes", 1); }
        Ok(())
    }
    fn door_target(&self, o: &Object) -> Option<bool> {
        match o.id {
            96 | 97 | 455 | 456 | 457 => Some(self.saved.port.is_some()),
            116 | 117 => Some(
                self.saved.stopped
                    || self
                        .saved
                        .scene
                        .as_ref()
                        .is_some_and(|s| s.kind == Kind::Stop && s.time >= 28.),
            ),
            _ if o.name == "port_bent" => Some(
                self.saved.port.is_some()
                    || self
                        .saved
                        .scene
                        .as_ref()
                        .is_some_and(|s| s.kind == Kind::Port && s.time >= 1.),
            ),
            _ => None,
        }
    }
    pub(super) fn validate_swing_leaves(&self, saved: &Saved) -> Result<()> {
        for &idx in &saved.reverse_swing {
            let leaf = &self.objects[usize::from(idx)];
            ensure!(
                leaf.class == "func_rotatingdoor" && self.door_target(leaf).is_none(),
                "Saved swing does not belong to a usable leaf"
            );
        }
        Ok(())
    }

    pub(super) fn door_pick(&self, w: &World, eye: Vec3, aim: Vec3) -> Option<usize> {
        self.door_pick_mode(w, eye, aim, crate::sim_maps::hatter_door_candidates())
    }
    fn door_pick_mode(&self, w: &World, eye: Vec3, aim: Vec3, defer: bool) -> Option<usize> {
        let mut counts = [0u64; 3];
        let picked = self.objects.iter().enumerate().find_map(|(k, o)| {
            if !o.class.contains("door")
                || self.door_target(o).is_some()
                || o.flags & (8 | 128) != 0
            {
                return None;
            }
            let target = (o.bounds.0 + o.bounds.1) * 0.5;
            let d = target - eye;
            // Preserve the original arithmetic, strict comparisons and object order.
            // Both traces are pure queries; their results are unused on rejection.
            let candidate = d.length() < 150.
                && d.normalize_or_zero().dot(aim.normalize_or_zero()) > 0.3;
            crate::sim_maps::count("hatter_door_considered", 1);
            crate::sim_maps::count("hatter_door_range_facing_rejected", u64::from(!candidate));
            if defer && !candidate {
                counts[2] += 1;
                crate::sim_maps::count("hatter_door_trace_pairs_deferred", 1);
                return None;
            }
            counts[0] += 1;
            crate::sim_maps::count("hatter_door_world_traces", 1);
            let tr = w.sweep(eye, target, Vec3::splat(0.5));
            counts[1] += 1;
            crate::sim_maps::count("hatter_door_own_traces", 1);
            let own = o.collider.trace(eye, target, Vec3::splat(0.5));
            (candidate
                && !tr.start_solid
                && tr.fraction + 0.02 >= own.fraction)
                .then_some(k)
        });
        crate::light_profile::door_counts(counts[0], counts[1], counts[2]);
        picked
    }
    #[cfg(not(target_os="vita"))]
    pub(super) fn check_door_candidates(&self, w: &World) -> Result<()> {
        let mut cases = 0;
        let mut selected = 0;
        for door in self.objects.iter().filter(|o| o.class.contains("door")) {
            let center = (door.bounds.0 + door.bounds.1) * 0.5;
            for offset in [Vec3::ZERO, Vec3::X * 149.999, Vec3::X * 150.,
                Vec3::X * 150.001, -Vec3::X * 80., Vec3::Y * 80.,
                -Vec3::Y * 80., Vec3::Z * 40.] {
                let eye = center + offset;
                let toward = (center - eye).normalize_or_zero();
                for aim in [Vec3::ZERO, toward, -toward, Vec3::X, Vec3::Y] {
                    // Independent pre-change search, including eager trace order.
                    let expected = self.objects.iter().enumerate().find_map(|(k, o)| {
                        if !o.class.contains("door") || self.door_target(o).is_some()
                            || o.flags & (8 | 128) != 0 { return None; }
                        let target = (o.bounds.0 + o.bounds.1) * 0.5;
                        let d = target - eye;
                        let tr = w.sweep(eye, target, Vec3::splat(0.5));
                        let own = o.collider.trace(eye, target, Vec3::splat(0.5));
                        (d.length() < 150.
                            && d.normalize_or_zero().dot(aim.normalize_or_zero()) > 0.3
                            && !tr.start_solid && tr.fraction + 0.02 >= own.fraction).then_some(k)
                    });
                    for defer in [false, true] {
                        ensure!(self.door_pick_mode(w, eye, aim, defer) == expected,
                            "Door candidate changed selection at {eye:?}, aim {aim:?}");
                    }
                    cases += 1;
                    selected += usize::from(expected.is_some());
                }
            }
        }
        ensure!(cases > 0 && selected > 0, "Door fixture lacks usable near-door cases");
        println!("PASS Clockwork door candidates: {cases} exact legacy selections, {selected} usable");
        Ok(())
    }
    pub(super) fn use_door(&mut self, w: &World, p: &Player, aim: Vec3) {
        let selected = self.door_pick(w, p.eye(), aim);
        if let Some(k) = selected {
            let center = (self.objects[k].bounds.0 + self.objects[k].bounds.1) * 0.5;
            for (j, o) in self.objects.iter().enumerate() {
                if o.class.contains("door")
                    && self.door_target(o).is_none()
                    && o.flags & 128 == 0
                    && ((o.bounds.0 + o.bounds.1) * 0.5).distance(center) < 150.
                {
                    self.saved.holds[j] = o.wait.max(3.);
                }
            }
        }
    }
    fn colliders_after(&self, fixed: &[Collider]) -> Vec<Collider> {
        let mut colliders = Vec::with_capacity(fixed.len() + self.objects.len());
        colliders.extend_from_slice(fixed);
        colliders.extend(self.objects.iter().filter(|o| o.solid).map(|o| o.collider.clone()));
        colliders
    }
    /// Only a moving leaf touching Alice can transfer an angular displacement.
    /// The trace ignores that one pusher and keeps every other obstacle. The
    /// final body must clear the complete publication, including the leaf.
    fn pushed_by_leaf(&self, old: &Saved, feet: Vec3, w: &mut World, fixed: &[Collider]) -> Option<Vec3> {
        let overlaps = |collider: &Collider| {
            let at = feet + PLAYER_CENTER;
            collider.trace(at, at, PLAYER_HALF).start_solid
        };
        let (k, leaf) = self.objects.iter().enumerate().find(|(k, o)| {
            o.solid && o.touch_field.is_some() && self.saved.doors[*k] != old.doors[*k]
                && overlaps(&o.collider)
        })?;
        let origin = leaf.base.translation;
        let start = leaf.swing(old, k);
        let rotation = Quat::from_rotation_z(start * std::f32::consts::FRAC_PI_2);
        if overlaps(&leaf.shape.at_for_npcs(origin, rotation)) {
            return None;
        }
        let delta = leaf.swing(&self.saved, k) - start;
        // The PC pusher transfers one 20 Hz angular step on contact.
        // Splitting that step into movement ticks changes the clearance at
        // the tip of a leaf and can move a stationary player twice.
        let quantum = (0.05 / leaf.duration).min(1.);
        let turn = delta.signum() * delta.abs().max(quantum) * std::f32::consts::FRAC_PI_2;
        let mut next = origin + Quat::from_rotation_z(turn) * (feet - origin);
        next.z = feet.z;
        if !w.body_clear(next) { return None; }
        let mut obstacles = fixed.to_vec();
        obstacles.extend(self.objects.iter().enumerate()
            .filter(|(i, o)| *i != k && o.solid).map(|(_, o)| o.collider.clone()));
        w.set_dynamic(obstacles);
        let trace = w.body_trace(feet, next);
        w.set_dynamic(self.colliders_after(fixed));
        (!trace.start_solid && trace.fraction == 1.).then_some(next)
    }

    pub(super) fn advance_motion(
        &mut self,
        dt: f32,
        map: &Bsp,
        w: &mut World,
        p: &mut Player,
        fixed: &[Collider],
    ) -> Result<()> {
        let old = self.saved.clone();
        let support = self
            .objects
            .iter()
            .enumerate()
            .find(|(_, o)| {
                o.solid && p.velocity.z <= 1. && {
                    let tr = o.collider.trace(
                        p.feet + PLAYER_CENTER,
                        p.feet + PLAYER_CENTER - Vec3::Z * 3.,
                        PLAYER_HALF,
                    );
                    !tr.start_solid && tr.fraction < 1. && tr.normal.z > 0.65
                }
            })
            .map(|(k, o)| (k, o.pose));
        self.saved.age = (self.saved.age + dt).min(1e7);
        self.saved.lift = approach(
            self.saved.lift,
            if self.saved.lift_up { 0. } else { 170. },
            dt * 850.,
        );
        for (k, o) in self.objects.iter().enumerate() {
            if o.class == "func_sinkobject" {
                let occupied = support.is_some_and(|(j, _)| j == k);
                let speed = if occupied { o.speed } else { o.speed.min(100.) };
                self.saved.sinks[k] = approach(
                    self.saved.sinks[k],
                    if occupied { o.limit } else { 0. },
                    speed * dt,
                );
            }
            if !o.class.contains("door") {
                continue;
            }
            let scripted = self.door_target(o);
            let center = p.feet + PLAYER_CENTER;
            if scripted.is_none() && o.in_touch_field(center) {
                self.saved.holds[k] = o.wait.max(3.);
            }
            let open = scripted.unwrap_or(self.saved.holds[k] > 0.);
            self.saved.holds[k] = (self.saved.holds[k] - dt).max(0.);
            let previous = self.saved.doors[k];
            let next = approach(previous, if open { 1. } else { 0. }, dt / o.duration);
            self.saved.doors[k] = next;
            if o.class == "func_rotatingdoor" && scripted.is_none() {
                // The close timer starts at full opening. Touching again
                // while open extends it from the most recent contact.
                if previous < 1. && next == 1. {
                    self.saved.holds[k] = o.wait.max(3.);
                }
                // RotatingDoor chooses the arc from the activator only when
                // leaving CLOSED. A reversal during closing keeps that arc.
                let index = k as u16;
                if previous == 0. && next > 0. {
                    let offset = center - o.base.translation;
                    let positive = offset.dot(o.swing_normal) < 0.;
                    if positive != (o.hinge_sign() > 0.) {
                        let at = self.saved.reverse_swing.partition_point(|&j| j < index);
                        self.saved.reverse_swing.insert(at, index);
                    }
                } else if previous > 0. && next == 0. {
                    self.saved.reverse_swing.retain(|&j| j != index);
                }
            }
        }
        self.rebuild(map)?;
        let carry = support.map_or(Vec3::ZERO, |(k, old)| {
            let new = self.objects[k].pose;
            new.point(old.rotation.inverse() * (p.feet - old.translation)) - p.feet
        });
        w.set_dynamic(fixed.to_vec());
        let tr = w.sweep(
            p.feet + PLAYER_CENTER,
            p.feet + carry + PLAYER_CENTER,
            PLAYER_HALF,
        );
        w.set_dynamic(self.colliders_after(fixed));
        if !self.scripted() && (tr.start_solid || tr.fraction < 1. || !w.body_clear(p.feet + carry))
        {
            if support.is_none() && !tr.start_solid && tr.fraction == 1. {
                if let Some(next) = self.pushed_by_leaf(&old, p.feet, w, fixed) {
                    p.feet = next;
                    return Ok(());
                }
            }
            // A cushion can reach fixed geometry before its authored sink limit.
            // Stop that rider's cushion without stopping the independent clock,
            // doors and scene clocks while Alice remains on the chair.
            if let Some((k, _)) = support.filter(|(k, _)| self.objects[*k].class == "func_sinkobject") {
                self.saved.sinks[k] = old.sinks[k];
                self.rebuild(map)?;
                w.set_dynamic(self.colliders_after(fixed));
                if w.body_clear(p.feet) {
                    return Ok(());
                }
            }
            self.saved = old;
            self.rebuild(map)?;
            w.set_dynamic(self.colliders_after(fixed));
        } else if !self.scripted() {
            p.feet += carry;
        }
        Ok(())
    }
}
pub(super) fn dunk(t: f32) -> f32 {
    let t = (t - 3.).max(0.).rem_euclid(12.);
    if t < 0.5 {
        t * 600.
    } else if t < 6. {
        300.
    } else {
        300. * (1. - ((t - 6.) / 3.6).min(1.))
    }
}

#[cfg(test)]
mod swing_tests {
    use super::*;

    fn corridor(a: &mut Assets, map: &Bsp) -> Result<(Clockwork, [usize; 2])> {
        let room = Clockwork::load(a, map)?;
        let pair = [60, 61].map(|model| {
            room.objects.iter().position(|o| o.model == model).unwrap()
        });
        Ok((room, pair))
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn lateral_approach_opens_both_leaves_from_either_side() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        for (x, y, sign) in [
            (-3312., 2792., 1.), (-3312., 2600., 1.), (-3312., 2696., 1.),
            (-3440., 2792., -1.), (-3440., 2600., -1.), (-3440., 2696., -1.),
            (-3282., 2696., 0.),
            (-3293., 2696., 1.), (-3292.875, 2696., 0.),
            (-3459., 2696., -1.), (-3459.125, 2696., 0.),
        ] {
            let (mut room, pair) = corridor(&mut a, &map)?;
            let start = vec3(x, y, 192.125);
            for leaf in pair {
                let field = &room.objects[leaf];
                assert!(field.in_touch_field(vec3(-3312., 2839., 208.125)));
                assert!(!field.in_touch_field(vec3(-3312., 2839.125, 208.125)));
            }
            let mut player = Player::new(start);
            world.set_dynamic(room.colliders());
            assert!(world.body_clear(start), "blocked at {start:?}");
            for _ in 0..60 {
                room.advance_motion(1. / 30., &map, &mut world, &mut player, &[])?;
            }
            assert_eq!(pair.map(|i| room.objects[i].swing(&room.saved, i)), [-sign, sign],
                "approach at {start:?}");
            assert_eq!(player.feet, start);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn door_wait_starts_when_fully_open_and_extends_on_late_contact() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        for hz in [20, 30, 60, 120] {
            for linger in [false, true] {
                let (mut room, pair) = corridor(&mut a, &map)?;
                let near = vec3(-3312., 2696., 192.125);
                let mut player = Player::new(near);
                world.set_dynamic(room.colliders());
                let contact = if linger { 3 * hz } else { hz / 5 };
                let mut full = None;
                let mut closing = None;
                for tick in 1..=8 * hz {
                    if tick > contact { player.feet.x = -3272.; }
                    room.advance_motion(1. / hz as f32, &map, &mut world, &mut player, &[])?;
                    let [left, right] = pair.map(|i| room.saved.doors[i]);
                    assert_eq!(left, right);
                    if left == 1. { full.get_or_insert(tick); }
                    if left < 1. && full.is_some() { closing.get_or_insert(tick); }
                    if tick == hz || tick == 2 * hz {
                        let resume = room.snapshot();
                        room.restore(&resume, &map)?;
                        assert_eq!(room.snapshot(), resume);
                    }
                }
                let wait = closing.unwrap() - full.unwrap().max(contact);
                assert!((3 * hz - 1..=3 * hz + 2).contains(&wait),
                    "{hz} Hz, linger {linger}, hold of {wait} ticks");
                assert_eq!(pair.map(|i| room.saved.doors[i]), [0., 0.]);
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn returning_to_the_arc_moves_alice_without_freezing_the_room() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        for (x, y, final_x, final_y) in [
            (-3453.5635, 2775.2019, -3452.66, 2779.2468),
            (-3449., 2776., -3448.061, 2779.8047),
            (-3470., 2776., -3470., 2776.),
            (-3432., 2778., -3430.9795, 2780.9106),
        ] {
            for hz in [20, 30, 60, 120] {
                let (mut room, pair) = corridor(&mut a, &map)?;
                let mut player = Player::new(vec3(-3312., 2696., 192.125));
                world.set_dynamic(room.colliders());
                let dt = 1. / hz as f32;
                for tick in 0..2 * hz {
                    if tick == hz / 2 {
                        player.feet = vec3(x, y, 192.125);
                        assert!(world.body_clear(player.feet));
                    }
                    let before = room.saved.age;
                    room.advance_motion(dt, &map, &mut world, &mut player, &[])?;
                    assert_eq!(room.saved.age, before + dt, "stalled at {hz} Hz, step {tick}, {x} {y}");
                    assert!(world.body_clear(player.feet));
                }
                assert_eq!(pair.map(|i| room.saved.doors[i]), [1., 1.]);
                let end = vec3(final_x, final_y, 192.125);
                let error = player.feet.distance(end);
                if x == -3470. {
                    assert_eq!(player.feet, end);
                } else {
                    assert!(player.feet.y > y && player.feet.x > x);
                    assert!(error < 0.02, "{hz} Hz, {x} {y}, {error}");
                }
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn a_blocked_door_push_keeps_the_original_pose_and_player() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let (mut room, pair) = corridor(&mut a, &map)?;
        let mut player = Player::new(vec3(-3312., 2696., 192.125));
        let wall = [Collider::box_bounds(
            vec3(-3500., 2793., 185.), vec3(-3400., 2800., 280.),
        )];
        world.set_dynamic(room.colliders_after(&wall));
        for _ in 0..10 {
            room.advance_motion(0.05, &map, &mut world, &mut player, &wall)?;
        }
        let contact = vec3(-3449., 2776., 192.125);
        player.feet = contact;
        assert!(world.body_clear(contact));
        assert!(!world.body_clear(vec3(-3448.061, 2779.8047, 192.125)));
        let mut blocked = false;
        for _ in 0..30 {
            let before = pair.map(|i| room.saved.doors[i]);
            room.advance_motion(0.05, &map, &mut world, &mut player, &wall)?;
            assert_eq!(contact, player.feet);
            assert!(world.body_clear(contact));
            if before == pair.map(|i| room.saved.doors[i]) {
                assert!(before[0] < 1.);
                blocked = true;
                break;
            }
        }
        assert!(blocked);
        // Unblocking this door must also restore normal collision publication.
        world.set_dynamic(room.colliders());
        for _ in 0..10 {
            room.advance_motion(0.05, &map, &mut world, &mut player, &[])?;
        }
        assert_eq!(pair.map(|i| room.saved.doors[i]), [1., 1.]);
        assert!(player.feet.distance(vec3(-3448.061, 2779.8047, 192.125)) < 0.02);
        assert!(world.body_clear(player.feet));
        Ok(())
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn laboratory_leaves_open_away_and_keep_their_arc_across_a_save() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        for hz in [30, 60, 144] {
            for side in [1_f32, -1.] {
                let mut room = Clockwork::load(&mut a, &map)?;
                let [left, right] = [52, 53].map(|model| {
                    room.objects.iter().position(|o| o.model == model).unwrap()
                });
                let start = vec3(-7245.58, 3920. + side * 41.23, 32.125);
                let mut player = Player::new(start);
                world.set_dynamic(room.colliders());
                assert!(world.body_clear(start));
                let dt = 1. / hz as f32;
                for frame in 1..=2 * hz {
                    let before = room.saved.age;
                    room.advance_motion(dt, &map, &mut world, &mut player, &[])?;
                    assert_eq!(room.saved.age, before + dt, "stalled at {hz} Hz, step {frame}");
                    assert!(world.body_clear(start));
                    assert_eq!(player.feet, start);
                    if frame == hz / 2 {
                        let poses = [left, right].map(|i| room.objects[i].pose.rotation);
                        let saved = room.snapshot();
                        let mut loaded = Clockwork::load(&mut a, &map)?;
                        loaded.restore(&saved, &map)?;
                        assert_eq!(poses, [left, right].map(|i| loaded.objects[i].pose.rotation));
                        assert_eq!(loaded.snapshot(), saved);
                        room = loaded;
                    }
                }
                assert_eq!(room.objects[left].swing(&room.saved, left), -side);
                assert_eq!(room.objects[right].swing(&room.saved, right), side);
                if hz != 30 { continue; }

                // Reopen while closing from the other side. The two leaves
                // finish their current arc. Only full closure clears it.
                player.feet = vec3(-7266.49, 4019.09, 32.125);
                assert!(world.body_clear(player.feet));
                for i in [left, right] { room.saved.holds[i] = 0.; }
                for _ in 0..15 {
                    room.advance_motion(dt, &map, &mut world, &mut player, &[])?;
                }
                assert!((0.6..0.7).contains(&room.saved.doors[left]));
                let away = player.feet;
                player.feet = vec3(-7266.33, 3920. - side * 98., 32.125);
                assert!(world.body_clear(player.feet));
                for i in [left, right] { room.saved.holds[i] = 1.; }
                room.advance_motion(dt, &map, &mut world, &mut player, &[])?;
                assert!(room.objects[left].swing(&room.saved, left) * side < -0.67);
                player.feet = away;
                for i in [left, right] { room.saved.holds[i] = 0.; }
                for _ in 0..50 {
                    room.advance_motion(dt, &map, &mut world, &mut player, &[])?;
                }
                assert_eq!(room.saved.doors[left], 0.);
                assert_eq!(room.saved.doors[right], 0.);
                assert!(room.saved.reverse_swing.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires game data in LOOKING_GLASS_TEST_DATA"]
    fn legacy_mid_swing_uses_the_old_arc_and_invalid_leaf_sets_are_rejected() -> Result<()> {
        let base = std::env::var_os("LOOKING_GLASS_TEST_DATA").context("Missing game data")?;
        let mut a = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&a.read("maps/hatter1.bsp")?)?;
        let mut room = Clockwork::load(&mut a, &map)?;
        let slot = |model| room.objects.iter().position(|o| o.model == model).unwrap();
        let (i, j, fixed) = (slot(52), slot(53), slot(50));
        room.saved.doors[i] = 0.5;
        room.saved.doors[fixed] = 0.25;
        let old = room.snapshot();
        assert!(old.get("reverse_swing").is_none());
        room.restore(&old, &map)?;
        assert_eq!(room.objects[i].swing(&room.saved, i), 0.5);
        let key = room.objects[i].inputs(&room.saved, i, 0., 0.);
        let mut reversed = old.clone();
        reversed["reverse_swing"] = serde_json::json!([i]);
        room.restore(&reversed, &map)?;
        assert_eq!(room.objects[i].swing(&room.saved, i), -0.5);
        assert!(key != room.objects[i].inputs(&room.saved, i, 0., 0.));
        for invalid in [vec![i, i], vec![j], vec![fixed], vec![room.objects.len()]] {
            let mut bad = old.clone();
            bad["reverse_swing"] = serde_json::json!(invalid);
            assert!(room.restore(&bad, &map).is_err());
            assert_eq!(room.snapshot(), reversed);
        }
        Ok(())
    }
}
