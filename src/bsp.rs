use anyhow::{bail, ensure, Context, Result};
use macroquad::prelude::{vec2, vec3, Vec2, Vec3};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct MapVertex {
    pub position: Vec3,
    pub normal: Vec3,
    pub uv: Vec2,
    pub light_uv: Vec2,
    pub color: [u8; 4],
}
#[derive(Debug)]
pub struct Shader {
    pub name: String,
    pub flags: i32,
    pub contents: i32,
}
#[derive(Clone, Copy, Debug)]
pub struct Plane {
    pub normal: Vec3,
    pub distance: f32,
}
#[derive(Debug)]
pub struct MapBrush {
    pub sides: std::ops::Range<usize>,
    pub shader: usize,
}
#[derive(Debug)]
pub struct Surface {
    pub shader: usize,
    pub kind: i32,
    pub first_vertex: usize,
    pub vertex_count: usize,
    pub first_index: usize,
    pub index_count: usize,
    pub lightmap: i32,
    pub patch_width: usize,
    pub patch_height: usize,
}
#[derive(Debug)]
pub struct Model {
    pub min: Vec3,
    pub max: Vec3,
    pub surfaces: std::ops::Range<usize>,
    pub brushes: std::ops::Range<usize>,
}
#[derive(Debug)]
pub struct Fog {
    pub shader: String,
    pub brush: usize,
}
/// Absent worldspawn keys inherit the level's scripted/default values independently.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FarPlane {
    pub distance: Option<f32>,
    pub color: Option<Vec3>,
    pub cull: Option<bool>,
}
/// Retail light grid (BSP lump 16): 8 bytes per cell, cell size 192 x 192 x 320.
/// A length mismatch against the model-0 bounds keeps the grid disabled for the
/// whole map, exactly as the retail loader's warning does.
#[derive(Debug)]
pub struct LightGrid {
    pub origin: Vec3,
    pub bounds: [usize; 3],
    pub cells: Vec<[u8; 8]>,
}
/// Retail sphere light (BSP lump 17, 60-byte record).
#[derive(Clone, Copy, Debug)]
pub struct SphereLight {
    pub origin: Vec3,
    pub color: Vec3,
    pub intensity: f32,
    /// The retail record's home leaf is part of the recovered layout and the
    /// stock census; the sampler gathers lights through the leaf lists instead.
    #[cfg_attr(not(test), allow(dead_code))]
    pub leaf: usize,
    pub needs_trace: bool,
    /// Spot flag (offset 36); non-zero selects the spot branch `0x4a43e0`.
    pub spot: bool,
    /// Spot beam direction in world space (file offset 40, unit length on all
    /// 1,442 stock spots).
    pub spot_dir: Vec3,
    /// Signed spot radius (file offset 52). Non-negative is the cone slope;
    /// negative slides the light up to `|spot_radius|` toward the sample with
    /// slope 1.25 (`0x4a43e0`). The G0.3 note puts this field at offset 40 and
    /// the direction at 44, which is the order the spot branch reads its loaded
    /// record in; the stock files store direction first (40) and radius at 52:
    /// 76 positive slopes in 0.136..=1.25 and 1,366 negative radii.
    pub spot_radius: f32,
    /// Intensity cap; zero means uncapped.
    pub cap: f32,
}
/// Sphere-light lists per leaf (BSP lump 18), one flattened list per leaf in leaf order.
#[derive(Debug, Default)]
pub struct LeafLights {
    /// Length is leaf count plus one; list `l` spans `offsets[l]..offsets[l + 1]`.
    pub offsets: Vec<u32>,
    pub indexes: Vec<u32>,
}
impl LeafLights {
    pub fn list(&self, leaf: usize) -> &[u32] {
        self.offsets
            .get(leaf)
            .zip(self.offsets.get(leaf + 1))
            .map_or(&[], |(a, b)| &self.indexes[*a as usize..*b as usize])
    }
}
/// One BSP tree node for the light-origin leaf walk (lump 9 layout).
#[derive(Clone, Copy, Debug)]
pub struct LightNode {
    pub plane: usize,
    pub children: [i32; 2],
}

#[derive(Debug)]
pub struct Bsp {
    pub visibility: crate::visibility::Visibility,
    pub difficulty: crate::powerups::Difficulty,
    pub models: Vec<Model>,
    pub fogs: Vec<Fog>,
    pub shaders: Vec<Shader>,
    pub vertices: Vec<MapVertex>,
    pub indices: Vec<usize>,
    pub surfaces: Vec<Surface>,
    pub lightmaps: Vec<u8>,
    pub entities: Vec<BTreeMap<String, String>>,
    pub world_surfaces: std::ops::Range<usize>,
    pub planes: Vec<Plane>,
    pub side_planes: Vec<usize>,
    pub side_shaders: Vec<usize>,
    pub brushes: Vec<MapBrush>,
    pub world_brushes: std::ops::Range<usize>,
    pub world_min: Vec3,
    pub world_max: Vec3,
    /// Retail actor lighting data: lump 16 grid, lump 17 sphere lights, lump 18
    /// per-leaf lists, plus the leaf-walk tree and sky-plane mask the samplers need.
    pub light_grid: Option<LightGrid>,
    pub sphere_lights: Vec<SphereLight>,
    pub leaf_lights: LeafLights,
    pub light_nodes: Vec<LightNode>,
    pub leaf_solid: Vec<bool>,
    pub sky_planes: Vec<bool>,
    /// Worldspawn `ambientlight` in byte scale; zero when the key is absent.
    pub ambient_light: Vec3,
    /// Worldspawn sun keys, normalized direction and byte-scale colour.
    pub sun_color: Option<Vec3>,
    pub sun_direction: Option<Vec3>,
}

