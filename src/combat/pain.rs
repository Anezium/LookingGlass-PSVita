//! Full-pain flag for an accepted hit, independent of previous hit damage.
use macroquad::prelude::Vec3;

/// Only the decision inputs are retained. The health and recoil changes already
/// happened at contact. For Heart/Spade the impact point feeds their pain noise.
#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingHit {
    damage: f32,
    kind: super::DamageKind,
    at: Option<Vec3>,
}

#[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub(crate) struct Pending(Vec<PendingHit>);

impl Pending {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn push(&mut self, damage: f32, kind: super::DamageKind, at: Option<Vec3>) {
        // The next think drains the window. Every accepted hit keeps its decision,
        // including when the window is saved and restored before that think.
        // Save-file input already has a whole-file byte limit.
        self.0.push(PendingHit { damage, kind, at });
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn valid(&self, alive: bool, noise: bool) -> bool {
        self.is_empty() || (alive && self.0.iter().all(|hit| {
            hit.damage.is_finite() && hit.damage > 0.
                && hit.at.is_some() == noise && hit.at.is_none_or(Vec3::is_finite)
        }))
    }

    pub(crate) fn consume(&mut self, mut decide: impl FnMut(f32, Option<Vec3>) -> bool) -> bool {
        let mut pain = false;
        for hit in self.0.drain(..) {
            pain |= decide(hit.damage, hit.at);
        }
        pain
    }
}

/// Uses a saved actor RNG. Heavy, zero and invalid hits do not draw.
pub(crate) fn roll(seed: &mut u32, damage: f32, threshold: f32) -> bool {
    if !damage.is_finite() || damage <= 0. {
        return false;
    }
    damage >= threshold || {
        *seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        sample((*seed >> 16) & 0x7fff) < damage / threshold
    }
}

fn sample(bits: u32) -> f32 {
    bits as f32 / 32768.
}

pub(crate) fn placement_seed(home: Vec3) -> u32 {
    home.x.to_bits().rotate_left(7)
        ^ home.y.to_bits().rotate_left(16)
        ^ home.z.to_bits().rotate_left(25)
        ^ 0x5041_494e
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_queue_preserves_every_hit_in_order_through_restore() {
        let mut pending = Pending::default();
        for n in 1..=96 {
            pending.push(n as f32, super::super::DamageKind::Other, None);
        }
        let bytes = serde_json::to_vec(&pending).unwrap();
        let mut restored: Pending = serde_json::from_slice(&bytes).unwrap();
        assert!(restored.valid(true, false));
        let mut decisions = Vec::new();
        assert!(restored.consume(|damage, at| {
            assert_eq!(at, None);
            decisions.push(damage as u32);
            damage == 65.
        }));
        assert_eq!(decisions, (1..=96).collect::<Vec<_>>());
        assert!(restored.is_empty());
    }

    #[test]
    fn threshold_is_certain_without_advancing_rng_and_half_threshold_is_probabilistic() {
        let mut seed = 0;
        assert!(roll(&mut seed, 25., 25.));
        assert!(!roll(&mut seed, 0., 25.));
        assert_eq!(seed, 0);
        let count = (0..4096).filter(|_| roll(&mut seed, 12.5, 25.)).count();
        assert!((1900..2200).contains(&count), "{count}");
        assert_eq!(sample(16384), 0.5);
    }
}
