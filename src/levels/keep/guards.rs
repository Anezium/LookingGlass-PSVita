use super::*;
#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Body {
    Basic(Guard),
    Card(crate::cards::Guard),
}
impl Body {
    pub fn identity(&self) -> (&'static str, f32) {
        match self {
            Self::Basic(g) => (if g.ranged { "diamond" } else { "club" }, g.scale),
            Self::Card(g) => (g.kind.model(), g.scale),
        }
    }
    /// The stock TIKI of this body.
    pub fn model(&self) -> &'static str {
        match self {
            Self::Basic(g) => if g.ranged { "cardguard_diamond" } else { "cardguard_club" },
            Self::Card(g) => g.kind.model(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Basic(g) => g.validate_save(),
            Self::Card(g) => g.validate(),
        }
    }
    pub(super) fn restore_cadence(&mut self, cadence: crate::server_clock::Cadence) {
        match self {
            Self::Basic(g) => g.restore_cadence(cadence),
            Self::Card(g) => g.restore_cadence(cadence),
        }
    }
    pub fn health(&self) -> f32 {
        match self {
            Self::Basic(g) => g.health,
            Self::Card(g) => g.health,
        }
    }
    pub fn feet(&self) -> Vec3 {
        match self {
            Self::Basic(g) => g.feet,
            Self::Card(g) => g.feet,
        }
    }
    pub(super) fn hit_cadence(&mut self, h: Hit, cadence: crate::server_clock::Cadence) -> Option<&'static str> {
        match self {
            Self::Basic(g) => g.hit_cadence(h, cadence),
            Self::Card(g) => g.hit_cadence(h, cadence),
        }
    }
    pub(super) fn provoke_cadence(&mut self, cadence: crate::server_clock::Cadence) {
        match self {
            Self::Basic(g) => g.provoke_cadence(cadence),
            Self::Card(g) => g.provoke_cadence(cadence),
        }
    }
    pub fn target(&self, id: usize) -> Target {
        match self {
            Self::Basic(g) => g.target(id),
            Self::Card(g) => g.target(id),
        }
    }
}
impl Keep {
    pub(super) fn combat_guards(
        &mut self,
        c: &mut crate::level::Combat<'_>,
    ) -> crate::combat::Feedback {
        let mut out = crate::combat::Feedback::default();
        if self.scripted() || c.dt <= 0. {
            return out;
        }
        // The same actor scope as the NPC cast (EC-03).
        let _actor_queries = c.world.cast_queries();
        for a in &mut self.saved.spawned {
            let id = BASE + a.entity;
            let mover = (a.guard.health() > 0.).then(|| c.world.body_mover_scope(id));
            a.electric = (a.electric - c.dt).max(0.);
            let mut f = crate::combat::Feedback::default();
            match &mut a.guard {
                Body::Basic(g) => {
                    g.notarget = c.notarget;
                    g.opponents.summon = c.summon;
                    f = g.advance(
                        c.dt,
                        c.world,
                        c.player.eye(),
                        if g.ranged {
                            self.data.diamond
                        } else {
                            self.data.guard
                        },
                    );
                }
                Body::Card(g) => {
                    g.notarget = c.notarget;
                    g.opponents.summon = c.summon;
                    a.accumulator += c.dt.min(0.1) as f64;
                    while a.accumulator >= crate::cards::STEP as f64 {
                        a.accumulator -= crate::cards::STEP as f64;
                        self.data.cards[usize::from(g.kind == crate::cards::Kind::Spade)].step(
                            g,
                            c.world,
                            c.player.eye(),
                            &mut f,
                        );
                    }
                }
            }
            drop(mover);
            c.world.sync_target_body(id, || (a.guard.health() > 0.).then(|| a.guard.target(id)));
            out.will_drain += f.will_drain;
            out.cue_sounds.extend(f.cue_sounds);
            out.damage += f.damage;
            out.impulse += f.impulse;
            out.summon_hits.extend(f.summon_hits);
            out.player_hits.extend(f.player_hits);
            out.spatial_sounds.extend(f.spatial_sounds);
            out.spatial_sounds
                .extend(f.sounds.into_iter().map(|s| (s, a.guard.feet())));
        }
        out
    }
}