const _: fn() = || {
    fn check<T: Send + Sync>() {}
    check::<Bsp>();
};

fn i32_at(b: &[u8], o: usize) -> Result<i32> {
    let end = o.checked_add(4).context("Offset overflow")?;
    Ok(i32::from_le_bytes(
        b.get(o..end).context("Truncated BSP field")?.try_into()?,
    ))
}
fn count(b: &[u8], o: usize) -> Result<usize> {
    usize::try_from(i32_at(b, o)?).context("Negative BSP count or offset")
}
fn f32_at(b: &[u8], o: usize) -> Result<f32> {
    let f = f32::from_bits(i32_at(b, o)? as u32);
    ensure!(f.is_finite(), "Non-finite BSP coordinate");
    Ok(f)
}
fn vec_at(b: &[u8], o: usize) -> Result<Vec3> {
    Ok(vec3(f32_at(b, o)?, f32_at(b, o + 4)?, f32_at(b, o + 8)?))
}
/// `collect::<Result<Vec<_>>>()` without its doubling: that adapter hides the length, so the
/// vector grows by reallocation and keeps up to twice its bytes for the level's lifetime.
/// Same items, same first error.
pub(crate) fn collect_exact<T>(items: impl ExactSizeIterator<Item = Result<T>>) -> Result<Vec<T>> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(item?);
    }
    Ok(out)
}
fn records(b: &[u8], stride: usize) -> Result<std::slice::ChunksExact<'_, u8>> {
    ensure!(
        b.len() % stride == 0,
        "Lump length {} is not a multiple of {stride}",
        b.len()
    );
    Ok(b.chunks_exact(stride))
}
fn bounded(first: usize, size: usize, total: usize) -> Result<std::ops::Range<usize>> {
    let end = first.checked_add(size).context("BSP range overflow")?;
    ensure!(end <= total, "BSP range {first}..{end} exceeds {total}");
    Ok(first..end)
}

