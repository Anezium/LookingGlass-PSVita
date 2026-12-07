//! Drawing and collision share the gate, pillar and floor transforms.
use super::*;
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Door {
    pub open: bool,
    pub fraction: f32,
    pub latched: bool,
}
impl Door {
    pub fn new(open: bool) -> Self {
        Self {
            open,
            fraction: if open { 1. } else { 0. },
            latched: false,
        }
    }
    pub fn advance(&mut self, dt: f32, travel: f32) {
        let delta = dt * 10000. / travel;
        self.fraction = if self.open {
            (self.fraction + delta).min(1.)
        } else {
            (self.fraction - delta).max(0.)
        };
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.fraction.is_finite()
                && (0. ..=1.).contains(&self.fraction)
                && (!self.latched || self.open),
            "Invalid chase door"
        );
        Ok(())
    }
}
pub(super) struct Object {
    pub model: usize,
    pub name: String,
    pub base: Transform,
    pub door: Option<usize>,
    pub pose: Option<Transform>,
    pub collider: Collider,
}
pub(super) fn owns(e: &crate::levels::Entity) -> bool {
    e.get("classname")
        .is_some_and(|s| matches!(s.as_str(), "script_object" | "func_door"))
}
pub(super) fn load(map: &Bsp) -> Result<Vec<Object>> {
    map.entities
        .iter()
        .enumerate()
        .filter(|(_, e)| owns(e))
        .map(|(id, e)| {
            let model = e["model"].trim_start_matches('*').parse()?;
            let base = data::at(e);
            Ok(Object {
                model,
                name: e.get("targetname").cloned().unwrap_or_default(),
                base,
                door: DOORS.iter().position(|&n| n == id),
                pose: Some(base),
                collider: Collider::model(map, model, base.translation, base.rotation, true)?,
            })
        })
        .collect()
}
// Independent numeric schedule: piece, delay after callback, travel seconds, X/Z degrees.
const ICE: &[(usize, f32, f32, f32, f32)] = &[
    (1, 0.9, 6., -55., 55.),
    (2, 1.1, 6.4, -55., 0.),
    (3, 1.2, 6.4, 0., 55.),
    (4, 1.5, 6., -45., 45.),
    (5, 1.7, 7.5, 0., 60.),
    (6, 1.7, 6.4, 0., -55.),
    (7, 1.8, 6., -55., 55.),
    (8, 2., 6.4, -55., 0.),
    (9, 2., 6., 0., 35.),
    (10, 2.3, 6.4, 0., 55.),
    (11, 2.3, 6., -45., 45.),
    (12, 2.4, 6.4, 0., -35.),
    (13, 2.6, 6., -45., 45.),
    (14, 2.6, 6.4, -55., 0.),
    (15, 2.8, 6., -45., 55.),
    (16, 3.1, 6.4, 0., 55.),
    (17, 3.1, 6., -45., 45.),
    (18, 3.2, 6.4, 0., 55.),
    (19, 3.5, 6., -45., 45.),
];
const MARBLE_ICE: &[(usize, f32, f32, f32, f32)] = &[
    (1, 0.2, 6., -55., 55.),
    (2, 0.5, 6.4, 0., 55.),
    (3, 0.6, 6.4, -55., 0.),
    (4, 0.9, 7.5, 0., 55.),
];
const END_PIECES: &[(usize, f32, f32, f32, f32)] = &[
    (1, 0.1, 6., -55., 55.),
    (2, 0.1, 6.4, -55., 55.),
    (3, 0.1, 5.8, -55., 55.),
    (4, 0.3, 6., -55., 55.),
    (5, 0.3, 6.4, -55., 55.),
    (6, 0.4, 7., -55., 55.),
    (7, 0.4, 6., -55., 55.),
    (8, 0.4, 5.8, -55., 55.),
];
fn falling(
    mut p: Transform,
    t: f32,
    piece: usize,
    schedule: &[(usize, f32, f32, f32, f32)],
) -> Option<Transform> {
    let &(_, delay, seconds, x, z) = schedule.iter().find(|v| v.0 == piece)?;
    let f = ((t - delay) / seconds).clamp(0., 1.);
    if f == 1. {
        return None;
    }
    p.translation.z -= 2400. * f;
    p.rotation = p.rotation
        * Quat::from_rotation_z((z * f).to_radians())
        * Quat::from_rotation_x((x * f).to_radians());
    Some(p)
}
impl Garden {
    pub(super) fn rebuild(&mut self, map: &Bsp) -> Result<()> {
        for o in &mut self.objects {
            let mut pose = Some(o.base);
            if let Some(k) = o.door {
                pose.as_mut().unwrap().translation.z +=
                    self.data.travel[k] * self.saved.doors[k].fraction;
            }
            if o.name == "falling_pillar1" {
                if let Some(at) = self.saved.pillar {
                    let t = (self.saved.age - at - 0.2).max(0.);
                    if t >= 4. {
                        pose = None;
                    } else {
                        pose.as_mut().unwrap().rotation *=
                            Quat::from_rotation_z((-10. * t * t).to_radians());
                    }
                }
            }
            if let Some(at) = self.saved.ice {
                if let Some(n) = o
                    .name
                    .strip_prefix("icefloor2nd")
                    .and_then(|v| v.parse().ok())
                {
                    pose = falling(o.base, self.saved.age - at, n, ICE);
                }
                if let Some(n) = o
                    .name
                    .strip_prefix("marble_ice")
                    .and_then(|v| v.parse().ok())
                {
                    pose = falling(o.base, self.saved.age - at, n, MARBLE_ICE);
                }
            }
            if let Some(at) = self.saved.end {
                if let Some(n) = o
                    .name
                    .strip_prefix("end_piece")
                    .and_then(|v| v.parse().ok())
                {
                    pose = falling(o.base, self.saved.age - at, n, END_PIECES);
                }
                if o.name == "end_fall1" && self.saved.age - at >= 0.6 {
                    pose = None;
                }
            }
            if let Some(p) = pose {
                if o.pose.is_none_or(|old| {
                    old.translation != p.translation || old.rotation != p.rotation
                }) {
                    o.collider = Collider::model(map, o.model, p.translation, p.rotation, true)?;
                }
            }
            o.pose = pose;
        }
        let shroom_pose = self.objects.iter()
            .find(|o| o.name == "falling_pillar1").and_then(|o| o.pose)
            .map(|pillar| {
                let base = self.data.points["falling_pillar1"];
                let shroom = self.data.points["falling_pillar_shroom1"];
                Transform {
                    translation: pillar.point(base.rotation.conjugate() * (shroom.translation - base.translation)),
                    rotation: pillar.rotation * base.rotation.conjugate() * shroom.rotation,
                }
            });
        if let Some(pose) = shroom_pose {
            if self.shroom.as_ref().is_none_or(|(old, _)|
                old.translation != pose.translation || old.rotation != pose.rotation) {
                self.shroom = Some((pose, Collider::triangles(
                    &self.data.shroom_triangles, pose.translation, pose.rotation)));
            }
        } else {
            self.shroom = None;
        }
        let colliders = self.colliders();
        self.data.world.set_dynamic(colliders);
        Ok(())
    }
}

