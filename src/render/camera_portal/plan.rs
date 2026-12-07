//! One-level camera-portal and mirror planning shared by the host path and
//! the retained Vita renderer (DR-18). Discovery reads only the BSP and the
//! material specs, and the per-frame planner is pure data: the retained
//! renderer binds the returned plans without inheriting host GL state, and a
//! planned-away aperture costs nothing because it never reaches a target.

use super::*;

/// One discovered portal or mirror aperture, before any GL object exists.
/// The retained renderer can hold these for a map without loading host
/// materials, meshes or animation puppets.
pub(crate) struct Aperture {
    pub surface: usize,
    pub model: usize,
    pub center: Vec3,
    pub normal: Vec3,
    pub destination: Vec3,
    pub forward: Vec3,
    pub mirror: bool,
    /// The fortress1 school window carries a walking pupil on its remote side.
    pub pupil: bool,
    /// The hatter1 mirror seats the Cheshire Cat in its reflection.
    pub cat: bool,
    pub local: Vec<Vec3>,
    pub indices: Vec<u16>,
}

impl Aperture {
    /// The retained renderer plans from discovered apertures the same way the
    /// host path plans from loaded portals; bound at its map load.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn view(&self) -> ApertureView<'_> {
        ApertureView {
            surface: self.surface,
            model: self.model,
            center: self.center,
            normal: self.normal,
            destination: self.destination,
            forward: self.forward,
            mirror: self.mirror,
            local: &self.local,
        }
    }
}

/// The borrowed planning slice of one aperture.
pub(crate) struct ApertureView<'a> {
    pub surface: usize,
    pub model: usize,
    pub center: Vec3,
    pub normal: Vec3,
    pub destination: Vec3,
    pub forward: Vec3,
    pub mirror: bool,
    pub local: &'a [Vec3],
}

/// Find every camera-portal aperture in one map: surfaces whose shader carries
/// the `portal` material flag, linked to a `portal_surface` marker and, for
/// real portals, a matching `portal_camera`. Keep this a pure read of the BSP:
/// the host path layers meshes and materials on top, and the retained Vita
/// renderer binds the apertures directly.
pub(crate) fn discover(
    name: &str,
    map: &Bsp,
    specs: &BTreeMap<String, texture::MaterialSpec>,
) -> Result<Vec<Aperture>> {
    let mut apertures = Vec::new();
    for (model, m) in map.models.iter().enumerate() {
        let owner = map
            .entities
            .iter()
            .find(|e| e.get("model").is_some_and(|s| s == &format!("*{model}")));
        let base = owner
            .and_then(|e| e.get("origin"))
            .and_then(|s| vector(s))
            .unwrap_or(Vec3::ZERO);
        for surface in m.surfaces.clone() {
            let s = &map.surfaces[surface];
            if !specs
                .get(&map.shaders[s.shader].name.to_lowercase())
                .is_some_and(|s| s.camera_portal)
            {
                continue;
            }
            let (vertices, indices) = map.triangulate(s);
            if vertices.is_empty() || indices.is_empty() {
                continue;
            }
            let center = vertices.iter().map(|v| v.position).sum::<Vec3>() / vertices.len() as f32;
            let normal = vertices[0].normal.normalize_or_zero();
            let marker = map
                .entities
                .iter()
                .filter(|e| e.get("classname").is_some_and(|s| s == "portal_surface"))
                .filter_map(|e| Some((e, vector(e.get("origin")?)?.distance(center + base))))
                .filter(|(_, d)| *d < 64.)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|p| p.0);
            let mirror = (name == "keep" && owner.and_then(|e| e.get("targetname")).is_some_and(|n| n == "mirror"))
                || (name == "hatter1" && marker.is_some_and(|e| !e.contains_key("target")));
            let (destination, forward) = if mirror { (Vec3::ZERO, normal) } else {
            let Some(link) = marker.and_then(|e| e.get("target")) else {
                continue;
            };
            let Some(camera) = map.entities.iter().find(|e| {
                e.get("classname").is_some_and(|s| s == "portal_camera")
                    && e.get("targetname") == Some(link)
            }) else {
                continue;
            };
            let Some(destination) = camera.get("origin").and_then(|s| vector(s)) else {
                continue;
            };
            // A portal camera aims at a target entity, or holds a Quake yaw
            // `angle` when no `target` key is present (the skool2 windows have
            // no aim target). An unresolved `target` skips the portal.
            let forward = if let Some(target) = camera.get("target") {
                let Some(aim) = map.entities
                    .iter()
                    .find(|e| e.get("targetname").is_some_and(|s| s == target))
                    .and_then(|e| e.get("origin"))
                    .and_then(|s| vector(s))
                else {
                    continue;
                };
                (aim - destination).normalize_or_zero()
            } else {
                let yaw = camera
                    .get("angle")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.)
                    .to_radians();
                vec3(yaw.cos(), yaw.sin(), 0.)
            };
            (destination, forward) };
            if normal.length_squared() < 0.9 || forward.length_squared() < 0.9 {
                continue;
            }
            let pupil = name == "fortress1"
                && owner
                    .and_then(|e| e.get("targetname"))
                    .is_some_and(|s| s == "window_portal");
            let cat = name == "hatter1" && mirror;
            apertures.push(Aperture {
                surface,
                model,
                center,
                normal,
                destination,
                forward,
                mirror,
                pupil,
                cat,
                local: vertices.iter().map(|v| v.position).collect(),
                indices,
            });
        }
    }
    Ok(apertures)
}

