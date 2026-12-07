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

    /// The garden3 ice floor (`icefloor2nd*`), the marble ice (`marble_ice*`) and the end
    /// pieces (`end_piece*`, `end_fall1`) are controller-owned movers. Every spot Alice can
    /// stand on one must read the flags of the side she lands on, from the first collider in
    /// list order that ties the contact, as the sweep keeps it. The check runs twice: with the
    /// pieces published as dynamic colliders and as settled supports (a piece at rest).
    #[test]
    fn ice_floor_movers_read_the_side_they_land_on() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/garden3.bsp")?)?;
        let mut world = World::from_bsp(&map)?;
        let objects = load(&map)?;
        let named = |prefix: &str| objects.iter().filter(|o| o.name.starts_with(prefix)).count();
        assert_eq!(named("icefloor2nd"), 19);
        assert!(named("marble_ice") > 0 && named("end_piece") > 0 && named("end_fall1") == 1);
        let tested = |o: &&Object| ["icefloor2nd", "marble_ice", "end_piece", "end_fall1"]
            .iter().any(|p| o.name.starts_with(p));
        let order: Vec<_> = objects.iter().map(|o| (&o.collider, Some(o.model))).collect();
        let ice = retail_ground_coefficients(SURF_SLICK);
        let mut static_ice = 0;
        for settled in [false, true] {
            let colliders: Vec<_> = objects.iter().map(|o| o.collider.clone()).collect();
            if settled {
                world.set_dynamic(Vec::new());
                world.set_settled_supports(colliders);
            } else {
                world.set_settled_supports(Vec::new());
                world.set_dynamic(colliders);
            }
            let (mut spots, mut slick, mut ties) = (0, 0, 0);
            let mut end_ties = Vec::new();
            let mut standing = std::collections::BTreeMap::<&str, usize>::new();
            for o in objects.iter().filter(tested) {
                let footings = world.test_mover_footings(&o.collider, 0.25);
                *standing.entry(&o.name).or_default() += footings.len();
                for (feet, flags) in &footings {
                    let (winner, expected) = World::test_landing_side(&map, &order, *feet, 0.25)
                        .expect("a footing has a contact");
                    assert_eq!(flags & SURF_SLICK, expected & SURF_SLICK,
                        "settled={settled} {} at {feet}: won by {}", o.name, objects[winner].name);
                    assert_eq!(retail_ground_coefficients(*flags), retail_ground_coefficients(expected & SURF_SLICK));
                    spots += 1;
                    slick += usize::from(flags & SURF_SLICK != 0);
                    ties += usize::from(objects[winner].name != o.name);
                    // S2: end_fall1 and the end pieces are solid and at rest together until
                    // 0.6 s after the end event. Whichever comes first in list order keeps a
                    // tied contact; record who wins.
                    if (o.name == "end_fall1") != (objects[winner].name == "end_fall1")
                        && (o.name.starts_with("end_piece") || objects[winner].name.starts_with("end_piece"))
                    {
                        let own = World::test_landing_side(&map, &[(&o.collider, Some(o.model))], *feet, 0.25)
                            .map(|(_, f)| f & SURF_SLICK != 0);
                        end_ties.push((o.name.clone(), objects[winner].name.clone(), expected & SURF_SLICK != 0, own));
                    }
                    if flags & SURF_SLICK != 0 {
                        assert_eq!(retail_ground_coefficients(*flags), ice);
                    }
                }
            }
            println!("settled={settled}: {spots} spots, {slick} slick, {ties} won by an earlier tied piece");
            println!("standing spots per piece: {standing:?}");
            println!("end_fall1 against end_piece*, (stood on, won by, slick, own side slick): {end_ties:?}");
            // Every ice floor piece reads as ice somewhere. A piece with no standing spot of
            // its own (all covered by its neighbours or the static floor) is named here.
            for o in objects.iter().filter(|o| o.name.starts_with("icefloor2nd")) {
                let footings = world.test_mover_footings(&o.collider, 0.25);
                let Some((at, _)) = footings.iter().find(|(_, f)| f & SURF_SLICK != 0) else {
                    panic!("settled={settled} {} has no slick spot", o.name);
                };
                if !settled {
                    static_ice += world.test_static_footings(*at, 512.).iter()
                        .filter(|(_, f)| f & SURF_SLICK != 0).count();
                }
            }
            for name in NO_STANDING_SPOT {
                assert_eq!(standing.get(name).copied(), Some(0), "settled={settled} {name}");
            }
            assert!(spots > 200 && slick > spots / 2, "settled={settled}: {slick} of {spots}");
        }
        assert!(static_ice > 0, "no static ice beside the ice floor");
        // Pieces without a footing side keep the normal grip.
        world.set_settled_supports(Vec::new());
        world.set_dynamic(objects.iter().map(|o| o.collider.clone()).collect());
        let mut grips = 0;
        for o in objects.iter().filter(|o| world_has_no_footing_side(&map, o.model)) {
            for (_, flags) in world.test_mover_footings(&o.collider, 0.25) {
                assert_eq!(retail_ground_coefficients(flags), (6., 10.), "{}", o.name);
                grips += 1;
            }
        }
        assert!(grips > 0, "no standing spot on a non-slick garden3 mover");
        Ok(())
    }
    /// Tested pieces with no standing spot of their own.
    const NO_STANDING_SPOT: [&str; 0] = [];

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