#[cfg(test)]
mod slick_tests {
    use super::*;
    use crate::collision::{World, SURF_SLICK};
    use crate::movement::retail_ground_coefficients;

    /// The garden3 ice floor pieces (`icefloor2nd*`) are controller-owned movers. Standing on
    /// one before it breaks must read its brush side as slick, like the static ice beside it.
    #[test]
    fn ice_floor_movers_are_slick_like_the_static_ice() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/garden3.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let objects = load(&map)?;
        let floor: Vec<_> = objects.iter().filter(|o| o.name.starts_with("icefloor2nd")).collect();
        assert_eq!(floor.len(), 19);
        world.set_dynamic(objects.iter().map(|o| o.collider.clone()).collect());
        let ice = retail_ground_coefficients(SURF_SLICK);
        let (mut slick_pieces, mut static_ice, mut grips) = (0, 0, 0);
        for o in &floor {
            let footings = world.test_mover_footings(&o.collider, 0.25);
            let slick: Vec<_> = footings.iter().filter(|(_, f)| f & SURF_SLICK != 0).collect();
            println!("{} *{}: {} footings, {} slick", o.name, o.model, footings.len(), slick.len());
            for (feet, flags) in &slick {
                assert_eq!(retail_ground_coefficients(*flags), ice, "{} at {feet}", o.name);
            }
            if let Some((at, _)) = slick.first() {
                slick_pieces += 1;
                static_ice += world.test_static_footings(*at, 512.).iter()
                    .filter(|(_, f)| f & SURF_SLICK != 0).count();
            }
        }
        for o in objects.iter().filter(|o| world_has_no_footing_side(&map, o.model)) {
            for (_, flags) in world.test_mover_footings(&o.collider, 0.25) {
                assert_eq!(retail_ground_coefficients(flags), (6., 10.), "{}", o.name);
                grips += 1;
            }
        }
        assert!(slick_pieces >= 15, "only {slick_pieces} of 19 ice floor pieces read as ice");
        assert!(static_ice > 0, "no static ice beside the ice floor");
        assert!(grips > 0, "no standing spot on a non-slick garden3 mover");
        Ok(())
    }

    fn world_has_no_footing_side(map: &Bsp, model: usize) -> bool {
        map.models[model].brushes.clone().all(|i| {
            let b = &map.brushes[i];
            b.sides.clone().all(|side| {
                let shader = map.side_shaders.get(side).copied().unwrap_or(b.shader);
                map.shaders[shader].flags & 0x0200_0003 == 0
            })
        })
    }
}