/// The strict offscreen recursion budget: exactly one level. A portal seen
/// through another portal is never planned, so the frame cost of the aperture
/// set is bounded by the aperture count.
pub(crate) const MAX_DEPTH: u32 = 1;

/// Apertures beyond this eye distance are not rendered: the projected aperture
/// is small, and its low-resolution view would be indistinguishable from the
/// host texture. Stationary apertures are already handled by PVS; this gate
/// also covers moving mirrors and doors.
pub(crate) const PLAN_RANGE: f32 = 4096.;

/// One planned offscreen view: everything a renderer needs to draw the remote
/// room, with no host object attached.
pub(crate) struct PortalPlan {
    /// Index into the planned aperture slice.
    pub aperture: usize,
    /// The virtual eye, look direction and up axis for the offscreen view.
    pub eye: Vec3,
    pub direction: Vec3,
    pub up: Vec3,
    /// The aperture plane in world space, for oblique near-plane clipping.
    pub plane: Vec4,
    /// The point whose PVS cluster drives the offscreen view.
    pub pvs: Vec3,
    pub mirror: bool,
    /// The offscreen render target size for this view.
    pub target: (u32, u32),
}

/// The low-resolution Vita budget target for one offscreen view: a 320-pixel
/// wide view of the main camera aspect, height capped at a 256-pixel budget,
/// both aligned up to 4 texels. A 16:9 panel plans 320x180.
pub(crate) fn budget_target(aspect: f32) -> (u32, u32) {
    const WIDTH: u32 = 320;
    let height = ((WIDTH as f32 / aspect.max(0.1)).round() as u32).clamp(1, 256);
    (WIDTH, (height + 3) & !3)
}

/// DR-18: the retained path reads a mirror's target with U flipped instead of flipping its
/// projection, which would invert the winding its fixed-cull world pipelines rely on.
pub(crate) fn retained_flip_u(mirror: bool, retained: bool) -> bool {
    mirror && retained
}

pub(crate) fn transform(model: usize, transforms: &[(usize, Vec3, Quat)]) -> Option<(Vec3, Quat)> {
    if model == 0 {
        Some((Vec3::ZERO, Quat::IDENTITY))
    } else {
        transforms
            .iter()
            .find(|t| t.0 == model)
            .map(|t| (t.1, t.2))
    }
}