/// Retail grid geometry (loader `0x493f10`): `origin[i] = size[i] * ceil(mins[i] /
/// size[i])`, `bounds[i] = trunc((size[i] * floor(maxs[i] / size[i]) - origin[i]) /
/// size[i] + 1)`, and the lump must hold exactly `cells * 8` bytes. Anything else
/// leaves the grid null for the whole map, which is the retail warning path.
fn parse_light_grid(lump: &[u8], min: Vec3, max: Vec3) -> Option<LightGrid> {
    const SIZE: [f32; 3] = [192., 192., 320.];
    let mut origin = Vec3::ZERO;
    let mut bounds = [0usize; 3];
    for i in 0..3 {
        origin[i] = SIZE[i] * (min[i] / SIZE[i]).ceil();
        let top = SIZE[i] * (max[i] / SIZE[i]).floor();
        let cells = (top - origin[i]) / SIZE[i] + 1.;
        if !cells.is_finite() || cells < 1. || cells > 4096. {
            return None;
        }
        bounds[i] = cells as usize;
    }
    let cells = bounds[0].checked_mul(bounds[1])?.checked_mul(bounds[2])?;
    if cells.checked_mul(8) != Some(lump.len()) {
        return None;
    }
    Some(LightGrid {
        origin,
        bounds,
        cells: lump.chunks_exact(8).map(|c| c.try_into().unwrap()).collect(),
    })
}
/// Retail sphere lights (lump 17, 60 bytes: origin 0, colour 12, intensity 24,
/// leaf 28, trace 32, spot flag 36, spot direction 40, signed spot radius 52, cap 56) and the per-leaf lists (lump 18, int
/// indexes, one `-1` terminator per leaf). The retail loaders skip a malformed
/// lump and continue; the port keeps the same leniency so synthetic maps parse.
fn parse_sphere_lights(light_lump: &[u8], list_lump: &[u8], leaf_count: usize) -> (Vec<SphereLight>, LeafLights) {
    let mut lights = Vec::new();
    if !light_lump.is_empty() {
        if light_lump.len() % 60 != 0 || light_lump.len() / 60 > 1532 {
            eprintln!("[lg/bsp] WARNING: sphere-light lump length {}", light_lump.len());
            return (lights, LeafLights::default());
        }
        for record in light_lump.chunks_exact(60) {
            let origin = vec_at(record, 0).ok();
            let color = vec_at(record, 12).ok();
            let intensity = f32_at(record, 24).ok();
            let leaf = i32_at(record, 28).ok();
            let needs_trace = i32_at(record, 32).ok();
            let spot = i32_at(record, 36).ok();
            let spot_dir = vec_at(record, 40).ok();
            let spot_radius = f32_at(record, 52).ok();
            let cap = f32_at(record, 56).ok();
            let Some((origin, color, intensity, leaf, spot_dir, spot_radius, cap)) =
                origin.zip(color).zip(intensity).zip(leaf).zip(spot_dir).zip(spot_radius).zip(cap)
                    .map(|((((((o, c), i), l), d), r), cap)| (o, c, i, l, d, r, cap))
            else { break };
            let Some(leaf) = usize::try_from(leaf).ok().filter(|&l| l < leaf_count) else { break };
            lights.push(SphereLight {
                origin,
                color,
                intensity,
                leaf,
                needs_trace: needs_trace.is_some_and(|t| t != 0),
                spot: spot.is_some_and(|s| s != 0),
                spot_dir,
                spot_radius,
                cap,
            });
        }
    }
    let mut lists = LeafLights::default();
    if list_lump.is_empty() && leaf_count == 0 {
        return (lights, lists);
    }
    if list_lump.len() % 4 != 0 {
        eprintln!("[lg/bsp] WARNING: sphere-light list lump length {}", list_lump.len());
        return (lights, lists);
    }
    let words = list_lump.chunks_exact(4).map(|w| i32::from_le_bytes(w.try_into().unwrap()));
    let mut offsets = Vec::with_capacity(leaf_count + 1);
    let mut indexes = Vec::new();
    let mut terminators = 0;
    offsets.push(0);
    for word in words {
        match word {
            -1 => {
                terminators += 1;
                if terminators > leaf_count {
                    break;
                }
                offsets.push(indexes.len() as u32);
            }
            index if usize::try_from(index).is_ok_and(|i| i < lights.len()) => {
                indexes.push(index as u32);
            }
            _ => {
                eprintln!("[lg/bsp] WARNING: sphere-light list index out of range");
                return (lights, LeafLights::default());
            }
        }
    }
    if terminators == leaf_count && offsets.len() == leaf_count + 1 {
        lists.offsets = offsets;
        lists.indexes = indexes;
    } else {
        eprintln!("[lg/bsp] WARNING: sphere-light lists cover {terminators} of {leaf_count} leafs");
    }
    (lights, lists)
}
/// The leaf walk needs the node table and a solid flag per leaf. The port's
/// visibility parser owns its copy; the light samplers keep this one so no
/// runtime borrow crosses the two.
fn parse_light_tree(nodes: &[u8], leaves: &[u8], plane_count: usize) -> Result<(Vec<LightNode>, Vec<bool>)> {
    ensure!(nodes.len() % 36 == 0 && leaves.len() % 48 == 0, "Invalid light tree record size");
    let node_count = nodes.len() / 36;
    let leaf_count = leaves.len() / 48;
    let light_nodes = collect_exact(nodes.chunks_exact(36).map(|n| {
        let plane = count(n, 0)?;
        ensure!(plane < plane_count, "Invalid BSP node plane");
        let children = [i32_at(n, 4)?, i32_at(n, 8)?];
        for &child in &children {
            ensure!(
                if child >= 0 {
                    (child as usize) < node_count
                } else {
                    (-1_i64 - child as i64) < leaf_count as i64
                },
                "Invalid BSP child"
            );
        }
        Ok(LightNode { plane, children })
    }))?;
    let leaf_solid = collect_exact(leaves.chunks_exact(48).map(|l| Ok(i32_at(l, 0)? == -1)))?;
    Ok((light_nodes, leaf_solid))
}
/// A plane is treated as sky when any brush side on it uses a sky-flagged shader
/// (surface flag 4). The retail sun trace checks the hit surface's own flag; the
/// compiled tree carries no surfaces, so the plane mask is the port's proxy.
fn sky_plane_mask(planes: usize, side_planes: &[usize], side_shaders: &[usize], shaders: &[Shader]) -> Vec<bool> {
    let mut sky = vec![false; planes];
    for (plane, shader) in side_planes.iter().zip(side_shaders) {
        if shaders[*shader].flags & 0x4 != 0 {
            sky[*plane] = true;
        }
    }
    sky
}
impl Bsp {
    pub fn world_farplane(&self) -> Result<FarPlane> {
        let Some(world) = self.entities.iter().find(|e| e.get("classname").is_some_and(|s| s == "worldspawn"))
            else { return Ok(FarPlane::default()) };
        let distance = world.get("farplane").map(|s| s.parse::<f32>()).transpose()?;
        ensure!(distance.is_none_or(|v| v.is_finite() && v >= 0.), "Invalid world farplane");
        let color = world.get("farplane_color")
            .map(|s| crate::interaction::vector(s).context("Invalid world farplane color")).transpose()?;
        let cull = world.get("farplane_cull").map(|s| match s.as_str() {
            "1" | "true" => Ok(true),
            "0" | "false" => Ok(false),
            _ => bail!("Invalid world farplane cull"),
        }).transpose()?;
        Ok(FarPlane { distance, color, cull })
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.len() >= 172, "Truncated FAKK BSP header");
        ensure!(&b[..4] == b"FAKK", "Expected an Alice FAKK BSP");
        ensure!(
            i32_at(b, 4)? == 42,
            "Unsupported FAKK BSP version (expected 42)"
        );
        let mut lumps = Vec::new();
        let mut ranges = Vec::new();
        for i in 0..20 {
            let offset = count(b, 12 + i * 8)?;
            let length = count(b, 16 + i * 8)?;
            let range = bounded(offset, length, b.len())?;
            if length > 0 {
                ensure!(offset >= 172, "Lump overlaps header");
                ranges.push(range.clone());
            }
            lumps.push(&b[range]);
        }
        ranges.sort_by_key(|r| r.start);
        ensure!(
            ranges.windows(2).all(|w| w[0].end <= w[1].start),
            "Overlapping BSP lumps"
        );
        let shaders = collect_exact(records(lumps[0], 76)?
            .map(|s| {
                let n = s[..64].iter().position(|&b| b == 0).unwrap_or(64);
                Ok(Shader {
                    name: std::str::from_utf8(&s[..n])?.to_owned(),
                    flags: i32_at(s, 64)?,
                    contents: i32_at(s, 68)?,
                })
            }))?;
        let vertices = collect_exact(records(lumps[4], 44)?
            .map(|s| {
                Ok(MapVertex {
                    position: vec_at(s, 0)?,
                    normal: vec_at(s, 28)?.normalize_or_zero(),
                    uv: vec2(f32_at(s, 12)?, f32_at(s, 16)?),
                    light_uv: vec2(f32_at(s, 20)?, f32_at(s, 24)?),
                    color: s[40..44].try_into()?,
                })
            }))?;
        let indices = collect_exact(records(lumps[5], 4)?
            .map(|s| count(s, 0)))?;
        ensure!(
            lumps[2].len() % (128 * 128 * 3) == 0,
            "Invalid lightmap lump"
        );
        let lightmap_count = lumps[2].len() / (128 * 128 * 3);
        let surfaces = collect_exact(records(lumps[3], 108)?
            .map(|s| {
                let surface = Surface {
                    shader: count(s, 0)?,
                    kind: i32_at(s, 8)?,
                    first_vertex: count(s, 12)?,
                    vertex_count: count(s, 16)?,
                    first_index: count(s, 20)?,
                    index_count: count(s, 24)?,
                    lightmap: i32_at(s, 28)?,
                    patch_width: count(s, 96)?,
                    patch_height: count(s, 100)?,
                };
                ensure!(surface.shader < shaders.len(), "Invalid shader index");
                ensure!(
                    surface.vertex_count < 60000 && surface.index_count < 180000,
                    "Surface exceeds viewer mesh capacity"
                );
                bounded(surface.first_vertex, surface.vertex_count, vertices.len())?;
                let ir = bounded(surface.first_index, surface.index_count, indices.len())?;
                ensure!(
                    indices[ir].iter().all(|&i| i < surface.vertex_count),
                    "Invalid surface-relative vertex index"
                );
                ensure!(
                    surface.lightmap < 0 || (surface.lightmap as usize) < lightmap_count,
                    "Invalid lightmap index"
                );
                if surface.kind == 2 {
                    ensure!(
                        surface.patch_width >= 3
                            && surface.patch_height >= 3
                            && surface.patch_width <= 65
                            && surface.patch_height <= 65
                            && surface.patch_width % 2 == 1
                            && surface.patch_height % 2 == 1,
                        "Invalid quadratic patch dimensions"
                    );
                    ensure!(
                        surface.patch_width * surface.patch_height == surface.vertex_count,
                        "Patch control point count mismatch"
                    );
                } else if surface.kind == 1 || surface.kind == 3 {
                    ensure!(surface.index_count % 3 == 0, "Incomplete surface triangle");
                }
                Ok(surface)
            }))?;
        let planes = collect_exact(records(lumps[1], 16)?
            .map(|s| {
                let normal = vec_at(s, 0)?;
                let distance = f32_at(s, 12)?;
                let length = normal.length();
                ensure!((length - 1.).abs() < 0.02, "Invalid collision plane normal");
                Ok(Plane {
                    normal: normal / length,
                    distance: distance / length,
                })
            }))?;
        let sides = records(lumps[10], 8)?;
        let mut side_planes = Vec::with_capacity(sides.len());
        let mut side_shaders = Vec::with_capacity(sides.len());
        for side in sides {
            let plane = count(side, 0)?;
            let shader = count(side, 4)?;
            ensure!(plane < planes.len(), "Invalid brush side plane");
            ensure!(shader < shaders.len(), "Invalid brush side material");
            side_planes.push(plane);
            side_shaders.push(shader);
        }
        let brushes = collect_exact(records(lumps[11], 12)?
            .map(|s| {
                let shader = count(s, 8)?;
                ensure!(shader < shaders.len(), "Invalid brush material");
                let sides = bounded(count(s, 0)?, count(s, 4)?, side_planes.len())?;
                ensure!(
                    sides.len() >= 4 && sides.len() <= 256,
                    "Invalid convex brush side count"
                );
                Ok(MapBrush { sides, shader })
            }))?;
        let models = collect_exact(records(lumps[13], 40)?
            .map(|m| {
                let min = vec_at(m, 0)?;
                let max = vec_at(m, 12)?;
                ensure!(min.cmple(max).all(), "Inverted model bounds");
                Ok(Model {
                    min,
                    max,
                    surfaces: bounded(count(m, 24)?, count(m, 28)?, surfaces.len())?,
                    brushes: bounded(count(m, 32)?, count(m, 36)?, brushes.len())?,
                })
            }))?;
        let world = models.first().context("Missing world model")?;
        let world_surfaces = world.surfaces.clone();
        let world_brushes = world.brushes.clone();
        let world_min = world.min;
        let world_max = world.max;
        let fogs = collect_exact(records(lumps[12], 72)?
            .map(|f| {
                let end = f[..64].iter().position(|&v| v == 0).unwrap_or(64);
                let brush = count(f, 64)?;
                ensure!(brush < brushes.len(), "Invalid fog brush");
                let side = i32_at(f, 68)?;
                ensure!(
                    side == -1 || (side >= 0 && (side as usize) < brushes[brush].sides.len()),
                    "Invalid fog side"
                );
                Ok(Fog {
                    shader: std::str::from_utf8(&f[..end])?.to_ascii_lowercase(),
                    brush,
                })
            }))?;
        let entity_text = std::str::from_utf8(lumps[14])?.trim_end_matches('\0');
        let entity_start = std::time::Instant::now();
        let entities = parse_entities(entity_text)?;
        eprintln!("[lg/startup] bsp_entities done entries={} elapsed_ms={:.3}", entities.len(), entity_start.elapsed().as_secs_f64()*1000.);
        let visibility = crate::visibility::Visibility::parse(
            lumps[9],
            lumps[8],
            lumps[7],
            lumps[15],
            planes.len(),
            surfaces.len(),
        )?;
        // Retail actor lighting (DR-08): lump 16 grid, lumps 17 and 18 sphere lights.
        let light_grid = parse_light_grid(lumps[16], world_min, world_max);
        let leaf_count = lumps[8].len() / 48;
        let (sphere_lights, leaf_lights) = parse_sphere_lights(lumps[17], lumps[18], leaf_count);
        let (light_nodes, leaf_solid) = parse_light_tree(lumps[9], lumps[8], planes.len())?;
        let sky_planes = sky_plane_mask(planes.len(), &side_planes, &side_shaders, &shaders);
        let worldspawn = entities.iter().find(|e| e.get("classname").is_some_and(|c| c == "worldspawn"));
        let ambient_light = worldspawn
            .and_then(|e| e.get("ambientlight"))
            .and_then(|s| match crate::interaction::vector(s) {
                Some(v) if v.cmpge(Vec3::ZERO).all() && v.cmple(Vec3::splat(255.)).all() => Some(v),
                _ => {
                    eprintln!("[lg/bsp] WARNING: ignoring invalid worldspawn ambientlight {s:?}");
                    None
                }
            })
            .unwrap_or(Vec3::ZERO);
        let (sun_color, sun_direction) = match worldspawn {
            Some(e) => (
                e.get("suncolor").and_then(|s| match crate::interaction::vector(s) {
                    Some(c) if c.cmpge(Vec3::ZERO).all() && c.cmple(Vec3::splat(255.)).all() => Some(c),
                    _ => {
                        eprintln!("[lg/bsp] WARNING: ignoring invalid worldspawn suncolor {s:?}");
                        None
                    }
                }),
                e.get("sundirection").and_then(|s| match crate::interaction::vector(s) {
                    Some(d) => {
                        let d = d.normalize_or_zero();
                        (d != Vec3::ZERO).then_some(d)
                    }
                    None => {
                        eprintln!("[lg/bsp] WARNING: ignoring invalid worldspawn sundirection {s:?}");
                        None
                    }
                }),
            ),
            None => (None, None),
        };
        Ok(Self {
            visibility,
            difficulty: Default::default(),
            models,
            fogs,
            shaders,
            vertices,
            indices,
            surfaces,
            lightmaps: lumps[2].to_vec(),
            entities,
            world_surfaces,
            planes,
            side_planes,
            side_shaders,
            brushes,
            world_brushes,
            world_min,
            world_max,
            light_grid,
            sphere_lights,
            leaf_lights,
            light_nodes,
            leaf_solid,
            sky_planes,
            ambient_light,
            sun_color,
            sun_direction,
        })
    }

    /// Compatibility coordinates for consumers of the original port's entry API.
    pub fn spawn(&self) -> (Vec3, f32) {
        let (feet, yaw) = self.spawn_feet();
        (feet.legacy_entry(), yaw)
    }

    pub(crate) fn spawn_feet(&self) -> (crate::movement::SpawnFeet, f32) {
        use crate::movement::SpawnFeet;

        let entity = self
            .entities
            .iter()
            .filter(|e| e.get("classname").is_some_and(|c| c == "info_player_start"))
            .min_by_key(|e| e.get("targetname").map(String::as_str).unwrap_or(""));
        if let Some(e) = entity {
            if let Some(origin) = e.get("origin") {
                let c = origin
                    .split_whitespace()
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect::<Vec<_>>();
                if c.len() == 3 && c.iter().all(|v| v.is_finite()) {
                    let yaw = e
                        .get("angle")
                        .and_then(|s| s.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                        .unwrap_or(0.)
                        .to_radians();
                    return (SpawnFeet(vec3(c[0], c[1], c[2])), yaw);
                }
            }
        }
        (
            SpawnFeet(self.vertices
                .first()
                .map(|v| v.position + vec3(0., 0., 16.))
                .unwrap_or(-Vec3::Z * crate::movement::EYE_HEIGHT)),
            0.,
        )
    }

    /// Convert quadratic control grids to explicit triangles; ordinary faces use relative indices.
    pub fn triangulate(&self, surface: &Surface) -> (Vec<MapVertex>, Vec<u16>) {
        let verts =
            &self.vertices[surface.first_vertex..surface.first_vertex + surface.vertex_count];
        if surface.kind != 2 {
            return (
                verts.to_vec(),
                self.indices[surface.first_index..surface.first_index + surface.index_count]
                    .iter()
                    .map(|&i| i as u16)
                    .collect(),
            );
        }
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        for py in (0..surface.patch_height - 2).step_by(2) {
            for px in (0..surface.patch_width - 2).step_by(2) {
                let base = vertices.len() as u16;
                for y in 0..=PATCH_STEPS {
                    for x in 0..=PATCH_STEPS {
                        let bu = bernstein(x as f32 / PATCH_STEPS as f32);
                        let bv = bernstein(y as f32 / PATCH_STEPS as f32);
                        let mut v = MapVertex {
                            position: Vec3::ZERO,
                            normal: Vec3::ZERO,
                            uv: Vec2::ZERO,
                            light_uv: Vec2::ZERO,
                            color: [255; 4],
                        };
                        let mut color = [0.; 4];
                        for j in 0..3 {
                            for i in 0..3 {
                                let c = &verts[(py + j) * surface.patch_width + px + i];
                                let w = bu[i] * bv[j];
                                v.position += c.position * w;
                                v.normal += c.normal * w;
                                v.uv += c.uv * w;
                                v.light_uv += c.light_uv * w;
                                for (k, value) in color.iter_mut().enumerate() {
                                    *value += c.color[k] as f32 * w;
                                }
                            }
                        }
                        v.color = color.map(|c| c.clamp(0., 255.) as u8);
                        v.normal = v.normal.normalize_or_zero();
                        vertices.push(v);
                    }
                }
                for y in 0..PATCH_STEPS {
                    for x in 0..PATCH_STEPS {
                        let a = base + (y * (PATCH_STEPS + 1) + x) as u16;
                        let c = a + (PATCH_STEPS + 1) as u16;
                        indices.extend_from_slice(&[a, c, a + 1, a + 1, c, c + 1]);
                    }
                }
            }
        }
        (vertices, indices)
    }

    /// Collision only needs the positions and indices of the tessellated patch.
    /// Keep the control point accumulation and triangle order identical to `triangulate`.
    pub(crate) fn patch_positions(&self, surface: &Surface) -> (Vec<Vec3>, Vec<u16>) {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        self.patch_positions_into(surface, &mut vertices, &mut indices);
        (vertices, indices)
    }

    pub(crate) fn patch_positions_into(&self, surface: &Surface, vertices: &mut Vec<Vec3>, indices: &mut Vec<u16>) {
        debug_assert!(surface.kind == 2 && surface.patch_width >= 3 && surface.patch_height >= 3);
        let verts =
            &self.vertices[surface.first_vertex..surface.first_vertex + surface.vertex_count];
        let cells = ((surface.patch_height - 1) / 2) * ((surface.patch_width - 1) / 2);
        vertices.clear();
        indices.clear();
        vertices.reserve_exact(cells * (PATCH_STEPS + 1) * (PATCH_STEPS + 1));
        indices.reserve_exact(cells * PATCH_STEPS * PATCH_STEPS * 6);
        for py in (0..surface.patch_height - 2).step_by(2) {
            for px in (0..surface.patch_width - 2).step_by(2) {
                let base = vertices.len() as u16;
                for y in 0..=PATCH_STEPS {
                    for x in 0..=PATCH_STEPS {
                        let bu = bernstein(x as f32 / PATCH_STEPS as f32);
                        let bv = bernstein(y as f32 / PATCH_STEPS as f32);
                        let mut position = Vec3::ZERO;
                        for j in 0..3 {
                            for i in 0..3 {
                                let c = &verts[(py + j) * surface.patch_width + px + i];
                                position += c.position * (bu[i] * bv[j]);
                            }
                        }
                        vertices.push(position);
                    }
                }
                for y in 0..PATCH_STEPS {
                    for x in 0..PATCH_STEPS {
                        let a = base + (y * (PATCH_STEPS + 1) + x) as u16;
                        let c = a + (PATCH_STEPS + 1) as u16;
                        indices.extend_from_slice(&[a, c, a + 1, a + 1, c, c + 1]);
                    }
                }
            }
        }
    }
}

