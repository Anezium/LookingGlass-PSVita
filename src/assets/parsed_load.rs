//! Weak CPU-model reuse within one synchronous art or NPC installation.
//! Cache entries never extend the lifetime of a parsed model or retain PK3 data.
use super::{normalize, Assets};
use crate::{skeletal::{Animation, Definition, Skeleton}, tan};
use anyhow::Result;
use std::{collections::{BTreeMap, BTreeSet}, ops::Deref, sync::{Arc, Weak}};

pub(crate) enum Parsed<T> {
    Owned(T),
    Shared(Arc<T>),
}
impl<T> Deref for Parsed<T> {
    type Target = T;
    fn deref(&self) -> &T {
        match self { Self::Owned(value) => value, Self::Shared(value) => value }
    }
}

pub(super) struct Cache<K, T> {
    slots: BTreeMap<K, Weak<T>>,
    pub(super) hits: u32,
}
impl<K, T> Default for Cache<K, T> {
    fn default() -> Self {
        Self { slots: BTreeMap::new(), hits: 0 }
    }
}
impl<K: Ord, T> Cache<K, T> {
    fn get(&mut self, key: &K) -> Option<Parsed<T>> {
        let value = self.slots.get(key)?.upgrade()?;
        self.hits += 1;
        Some(Parsed::Shared(value))
    }
    fn remember(&mut self, key: K, value: T) -> Parsed<T> {
        // Bound key/control-block overhead even when a load meets many one-off clips.
        const LIMIT: usize = 512;
        if self.slots.len() >= LIMIT {
            self.slots.retain(|_, entry| entry.strong_count() != 0);
            if self.slots.len() >= LIMIT { return Parsed::Owned(value); }
        }
        let value = Arc::new(value);
        self.slots.insert(key, Arc::downgrade(&value));
        Parsed::Shared(value)
    }
}

type Clip = (Animation, BTreeSet<usize>);
#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ClipKey {
    path: String,
    bones: usize,
    tags: [u64; 4],
}
impl ClipKey {
    fn new(path: &str, tags: &[bool]) -> Option<Self> {
        if tags.len() > 256 { return None; }
        let mut bits = [0; 4];
        for (i, &tag) in tags.iter().enumerate() {
            if tag { bits[i / 64] |= 1 << (i % 64); }
        }
        Some(Self { path: normalize(path), bones: tags.len(), tags: bits })
    }
}

#[derive(Default)]
pub(crate) struct ParsedLoad {
    pub(super) definition: Cache<String, Definition>,
    pub(super) skeleton: Cache<(String, bool), Skeleton>,
    pub(super) animation: Cache<ClipKey, Clip>,
    pub(super) tan: Cache<String, tan::Model>,
}
impl Assets {
    fn load_parsed<K: Ord, T>(
        &mut self,
        key: impl FnOnce() -> Option<K>,
        cache: impl Fn(&mut ParsedLoad) -> &mut Cache<K, T>,
        load: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<Parsed<T>> {
        let Some(key) = self.parsed_load.as_ref().and_then(|_| key()) else {
            return load(self).map(Parsed::Owned);
        };
        if let Some(hit) = cache(self.parsed_load.as_mut().unwrap()).get(&key) { return Ok(hit); }
        let data = load(self)?;
        Ok(cache(self.parsed_load.as_mut().unwrap()).remember(key, data))
    }

    pub(crate) fn parsed_definition(&mut self, path: &str) -> Result<Parsed<Definition>> {
        self.load_parsed(|| Some(normalize(path)), |c| &mut c.definition, |a| Definition::load(a, path))
    }

    pub(crate) fn parsed_skeleton(&mut self, path: &str, gpu_ant: bool) -> Result<Parsed<Skeleton>> {
        self.load_parsed(|| Some((normalize(path), gpu_ant)), |c| &mut c.skeleton, |a| {
            let skeleton = Skeleton::parse(&a.read(path)?)?;
            #[cfg(feature = "vita_renderer")]
            let skeleton = {
                let mut skeleton = skeleton;
                if gpu_ant {
                    for surface in &mut skeleton.surfaces { surface.mark_gpu_ant(); }
                }
                skeleton
            };
            Ok(skeleton)
        })
    }

    pub(crate) fn parsed_animation(&mut self, path: &str, tags: &[bool]) -> Result<Parsed<Clip>> {
        self.load_parsed(|| ClipKey::new(path, tags), |c| &mut c.animation,
                         |a| Animation::parse_tags(&a.read(path)?, tags))
    }

    pub(crate) fn parsed_tan(&mut self, path: &str) -> Result<Parsed<tan::Model>> {
        self.load_parsed(|| Some(normalize(path)), |c| &mut c.tan,
                         |a| tan::Model::parse(&a.read(path)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weak_cache_only_reuses_live_payloads() {
        let mut cache = Cache::default();
        let value = cache.remember("model", vec![7]);
        let hit = cache.get(&"model").unwrap();
        assert_eq!(value.as_ptr(), hit.as_ptr());
        drop((value, hit));
        assert!(cache.get(&"model").is_none());
        let replacement = cache.remember("model", vec![8]);
        drop(cache);
        assert_eq!(replacement.as_slice(), &[8]);
    }

    #[test]
    fn clip_key_respects_archive_path_and_repair_policy() {
        let a = ClipKey::new("Models\\Actor.SKA", &[true, false]);
        assert!(a == ClipKey::new("models/actor.ska", &[true, false]));
        assert!(a != ClipKey::new("models/actor.ska", &[false, true]));
        assert!(a != ClipKey::new("models/actor.ska", &[true]));
    }
}