/// Plan every visible, one-level offscreen view. `faces` is the main view's PVS
/// face mask: stationary world apertures outside it are skipped. Absent PVS
/// data and viewpoints outside the map deliberately fail open. `depth` is the
/// recursion level of the requesting view; a portal view itself plans nothing.
pub(crate) fn plan(
    views: &[ApertureView],
    camera: &Camera3D,
    transforms: &[(usize, Vec3, Quat)],
    faces: Option<&[bool]>,
    aspect: f32,
    target: (u32, u32),
    depth: u32,
) -> Vec<PortalPlan> {
    let mut plans = Vec::new();
    if depth >= MAX_DEPTH {
        return plans;
    }
    let matrix = Mat4::perspective_rh_gl(camera.fovy, aspect, camera.z_near, camera.z_far)
        * Mat4::look_at_rh(camera.position, camera.target, camera.up);
    for (aperture, view) in views.iter().enumerate() {
        if view.model == 0 && faces.is_some_and(|f| !f[view.surface]) {
            continue;
        }
        let Some((origin, rotation)) = transform(view.model, transforms) else {
            continue;
        };
        let center = origin + rotation * view.center;
        let normal = rotation * view.normal;
        if (camera.position - center).dot(normal) <= 0.5 {
            continue;
        }
        if camera.position.distance(center) > PLAN_RANGE {
            continue;
        }
        let frustum = |points: &[Vec4]| {
            !(0..3).any(|axis| {
                points.iter().all(|p| p[axis] < -p.w) || points.iter().all(|p| p[axis] > p.w)
            })
        };
        if !frustum(
            &view
                .local
                .iter()
                .map(|p| matrix * (origin + rotation * *p).extend(1.))
                .collect::<Vec<_>>(),
        ) {
            continue;
        }
        let (eye, direction, up, plane, pvs) = if view.mirror {
            let reflect = |v: Vec3| v - 2. * normal * v.dot(normal);
            (
                center + reflect(camera.position - center),
                reflect(camera.target - camera.position),
                reflect(camera.up),
                normal.extend(-normal.dot(center)),
                center + normal * 2.,
            )
        } else {
            let mapping = frame(view.forward) * (rotation * frame(-view.normal)).inverse();
            (
                view.destination + mapping * (camera.position - center),
                mapping * (camera.target - camera.position),
                mapping * camera.up,
                view.forward.extend(-view.forward.dot(view.destination)),
                view.destination + view.forward,
            )
        };
        plans.push(PortalPlan {
            aperture,
            eye,
            direction,
            up,
            plane,
            pvs,
            mirror: view.mirror,
            target,
        });
    }
    plans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aperture_fixture(mirror: bool) -> Aperture {
        Aperture {
            surface: 0,
            model: 0,
            center: Vec3::ZERO,
            normal: Vec3::Y,
            destination: vec3(0., -500., 0.),
            forward: -Vec3::Y,
            mirror,
            pupil: false,
            cat: false,
            local: vec![
                vec3(-100., 0., -100.),
                vec3(100., 0., -100.),
                vec3(100., 0., 100.),
                vec3(-100., 0., 100.),
            ],
            indices: vec![0, 1, 2, 0, 2, 3],
        }
    }

    fn camera_at(eye: Vec3, target: Vec3) -> Camera3D {
        Camera3D {
            position: eye,
            target,
            up: Vec3::Z,
            fovy: 60_f32.to_radians(),
            z_near: 2.,
            z_far: 30000.,
            ..Default::default()
        }
    }

    #[test]
    fn budget_target_tracks_the_main_aspect() {
        assert_eq!(budget_target(16. / 9.), (320, 180));
        assert_eq!(budget_target(4. / 3.), (320, 240));
        assert_eq!(budget_target(2.), (320, 160));
        // A tall aspect caps at the 256-pixel height budget, kept 4-aligned.
        assert_eq!(budget_target(0.5), (320, 256));
    }

    #[test]
    fn plan_is_strictly_one_level() {
        let apertures = [aperture_fixture(false), aperture_fixture(true)];
        let views: Vec<_> = apertures.iter().map(Aperture::view).collect();
        let camera = camera_at(vec3(0., 300., 0.), Vec3::ZERO);
        let target = budget_target(16. / 9.);
        assert_eq!(plan(&views, &camera, &[], None, 16. / 9., target, 0).len(), 2);
        // A portal view itself never plans another level: recursion depth one
        // and beyond plan nothing, so the aperture set cannot recurse.
        assert!(plan(&views, &camera, &[], None, 16. / 9., target, 1).is_empty());
        assert!(plan(&views, &camera, &[], None, 16. / 9., target, 2).is_empty());
    }

    #[test]
    fn plan_gates_on_frustum_facing_distance_and_pvs() {
        let apertures = [aperture_fixture(false)];
        let views: Vec<_> = apertures.iter().map(Aperture::view).collect();
        let target = budget_target(16. / 9.);
        let aspect = 16. / 9.;
        // Visible baseline.
        let camera = camera_at(vec3(0., 300., 0.), Vec3::ZERO);
        assert_eq!(plan(&views, &camera, &[], None, aspect, target, 0).len(), 1);
        // Frustum: the aperture is behind a camera looking elsewhere.
        let away = camera_at(vec3(0., 300., 0.), vec3(5000., 300., 0.));
        assert!(plan(&views, &away, &[], None, aspect, target, 0).is_empty());
        // Facing: the eye is behind the aperture plane.
        let behind = camera_at(vec3(0., -300., 0.), Vec3::ZERO);
        assert!(plan(&views, &behind, &[], None, aspect, target, 0).is_empty());
        // Distance: beyond PLAN_RANGE the aperture costs nothing.
        let distant = camera_at(Vec3::Y * (PLAN_RANGE + 1.), Vec3::ZERO);
        assert!(plan(&views, &distant, &[], None, aspect, target, 0).is_empty());
        // PVS: a stationary aperture outside the main view's face mask is
        // skipped; absent PVS data fails open.
        let hidden = vec![false];
        assert!(plan(&views, &camera, &[], Some(&hidden), aspect, target, 0).is_empty());
        let shown = vec![true];
        assert_eq!(plan(&views, &camera, &[], Some(&shown), aspect, target, 0).len(), 1);
        // A moving aperture has no reliable leaf membership and ignores the mask.
        let mut moving = aperture_fixture(false);
        moving.model = 1;
        let transforms = [(1, Vec3::ZERO, Quat::IDENTITY)];
        let moving_views = [moving.view()];
        assert_eq!(
            plan(&moving_views, &camera, &transforms, Some(&hidden), aspect, target, 0).len(),
            1
        );
    }

    #[test]
    fn plan_positions_the_remote_view() {
        let apertures = [aperture_fixture(false)];
        let views: Vec<_> = apertures.iter().map(Aperture::view).collect();
        let camera = camera_at(vec3(0., 300., 64.), Vec3::ZERO);
        let target = budget_target(16. / 9.);
        let plans = plan(&views, &camera, &[], None, 16. / 9., target, 0);
        assert_eq!(plans.len(), 1);
        let planned = &plans[0];
        assert_eq!(planned.aperture, 0);
        assert!(!planned.mirror);
        assert_eq!(planned.target, (320, 180));
        // With forward opposite the aperture normal the portal mapping is the
        // identity: the remote eye is the destination plus the local offset.
        assert!(planned.eye.distance(vec3(0., -200., 64.)) < 0.001);
        assert!(planned.direction.distance(vec3(0., -300., -64.)) < 0.001);
        assert_eq!(planned.pvs, apertures[0].destination + apertures[0].forward);
        // A mirror reflects the eye across its plane instead.
        let mirrors = [aperture_fixture(true)];
        let mirror_views: Vec<_> = mirrors.iter().map(Aperture::view).collect();
        let reflected = plan(&mirror_views, &camera, &[], None, 16. / 9., target, 0);
        assert_eq!(reflected.len(), 1);
        assert!(reflected[0].mirror);
        assert!((reflected[0].eye.distance(vec3(0., -300., 64.))).abs() < 0.001);
    }

    #[test]
    fn a_moving_mirror_reflects_the_camera_about_its_transformed_plane() {
        let mut mirror = aperture_fixture(true);
        mirror.model = 1;
        let center = vec3(120., 20., 80.);
        let roll = Quat::from_rotation_z(0.7);
        let normal = roll * mirror.normal;
        let side = roll * Vec3::X;
        let camera = camera_at(center + normal * 200. + side * 30. + Vec3::Z * 40., center);
        let views = [mirror.view()];
        let result = plan(&views, &camera, &[(1, center, roll)], None, 16. / 9.,
            budget_target(16. / 9.), 0);
        let view = &result[0];
        assert!(view.eye.distance(center - normal * 200. + side * 30. + Vec3::Z * 40.) < 0.001);
        assert!((view.direction.dot(normal) - 200.).abs() < 0.001);
        assert!((view.direction.dot(side) + 30.).abs() < 0.001);
        assert!(view.up.distance(Vec3::Z) < 0.001);
        assert!(view.plane.dot(center.extend(1.)).abs() < 0.001);
        assert!(view.pvs.distance(center + normal * 2.) < 0.001);
    }

    #[test]
    fn retail_portal_maps_discover_apertures_and_plan_one_level() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        for name in ["fortress1", "skool2", "hatter1", "keep"] {
            let map = crate::bsp::Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let specs = crate::texture::read_materials(&mut assets)?;
            let apertures = discover(name, &map, &specs)?;
            assert!(
                !apertures.is_empty(),
                "{name}: no camera-portal aperture discovered"
            );
            for aperture in &apertures {
                assert!(!aperture.local.is_empty(), "{name}: empty aperture");
                assert!(!aperture.indices.is_empty(), "{name}: no aperture indices");
                assert!(
                    (aperture.normal.length() - 1.).abs() < 0.001,
                    "{name}: aperture normal is not unit"
                );
            }
            let mirrors = apertures.iter().filter(|a| a.mirror).count();
            match name {
                "fortress1" => {
                    assert_eq!(apertures.len(), 2, "fortress1: aperture count changed");
                    assert_eq!(mirrors, 0, "fortress1: unexpected mirror");
                    assert_eq!(
                        apertures.iter().filter(|a| a.pupil).count(),
                        1,
                        "fortress1: school window pupil missing"
                    );
                    assert!(
                        apertures.iter().any(|a| a.model == 10),
                        "fortress1: moving window aperture missing"
                    );
                }
                "skool2" => {
                    assert_eq!(apertures.len(), 4, "skool2: aperture count changed");
                    assert_eq!(mirrors, 0, "skool2: unexpected mirror");
                    assert!(
                        apertures.iter().all(|a| !a.pupil && !a.cat),
                        "skool2: unexpected pupil or cat"
                    );
                    assert!(
                        apertures.iter().all(|a| a.model == 0),
                        "skool2: unexpected moving aperture"
                    );
                }
                "hatter1" => {
                    assert_eq!(apertures.len(), 1, "hatter1: aperture count changed");
                    assert_eq!(mirrors, 1, "hatter1: mirror missing");
                    assert_eq!(
                        apertures.iter().filter(|a| a.mirror && a.cat).count(),
                        1,
                        "hatter1: cheshire mirror missing"
                    );
                }
                "keep" => {
                    assert_eq!(apertures.len(), 1, "keep: aperture count changed");
                    assert_eq!(mirrors, 1, "keep: mirror missing");
                    assert!(
                        apertures.iter().all(|a| !a.pupil),
                        "keep: unexpected pupil"
                    );
                }
                _ => unreachable!(),
            }
            // Plan the same way the renderers bind: owner origins as model
            // transforms, one eye in front of the first aperture.
            let transforms: Vec<_> = (1..map.models.len())
                .map(|model| {
                    let origin = map
                        .entities
                        .iter()
                        .find(|e| e.get("model").is_some_and(|s| s == &format!("*{model}")))
                        .and_then(|e| e.get("origin"))
                        .and_then(|s| vector(s))
                        .unwrap_or(Vec3::ZERO);
                    (model, origin, Quat::IDENTITY)
                })
                .collect();
            let first = &apertures[0];
            let (origin, _) = transform(first.model, &transforms).unwrap();
            let center = origin + first.center;
            let normal = first.normal;
            let camera = camera_at(
                center + normal * 300.,
                center,
            );
            let up = if normal.dot(Vec3::Z).abs() > 0.95 { Vec3::Y } else { Vec3::Z };
            let camera = Camera3D { up, ..camera };
            let views: Vec<_> = apertures.iter().map(Aperture::view).collect();
            let aspect = 16. / 9.;
            let target = budget_target(aspect);
            let plans = plan(&views, &camera, &transforms, None, aspect, target, 0);
            assert!(
                plans.iter().any(|p| p.aperture == 0),
                "{name}: facing camera plans no view"
            );
            assert!(
                plans.iter().all(|p| p.target == (320, 180)),
                "{name}: planned target is not the Vita budget"
            );
            // The second level is never planned, on any anchored map.
            assert!(
                plan(&views, &camera, &transforms, None, aspect, target, 1).is_empty(),
                "{name}: recursion depth one planned a view"
            );
        }
        Ok(())
    }

    /// DR-18 P0-1 on the stock data. For every aperture of the four portal maps and player
    /// positions 60 to 600 units in front of it, 150 units either side, the planner's PVS
    /// point lands in a valid cluster that sees geometry around the destination. The virtual
    /// eye, which the retained path used before, misses a cluster or picks another one.
    #[test]
    fn retail_portal_pvs_origin_sees_the_remote_room() -> anyhow::Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let specs = crate::texture::read_materials(&mut assets)?;
        for name in ["fortress1", "skool2", "hatter1", "keep"] {
            let map = crate::bsp::Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let apertures = discover(name, &map, &specs)?;
            let transforms: Vec<_> = (1..map.models.len())
                .map(|model| {
                    let origin = map
                        .entities
                        .iter()
                        .find(|e| e.get("model").is_some_and(|s| s == &format!("*{model}")))
                        .and_then(|e| e.get("origin"))
                        .and_then(|s| vector(s))
                        .unwrap_or(Vec3::ZERO);
                    (model, origin, Quat::IDENTITY)
                })
                .collect();
            let views: Vec<_> = apertures.iter().map(Aperture::view).collect();
            let aspect = 16. / 9.;
            let (mut samples, mut eye_misses) = (0, 0);
            for (index, aperture) in apertures.iter().enumerate() {
                let (origin, rotation) = transform(aperture.model, &transforms).unwrap();
                let center = origin + rotation * aperture.center;
                let normal = rotation * aperture.normal;
                let side = normal.cross(Vec3::Z).normalize();
                for distance in [60., 200., 400., 600.] {
                    for lateral in [-150., 0., 150.] {
                        let camera = camera_at(center + normal * distance + side * lateral, center);
                        let plans = plan(&views, &camera, &transforms, None, aspect, budget_target(aspect), 0);
                        let planned = plans
                            .iter()
                            .find(|p| p.aperture == index)
                            .unwrap_or_else(|| panic!("{name}/{}: no plan at {distance} {lateral}", aperture.surface));
                        assert_eq!(planned.mirror, aperture.mirror);
                        let cluster = map.visibility.cluster(planned.pvs, &map.planes);
                        let Some(cluster) = cluster else {
                            panic!("{name}/{}: PVS origin {} has no cluster", aperture.surface, planned.pvs)
                        };
                        // The point is fixed by the aperture, never by the player.
                        let anchor = if aperture.mirror {
                            center + normal * 2.
                        } else {
                            aperture.destination + aperture.forward
                        };
                        assert!(planned.pvs.distance(anchor) < 0.01, "{name}/{}", aperture.surface);
                        let faces = map.visibility.faces(Some(cluster)).expect("stock map has PVS");
                        let seen = faces.iter().filter(|&&v| v).count();
                        assert!(seen > 0, "{name}/{}: cluster {cluster} sees nothing", aperture.surface);
                        assert!(seen < faces.len(), "{name}/{}: cluster {cluster} sees the whole map", aperture.surface);
                        // The destination room is in the set: a visible world face lies near the anchor.
                        let near = faces.iter().enumerate().filter(|(_, v)| **v).any(|(surface, _)| {
                            let (vertices, _) = map.triangulate(&map.surfaces[surface]);
                            !vertices.is_empty()
                                && (vertices.iter().map(|v| v.position).sum::<Vec3>() / vertices.len() as f32)
                                    .distance(anchor) < 512.
                        });
                        assert!(near, "{name}/{}: cluster {cluster} does not see the destination room", aperture.surface);
                        samples += 1;
                        if map.visibility.cluster(planned.eye, &map.planes) != Some(cluster) {
                            eye_misses += 1;
                        }
                    }
                }
                // Retained mirrors draw with U flipped; remote views never flip U.
                assert_eq!(retained_flip_u(aperture.mirror, true), aperture.mirror);
                assert!(!retained_flip_u(aperture.mirror, false));
            }
            assert!(samples == apertures.len() * 12, "{name}: {samples} samples");
            println!("{name}: {samples} samples, virtual eye off the PVS origin cluster in {eye_misses}");
            if matches!(name, "fortress1" | "skool2") {
                assert!(eye_misses > samples / 2, "{name}: virtual-eye PVS was expected to miss ({eye_misses}/{samples})");
            }
            match name {
                "hatter1" | "keep" => assert!(apertures.iter().all(|a| a.mirror), "{name}: mirror expected"),
                _ => assert!(apertures.iter().all(|a| !a.mirror), "{name}: remote view expected"),
            }
            if name == "skool2" {
                // Two skool2 markers carry `roll 180`. Discovery ignores marker roll, as the
                // retail behaviour is not known; a retail picture decides (DR-18 P1-5).
                let rolled = map
                    .entities
                    .iter()
                    .filter(|e| e.get("classname").is_some_and(|s| s == "portal_surface"))
                    .filter(|e| e.get("roll").is_some_and(|r| r.trim() == "180"))
                    .count();
                assert_eq!(rolled, 2, "skool2: rolled marker count changed");
            }
        }
        Ok(())
    }
}