const PATCH_STEPS: usize = 4;

fn bernstein(t: f32) -> [f32; 3] {
    [(1. - t) * (1. - t), 2. * t * (1. - t), t * t]
}

/// Small lexer shared by entity and material files. Handles comments and quoted values.
pub fn tokens(s: &str) -> Result<Vec<String>> {
    let mut chars = s.chars().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        if c.is_whitespace() || c == '\0' {
            continue;
        }
        if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
            continue;
        }
        if c == '{' || c == '}' {
            out.push(c.to_string());
            continue;
        }
        if c == '"' {
            let mut token = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '"' {
                    closed = true;
                    break;
                }
                if c == '\\' && chars.peek() == Some(&'"') {
                    chars.next();
                    token.push('"');
                } else {
                    token.push(c);
                }
            }
            ensure!(closed, "Unterminated quoted string");
            out.push(token);
        } else {
            let mut token = c.to_string();
            while chars
                .peek()
                .is_some_and(|c| !c.is_whitespace() && *c != '{' && *c != '}')
            {
                token.push(chars.next().unwrap());
            }
            out.push(token);
        }
    }
    Ok(out)
}

fn parse_entities(s: &str) -> Result<Vec<BTreeMap<String, String>>> {
    let t = tokens(s)?;
    let mut i = 0;
    let mut out = Vec::new();
    while i < t.len() {
        ensure!(t[i] == "{", "Expected entity opening brace");
        i += 1;
        let mut entity = BTreeMap::new();
        loop {
            let key = t.get(i).context("Unclosed entity")?;
            if key == "}" {
                i += 1;
                break;
            }
            if key == "{" {
                bail!("Unexpected nested entity");
            }
            let value = t.get(i + 1).context("Missing entity value")?;
            ensure!(value != "}" && value != "{", "Missing entity value");
            entity.insert(key.to_owned(), value.to_owned());
            i += 2;
        }
        out.push(entity);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn empty_map() -> Vec<u8> {
        let mut b = vec![0u8; 212];
        b[..4].copy_from_slice(b"FAKK");
        b[4..8].copy_from_slice(&42i32.to_le_bytes());
        b[12 + 13 * 8..16 + 13 * 8].copy_from_slice(&172i32.to_le_bytes());
        b[16 + 13 * 8..20 + 13 * 8].copy_from_slice(&40i32.to_le_bytes());
        b
    }
    #[test]
    fn collect_exact_reserves_the_length_and_stops_at_the_first_error() {
        let items = (0..1000_u32).map(|i| Ok::<_, anyhow::Error>(i * 3));
        let v = collect_exact(items).unwrap();
        assert_eq!((v.len(), v.capacity()), (1000, 1000));
        assert!(v.iter().enumerate().all(|(i, &x)| x == i as u32 * 3));
        let seen = std::cell::Cell::new(0);
        let failing = (0..10_u32).map(|i| { seen.set(i); if i >= 4 { anyhow::bail!("bad {i}") } Ok(i) });
        assert_eq!(collect_exact(failing).unwrap_err().to_string(), "bad 4");
        assert_eq!(seen.get(), 4, "nothing after the first error is evaluated");
        assert_eq!(collect_exact(std::iter::empty::<Result<u8>>()).unwrap().capacity(), 0);
    }
    #[test]
    fn valid_empty_map() {
        assert!(Bsp::parse(&empty_map()).is_ok());
    }
    #[test]
    fn parses_side_shader_even_when_two_sides_share_a_plane() {
        let mut b = empty_map();
        let mut add = |lump: usize, bytes: &[u8]| {
            let at = 12 + lump * 8;
            let start = b.len();
            b[at..at + 4].copy_from_slice(&(start as i32).to_le_bytes());
            b[at + 4..at + 8].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
            b.extend_from_slice(bytes);
            start
        };
        add(0, &[0; 152]);
        let mut plane = [0; 16];
        plane[8..12].copy_from_slice(&1f32.to_le_bytes());
        add(1, &plane);
        let mut sides = [0; 16];
        sides[12..16].copy_from_slice(&1i32.to_le_bytes());
        let start = add(10, &sides);
        let bsp = Bsp::parse(&b).unwrap();
        assert_eq!(bsp.side_planes, [0, 0]);
        assert_eq!(bsp.side_shaders, [0, 1]);
        b[start + 12..start + 16].copy_from_slice(&2i32.to_le_bytes());
        assert!(Bsp::parse(&b).unwrap_err().to_string().contains("side material"));
    }

    #[test]
    fn stock_worldspawn_farplanes() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        for (name, distance, color) in [
            ("centipede1", Some(2500.), vec3(0., 0.082353, 0.168627)),
            ("utemple", Some(1500.), vec3(0., 0.2, 0.25)),
            ("hedge2", None, Vec3::splat(0.2)),
            ("hedge3", None, Vec3::splat(0.2)),
        ] {
            let mut map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let mut expected = FarPlane { distance, color: Some(color), cull: None };
            assert_eq!(map.world_farplane()?, expected, "{name}");
            for (value, flag) in [("0", false), ("1", true)] {
                map.entities[0].insert("farplane_cull".into(), value.into());
                expected.cull = Some(flag);
                assert_eq!(map.world_farplane()?, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn validates_inline_models_and_fog_brush_references() {
        let mut b = empty_map();
        b.extend_from_slice(&[0; 40]);
        b[16 + 13 * 8..20 + 13 * 8].copy_from_slice(&80i32.to_le_bytes());
        assert!(Bsp::parse(&b).is_ok());
        b[212 + 28..212 + 32].copy_from_slice(&1i32.to_le_bytes());
        assert!(Bsp::parse(&b).is_err());
        let mut b = empty_map();
        b[12 + 12 * 8..16 + 12 * 8].copy_from_slice(&212i32.to_le_bytes());
        b[16 + 12 * 8..20 + 12 * 8].copy_from_slice(&72i32.to_le_bytes());
        b.extend_from_slice(&[0; 72]);
        assert!(Bsp::parse(&b).is_err());
    }
    #[test]
    fn rejects_truncated_bad_version_negative_and_out_of_bounds() {
        for n in 0..172 {
            assert!(Bsp::parse(&vec![0; n]).is_err());
        }
        let mut b = empty_map();
        b[4] = 41;
        assert!(Bsp::parse(&b).is_err());
        b[4] = 42;
        b[12..16].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(Bsp::parse(&b).is_err());
        b[12..16].copy_from_slice(&10000i32.to_le_bytes());
        assert!(Bsp::parse(&b).is_err());
    }
    #[test]
    fn entity_lexer_handles_comments_quotes_and_rejects_incomplete() {
        let e =
            parse_entities("// test\n{\"origin\" \"1 2 3\" \"classname\" \"info_player_start\"}")
                .unwrap();
        assert_eq!(e[0]["origin"], "1 2 3");
        assert!(parse_entities("{ \"key\" }").is_err());
        assert!(tokens("\"unfinished").is_err());
    }
    #[test]
    fn quadratic_basis_partitions_unity() {
        for t in [0., 0.25, 0.5, 0.75, 1.] {
            assert!((bernstein(t).iter().sum::<f32>() - 1.).abs() < 1e-6);
        }
    }

    fn add_lump(b: &mut Vec<u8>, lump: usize, bytes: &[u8]) {
        let at = 12 + lump * 8;
        let start = b.len();
        b[at..at + 4].copy_from_slice(&(start as i32).to_le_bytes());
        b[at + 4..at + 8].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
        b.extend_from_slice(bytes);
    }
    #[test]
    fn actor_light_lumps_parse_leniently_on_synthetic_maps() {
        // An empty map has no leafs, so all actor-light structures stay empty.
        let bsp = Bsp::parse(&empty_map()).unwrap();
        assert!(bsp.light_grid.is_none());
        assert!(bsp.sphere_lights.is_empty() && bsp.leaf_lights.offsets.is_empty());
        assert!(bsp.light_nodes.is_empty() && bsp.leaf_solid.is_empty());
        assert_eq!(bsp.ambient_light, Vec3::ZERO);
        assert!(bsp.sun_color.is_none() && bsp.sun_direction.is_none());
        // A malformed sphere-light lump is skipped with a warning, never a panic.
        let mut b = empty_map();
        add_lump(&mut b, 17, &[0; 61]);
        assert!(Bsp::parse(&b).unwrap().sphere_lights.is_empty());
        // A matching grid installs with the retail origin and cell index math.
        let mut b = empty_map();
        add_lump(&mut b, 16, &[8; 8]);
        let bsp = Bsp::parse(&b).unwrap();
        let grid = bsp.light_grid.expect("1x1x1 grid");
        assert_eq!((grid.bounds.as_slice(), grid.cells.len()), ([1, 1, 1].as_ref(), 1));
        assert_eq!(grid.origin, Vec3::ZERO);
    }
    /// Retail loader invariants for lumps 16, 17 and 18 on every stock BSP:
    /// the grid byte count is exact, sphere-light records are whole, and each
    /// leaf owns exactly one list terminator. Expected counts come from the
    /// G02-R0 stock census: 10,184 lights, 1,442 spots, 74 traced, 2,459 capped.
    #[test]
    fn retail_actor_light_lumps_parse_on_all_stock_maps() -> Result<()> {
        let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
        let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
        let expected: &[(&str, usize, [usize; 3])] = &[
            ("centipede1", 104, [25, 56, 13]), ("centipede2", 255, [42, 33, 13]),
            ("facade", 300, [40, 41, 36]), ("fortress1", 269, [75, 54, 13]),
            ("fortress2", 290, [46, 49, 11]), ("funhouse", 361, [39, 47, 10]),
            ("garden1", 111, [46, 48, 18]), ("garden2", 487, [41, 47, 20]),
            ("garden3", 123, [42, 30, 24]), ("garden4", 135, [50, 53, 22]),
            ("grounds1", 259, [62, 54, 15]), ("grounds2", 202, [75, 71, 16]),
            ("gvillage", 176, [16, 22, 9]), ("hatter1", 386, [42, 33, 6]),
            ("hatter2", 119, [49, 29, 6]), ("hedge1", 322, [31, 37, 7]),
            ("hedge2", 331, [25, 50, 9]), ("hedge3", 637, [50, 72, 11]),
            ("jlair1", 377, [45, 73, 19]), ("jlair2", 23, [32, 19, 8]),
            ("keep", 252, [46, 50, 18]), ("pandemonium", 307, [18, 33, 14]),
            ("potears1", 183, [42, 51, 19]), ("potears2", 37, [50, 30, 15]),
            ("potears3", 15, [21, 16, 6]), ("qlair", 33, [25, 43, 16]),
            ("rchess1", 715, [45, 29, 10]), ("skool1", 356, [31, 26, 11]),
            ("skool2", 245, [32, 19, 10]), ("tower1", 218, [14, 34, 11]),
            ("tower2", 319, [26, 16, 14]), ("tower3", 341, [15, 15, 10]),
            ("utemple", 125, [25, 61, 9]), ("wchess1", 927, [41, 25, 9]),
            ("wchess2", 439, [24, 46, 13]), ("wforest", 405, [55, 43, 12]),
        ];
        let (mut lights, mut spots, mut traced, mut capped) = (0, 0, 0, 0);
        let (mut sliding, mut sloped) = (0, 0);
        for (name, count, bounds) in expected {
            let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
            let grid = map.light_grid.as_ref().unwrap_or_else(|| panic!("{name} has no light grid"));
            assert_eq!(grid.bounds.as_slice(), bounds.as_ref(), "{name} grid bounds");
            assert_eq!(map.sphere_lights.len(), *count, "{name} sphere lights");
            let leaves = map.leaf_solid.len();
            assert_eq!(map.leaf_lights.offsets.len(), leaves + 1, "{name} leaf lists");
            assert!(map.sphere_lights.iter().all(|l| l.leaf < leaves), "{name} light leaf");
            for light in &map.sphere_lights {
                spots += usize::from(light.spot);
                traced += usize::from(light.needs_trace);
                capped += usize::from(light.cap != 0.);
                if light.spot {
                    assert!(light.spot_dir.is_finite() && light.spot_radius.is_finite(),
                        "{name} spot parameters");
                    let len = light.spot_dir.length();
                    assert!((len - 1.).abs() < 1e-3, "{name} spot direction length {len}");
                    if light.spot_radius < 0. {
                        sliding += 1;
                    } else {
                        assert!((0.13..=1.25).contains(&light.spot_radius), "{name} spot slope");
                        sloped += 1;
                    }
                }
            }
            lights += map.sphere_lights.len();
            match *name {
                "centipede1" => assert_eq!(grid.origin, vec3(-1920., -2496., -1600.)),
                "wchess1" => {
                    assert_eq!(map.ambient_light, vec3(6., 6., 6.));
                    assert_eq!(map.sun_color, Some(vec3(223., 223., 223.)));
                    let dir = map.sun_direction.expect("wchess1 sun");
                    assert!((dir - vec3(-60., 200., 0.).normalize()).length() < 1e-5);
                }
                "grounds2" => assert_eq!(map.ambient_light, vec3(32., 8., 8.)),
                "hatter2" => assert!(map.sun_color.is_none() && map.ambient_light == Vec3::ZERO),
                _ => {}
            }
        }
        assert_eq!((lights, spots, traced, capped), (10_184, 1_442, 74, 2_459));
        assert_eq!((sliding, sloped), (1_366, 76), "signed spot radius census");
        Ok(())
    }
}
