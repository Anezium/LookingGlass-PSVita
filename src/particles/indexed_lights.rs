//! Indexed light bindings for the reviewed map initialization sites only.
//! This is an asset reader, not a script interpreter.
use super::light_style::{End, Style};
use crate::{assets::Assets, bsp::Bsp, entity::Id, event::Runtime, lighting::Light};
use anyhow::Result;
use macroquad::prelude::*;
use std::collections::BTreeMap;

#[derive(Default)]
pub(crate) struct IndexedLights {
    styles: BTreeMap<u8, Style>,
    sources: Vec<Source>,
}
struct Source {
    entity: Id,
    at: Vec3,
    radius: f32,
    style: u8,
    mover: Option<(usize, Vec3)>,
}
impl IndexedLights {
    pub(crate) fn load(a: &mut Assets, map: &Bsp) -> Result<Self> {
        let names = |target: &str| map.entities.iter().any(|e| e.get("targetname").is_some_and(|s| s == target));
        let key = [("cave_light1", "fortress1"), ("fd_dyn1", "fortress2"),
            ("gym_dynamic1", "skool2"), ("theatre_dyn1", "skool1")]
            .into_iter().find(|&(source, _)| names(source));
        let Some((_, map_name)) = key else { return Ok(Self::default()); };
        let path = format!("maps/{map_name}.scr");
        if !a.contains(&path) { return Ok(Self::default()); }
        let bytes = a.read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut out = Self::default();
        for row in text.split(';') {
            let Some((_, suffix)) = row.rsplit_once("setlightstyle(") else { continue; };
            let Some((id, operands)) = suffix.split_once(',') else { continue; };
            let Ok(id) = id.trim().parse::<u8>() else { continue; };
            if id >= 64 { continue; }
            let samples: String = operands.split('"').skip(1).step_by(2).collect();
            if let Some(style) = Style::from_indexed(&samples) { out.styles.insert(id, style); }
        }
        for (index, entity) in map.entities.iter().enumerate() {
            let Some(target) = entity.get("targetname") else { continue; };
            let Some((radius, style, parent)) = reviewed(map_name, target) else { continue; };
            let Some(at) = entity.get("origin").and_then(|v| crate::interaction::vector(v)) else { continue; };
            let mover = parent.as_ref().and_then(|parent| {
                let entity = map.entities.iter().find(|e| e.get("targetname") == Some(parent))?;
                let model = entity.get("model")?.strip_prefix('*')?.parse().ok()?;
                let origin = entity.get("origin").and_then(|v| crate::interaction::vector(v))?;
                Some((model, at - origin))
            });
            if parent.is_some() && mover.is_none() { continue; }
            out.sources.push(Source { entity: Id(index), at, radius, style, mover });
        }
        Ok(out)
    }

    pub(crate) fn append(&self, events: &Runtime, transforms: &[(usize, Vec3, Quat)], time: f32, out: &mut Vec<Light>) {
        for source in &self.sources {
            if !events.enabled(source.entity) { continue; }
            let Some(style) = self.styles.get(&source.style) else { continue; };
            let at = if let Some((model, local)) = source.mover {
                let Some(&(_, at, rotation)) = transforms.iter().find(|t| t.0 == model) else { continue; };
                at + rotation * local
            } else { source.at };
            let rgba = style.rgba(time, End::Wrap);
            let mut light = Light::server_projectile(at, Vec3::ONE, source.radius);
            light.color = rgba.truncate();
            light.radius *= rgba.w;
            out.push(light);
        }
    }
}

fn reviewed(map: &str, name: &str) -> Option<(f32, u8, Option<String>)> {
    let number = |prefix| name.strip_prefix(prefix)?.parse::<u8>().ok();
    match (map, name) {
        ("fortress1", "cave_light1") => Some((200., 1, None)),
        ("fortress2", _) => {
            let n = number("fd_dyn").filter(|n| (1..=11).contains(n))?;
            Some((192., 2 - n % 2, None))
        }
        ("skool1", "fp_light1") => Some((150., 1, None)),
        ("skool1", _) => {
            let n = number("theatre_dyn").filter(|n| (1..=3).contains(n))?;
            Some((300., 1, Some(format!("theatre_pend{n}"))))
        }
        ("skool2", _) => {
            let n = number("gym_dynamic").filter(|n| (1..=3).contains(n))?;
            Some((400., 1, Some(format!("gym_pend{n}"))))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_audited_indexed_targets_are_bound_and_movers_have_distinct_owners() {
        assert_eq!(reviewed("fortress2", "fd_dyn10"), Some((192., 2, None)));
        assert_eq!(reviewed("skool2", "gym_dynamic3"), Some((400., 1, Some("gym_pend3".into()))));
        assert_eq!(reviewed("fortress2", "fd_dyn12"), None);
        assert_eq!(reviewed("skool1", "light"), None);
        let style = Style::from_indexed("RazGzz").unwrap();
        assert_eq!(style.rgba(0.025, End::Wrap), vec4(0.5, 1., 0., 1.));
        assert_eq!(Style::from_indexed("az").unwrap().rgba(0.025, End::Wrap), Vec3::splat(0.5).extend(1.));
    }
}
