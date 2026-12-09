//! Repair cross-key conflicts from overlaying a private file on the ship profile.
use super::Config;
use serde_json::{Map, Value};

#[derive(Clone)]
#[cfg_attr(test, derive(Debug))]
pub(super) struct Adjustment {
    pub key: &'static str,
    pub from: String,
    pub to: String,
}

type Apply = Box<dyn FnOnce(&mut Config) -> Adjustment>;
type Pair = (bool, u8);

pub(super) fn reconcile(
    mut config: Config,
    private: &Map<String, Value>,
) -> anyhow::Result<(Config, Vec<Adjustment>)> {
    config.sim_overlap_maps_inherited = !private.contains_key("sim_overlap_maps");
    let preferred_pair = (config.sim_overlap_cap_30, config.cap_queue_depth);
    let mut search = Search {
        private,
        preferred_pair,
        best: None,
        first_error: None,
    };
    search.visit(config, &mut Vec::new());
    search.best.ok_or_else(|| {
        search
            .first_error
            .expect("reconcile visited a terminal branch")
    })
}

struct Search<'a> {
    private: &'a Map<String, Value>,
    preferred_pair: Pair,
    best: Option<(Config, Vec<Adjustment>)>,
    first_error: Option<anyhow::Error>,
}

impl Search<'_> {
    fn score(&self, config: &Config, changes: &[Adjustment]) -> (usize, bool) {
        (
            changes.len(),
            (config.sim_overlap_cap_30, config.cap_queue_depth) != self.preferred_pair,
        )
    }

    fn visit(&mut self, config: Config, changes: &mut Vec<Adjustment>) {
        let fixes = scan_conflicts(
            &config,
            |key| {
                !self.private.contains_key(key) && !changes.iter().any(|change| change.key == key)
            },
            |_| true,
        );
        if let Some(fixes) = fixes.filter(|fixes| !fixes.is_empty()) {
            // Every descendant changes at least one more inherited key. Equal-sized
            // solutions may still preserve the display pair, so evaluate those leaves.
            if self
                .best
                .as_ref()
                .is_some_and(|(_, best)| changes.len() >= best.len())
            {
                return;
            }
            for fix in fixes {
                let mut next = config.clone();
                changes.push(fix(&mut next));
                self.visit(next, changes);
                changes.pop();
            }
            return;
        }
        match config.validate() {
            Ok(()) => {
                let score = self.score(&config, changes);
                // Equal scores retain the first result in rule and then candidate order.
                if self
                    .best
                    .as_ref()
                    .is_none_or(|(best, edits)| score < self.score(best, edits))
                {
                    self.best = Some((config, changes.clone()));
                }
            }
            Err(error) => {
                self.first_error.get_or_insert(error);
            }
        }
    }
}

// Keep these rules paired with Config::validate (including replay and capture).
// The only repairs are off values and scope reductions. Never invent opt-ins or
// fill in missing prerequisites, even when that would make an explicit key valid.
// Production stops at the first unsatisfied rule. Tests can inspect all its
// alternatives, including rules that occur later in a multiply-invalid config.
fn scan_conflicts(
    c: &Config,
    editable: impl Fn(&str) -> bool,
    mut stop: impl FnMut(&mut Vec<Apply>) -> bool,
) -> Option<Vec<Apply>> {
    macro_rules! conflict {
        ($condition:expr => $($field:ident = $value:expr),+ $(,)?) => {
            if $condition {
                let mut fixes: Vec<Apply> = Vec::new();
                $(if editable(stringify!($field)) {
                    let value = $value;
                    if c.$field != value {
                        fixes.push(Box::new(move |config| Adjustment {
                            key: stringify!($field),
                            to: format!("{value:?}"),
                            from: format!("{:?}", std::mem::replace(&mut config.$field, value)),
                        }));
                    }
                })+
                if stop(&mut fixes) { return Some(fixes); }
            }
        };
    }
    macro_rules! requires {
        ($feature:ident => $($field:ident = $value:expr),+ $(,)?) => {
            $(conflict!(c.$feature && c.$field != $value => $feature = false);)+
        };
    }
    macro_rules! excludes {
        ($left:ident, $right:ident) => {
            conflict!(c.$left && c.$right => $left = false, $right = false);
        };
    }

    requires!(solid_actor_bodies => actor_query_masks = true, retail_npc_nav = true);
    conflict!(c.phase_census_window && (c.replay_play.is_empty() || c.spike_log_first_frame == 0
        || c.spike_log_last_frame < c.spike_log_first_frame) => phase_census_window = false);
    excludes!(phase_census_window, phase_census);

    conflict!(c.sim_overlap && !c.replay_record.is_empty() => sim_overlap = false, replay_record = String::new());
    requires!(sim_overlap => renderer = "vita");
    requires!(sim_overlap_lazy_layout => sim_overlap_normal = true);
    requires!(sim_overlap_normal => sim_overlap = true);
    conflict!(c.sim_overlap_normal && c.sim_overlap_maps.is_empty() => sim_overlap_normal = false);
    excludes!(sim_overlap_normal, diag_overlap);
    excludes!(sim_overlap_normal, sim_overlap_live);
    requires!(sim_overlap_normal => skin_workers = 2, skin_overlap = true,
        audio_pcm_worker = true, audio_producer_affinity = 0x40000);
    // A nonempty private list must be used as supplied or rejected. An inherited
    // list can become dormant, but must never become the legacy all-maps wildcard.
    conflict!(c.sim_overlap_maps_inherited && c.sim_overlap && !c.sim_overlap_maps.is_empty()
        && c.replay_play.is_empty() && !c.sim_overlap_live && !c.sim_overlap_normal => sim_overlap = false);
    // An explicitly empty list selects legacy all-map overlap only if the
    // private file also explicitly requests overlap, not by inheriting it.
    conflict!(c.sim_overlap && c.sim_overlap_maps.is_empty() && editable("sim_overlap") => sim_overlap = false);
    conflict!(c.sim_overlap_live && !c.replay_play.is_empty() => sim_overlap_live = false, replay_play = String::new());
    conflict!(c.sim_overlap_live && !c.replay_record.is_empty() => sim_overlap_live = false, replay_record = String::new());
    conflict!(c.sim_overlap_live && !crate::replay::parse_start(&c.replay_start).is_ok_and(|s| s.kind == "chapter" && s.map == "potears2") =>
        sim_overlap_live = false);
    if c.sim_overlap_live
        && c.active_sim_overlap_maps()
            .iter()
            .any(|map| map != "potears2")
    {
        let retained: Vec<_> = c
            .sim_overlap_maps
            .iter()
            .filter(|map| *map == "potears2")
            .cloned()
            .collect();
        if !retained.is_empty() {
            conflict!(true => sim_overlap_live = false, sim_overlap_maps = retained);
        } else if c.sim_overlap_maps_inherited {
            conflict!(true => sim_overlap_live = false, sim_overlap = false);
        } else {
            conflict!(true => sim_overlap_live = false);
        }
    }
    conflict!(c.sim_overlap_live && c.sim_overlap && c.sim_overlap_maps.is_empty() =>
        sim_overlap = false, sim_overlap_live = false);
    conflict!(c.sim_overlap_cap_30 && c.active_sim_overlap_maps().is_empty() => sim_overlap_cap_30 = false);
    conflict!(c.cap_queue_depth == 1 && !c.sim_overlap_cap_30 => cap_queue_depth = 2);
    conflict!(c.cap_queue_depth == 1 && c.startup_splash => cap_queue_depth = 2, startup_splash = false);

    conflict!(!c.replay_record.is_empty() && !c.replay_play.is_empty() => replay_record = String::new(), replay_play = String::new());
    conflict!(!c.replay_record.is_empty() && c.replay_start.is_empty() => replay_record = String::new());
    conflict!(c.capture_frames.trim().is_empty() && !c.capture_tag.trim().is_empty() => capture_tag = String::new());
    conflict!(!c.capture_frames.trim().is_empty() && c.capture_tag.trim().is_empty() => capture_frames = String::new());

    requires!(audio_offmain => audio_pcm_worker = true);
    // A greater number means less urgency. Do not promote the producer.
    conflict!(c.audio_music_priority <= c.audio_producer_priority && c.audio_producer_priority < 191 =>
        audio_music_priority = c.audio_producer_priority + 1);
    requires!(actor_single_prepare => renderer = "vita", skin_overlap = true, actor_fast_path = true,
        actor_layer_cache = true, fx_prepare_cache = true);
    excludes!(actor_single_prepare, actor_layer_reuse);
    conflict!(c.actor_single_prepare && c.skin_workers == 0 => actor_single_prepare = false);
    excludes!(skin_worker_bench, sim_overlap);
    conflict!(c.skin_worker_bench && c.skin_workers != 0 => skin_worker_bench = false, skin_workers = 0);
    conflict!(!c.diag_overlap && c.diag_overlap_burn_ms > 0 => diag_overlap_burn_ms = 0);
    requires!(diag_overlap => skin_overlap = true, audio_pcm_worker = true, audio_producer_affinity = 0x40000);
    conflict!(c.diag_overlap && c.skin_workers == 0 => diag_overlap = false);
    conflict!(c.diag_overlap && c.skin_workers > 1 => diag_overlap = false, skin_workers = 1);
    if c.sim_overlap && !c.sim_overlap_normal {
        conflict!(c.skin_workers == 0 => sim_overlap = false);
        // When both repairs cost the same, keep the already admitted listed route.
        conflict!(c.skin_workers > 1 => skin_workers = 1, sim_overlap = false);
        requires!(sim_overlap => skin_overlap = true, audio_pcm_worker = true, audio_producer_affinity = 0x40000);
    }
    conflict!(c.skin_overlap && c.skin_workers == 0 => skin_overlap = false);

    requires!(extra_layer_lite_fogfree => extra_layer_lite = true);
    requires!(sprite_lite => autosprite_live = true);
    requires!(sprite_lite_fogfree => sprite_lite = true);
    requires!(world_alpha_lean_fogfree => world_alpha_lean = true);
    excludes!(world_alpha_lean, world_alpha_lite);
    conflict!(c.world_alpha_lean && c.water_stage_merge != "off" => world_alpha_lean = false, water_stage_merge = "off".into());
    requires!(water_draw_join => world_shared_buffers = true, world_parameter_reuse = true);
    conflict!(c.water_draw_join && c.water_stage_merge != "off" => water_draw_join = false, water_stage_merge = "off".into());
    conflict!(c.render_scale != 1. && c.msaa_samples != 1 => msaa_samples = 1, render_scale = 1.);
    requires!(per_map_render_scale => msaa_samples = 1);
    requires!(actor_glow_subset => msaa_samples = 1);
    conflict!(c.actor_glow_subset && c.actor_glow_subset_maps.is_none() => actor_glow_subset = false);
    requires!(low_fog_skip => low_fog = true, quality = "low");
    excludes!(low_fog_skip, simple_fog);
    requires!(low_fog_cheaper => low_fog = true, quality = "low");
    excludes!(low_fog_cheaper, simple_fog);
    requires!(low_fog_per_vertex => low_fog = true, quality = "low");
    excludes!(low_fog_per_vertex, simple_fog);
    excludes!(low_fog_per_vertex, low_fog_skip);
    excludes!(low_fog_per_vertex, low_fog_cheaper);
    requires!(fortress1_sky_fade => low_fog_per_vertex = true, sky = true, sky_live = true, opaque_order = "front_to_back");
    excludes!(fortress1_sky_fade, world_texture_sort);
    excludes!(fortress1_sky_fade, world_material_sort);
    excludes!(fortress1_sky_fade, world_static_merge);
    requires!(fortress1_sky_fade_pixel => fortress1_sky_fade = true);
    requires!(world_list_submit => world_state_cache = true, world_view_reuse = true, world_parameter_reuse = true, uniform_field_cache = true);
    excludes!(world_list_submit, world_static_merge);
    excludes!(world_list_submit, world_binding_cache);
    excludes!(world_list_submit, world_gl_state_cache);
    excludes!(world_shared_buffers, world_static_merge);
    conflict!(c.world_gxm != "off" && (!c.world_list_submit || !c.gpu_mask.is_empty()) => world_gxm = "off".into());
    conflict!(c.world_lightmap_overbright_bits != 0 && c.world_lightmap_mode.is_legacy() => world_lightmap_overbright_bits = 0);
    excludes!(world_dlight, world_static_merge);
    requires!(world_dlight_retail => world_dlight = true);
    requires!(world_adjacent_batch => world_list_submit = true, world_shared_buffers = true);
    requires!(fx_add_fog_free => fx_add_lean = true);
    requires!(fx_alpha_lean => fx_add_lean = true);
    requires!(actor_fogfree_route => actor_lean_shader = true, msaa_samples = 1);
    requires!(actor_fogfree_gpu_gate => actor_fogfree_route = true);
    // A higher enter threshold makes the feature activate less often. Lowering
    // the exit threshold would keep it active for longer, so don't repair that way.
    conflict!(c.actor_fogfree_gate_exit_ms > c.actor_fogfree_gate_enter_ms =>
        actor_fogfree_gate_enter_ms = c.actor_fogfree_gate_exit_ms);
    requires!(skin_stream => skin_overlap = true, actor_single_prepare = true);
    excludes!(skin_stream, actor_layer_reuse);
    excludes!(sky_live, authored_sky);
    excludes!(sky_live, sky_cube);
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_cost_repairs_keep_display_pair_then_follow_rule_order() {
        let c = Config {
            startup_splash: true,
            ..super::super::parse_runtime_config(include_bytes!(
                "../../../configs/PL-v13-ship-cap30.json"
            ))
            .unwrap()
            .0
        };
        let (c, edits) = reconcile(c, &Map::new()).unwrap();
        assert_eq!((c.sim_overlap_cap_30, c.cap_queue_depth), (true, 1));
        assert_eq!(
            edits.iter().map(|edit| edit.key).collect::<Vec<_>>(),
            ["startup_splash"]
        );

        let c = Config {
            sky_live: true,
            sky_cube: true,
            ..Config::default()
        };
        let (c, edits) = reconcile(c, &Map::new()).unwrap();
        assert!(!c.sky_live && c.sky_cube);
        assert_eq!(
            edits.iter().map(|edit| edit.key).collect::<Vec<_>>(),
            ["sky_live"]
        );
    }

    #[test]
    fn every_generated_repair_candidate_only_turns_off_or_narrows() {
        use std::collections::BTreeSet;

        // Deliberately conflicting settings exercise alternatives that a valid
        // ship profile or a single successful search would never visit.
        let c = Config {
            solid_actor_bodies: true,
            actor_query_masks: false,
            retail_npc_nav: false,
            phase_census_window: true,
            phase_census: true,
            sim_overlap: true,
            sim_overlap_normal: true,
            sim_overlap_live: true,
            sim_overlap_lazy_layout: true,
            sim_overlap_maps: vec!["potears2".into(), "skool1".into()],
            sim_overlap_maps_inherited: true,
            sim_overlap_cap_30: true,
            cap_queue_depth: 1,
            startup_splash: true,
            replay_record: "record.lgtape".into(),
            replay_play: "play.lgtape".into(),
            replay_start: String::new(),
            capture_frames: "1".into(),
            capture_tag: "tag".into(),
            audio_offmain: true,
            audio_pcm_worker: false,
            audio_music_priority: 170,
            audio_producer_priority: 175,
            actor_single_prepare: true,
            actor_fast_path: false,
            actor_layer_reuse: true,
            skin_stream: true,
            skin_overlap: true,
            skin_workers: 2,
            skin_worker_bench: true,
            diag_overlap: true,
            diag_overlap_burn_ms: 5,
            extra_layer_lite: false,
            extra_layer_lite_fogfree: true,
            autosprite_live: false,
            sprite_lite: true,
            sprite_lite_fogfree: true,
            world_alpha_lean: true,
            world_alpha_lean_fogfree: true,
            world_alpha_lite: true,
            water_stage_merge: "merge".into(),
            water_draw_join: true,
            world_parameter_reuse: false,
            msaa_samples: 4,
            render_scale: 0.75,
            per_map_render_scale: true,
            actor_glow_subset: true,
            actor_glow_subset_maps: None,
            low_fog: false,
            low_fog_skip: true,
            low_fog_cheaper: true,
            low_fog_per_vertex: true,
            simple_fog: true,
            fortress1_sky_fade: true,
            fortress1_sky_fade_pixel: true,
            opaque_order: "material".into(),
            world_texture_sort: true,
            world_material_sort: true,
            world_static_merge: true,
            world_list_submit: true,
            world_binding_cache: true,
            world_gl_state_cache: true,
            world_shared_buffers: true,
            world_gxm: "live".into(),
            gpu_mask: vec!["wall".into()],
            world_lightmap_mode: super::super::WorldLightmapMode::Legacy2x,
            world_lightmap_overbright_bits: 2,
            world_dlight: true,
            world_dlight_retail: true,
            world_adjacent_batch: true,
            fx_add_fog_free: true,
            fx_alpha_lean: true,
            fx_add_lean: false,
            actor_fogfree_route: true,
            actor_fogfree_gpu_gate: true,
            actor_fogfree_gate_exit_ms: 3.0,
            sky_live: true,
            authored_sky: true,
            sky_cube: true,
            ..Config::default()
        };
        let mut keys = BTreeSet::new();
        let mut candidates = 0;
        for bits in 0..256 {
            let mut c = c.clone();
            c.sim_overlap_normal = bits & 1 != 0;
            c.sim_overlap_live = bits & 2 != 0;
            c.diag_overlap = bits & 4 != 0;
            c.skin_workers = if bits & 8 == 0 { 0 } else { 2 };
            if bits & 16 == 0 {
                c.capture_frames.clear();
            } else {
                c.capture_tag.clear();
            }
            if bits & 32 == 0 {
                c.replay_play.clear();
            }
            if bits & 64 == 0 {
                c.sim_overlap_maps.clear();
            }
            if bits & 128 == 0 {
                c.world_alpha_lean = false;
                c.sprite_lite = false;
                c.fortress1_sky_fade = false;
                c.actor_fogfree_route = false;
                c.world_dlight = false;
                c.world_shared_buffers = false;
                c.world_list_submit = false;
            }
            scan_conflicts(
                &c,
                |_| true,
                |fixes| {
                    for fix in fixes.drain(..) {
                        let mut next = c.clone();
                        let edit = fix(&mut next);
                        match edit.key {
                            "sim_overlap_maps" => {
                                assert!(!next.sim_overlap_maps.is_empty());
                                assert!(next.sim_overlap_maps.len() < c.sim_overlap_maps.len());
                                assert!(next
                                    .sim_overlap_maps
                                    .iter()
                                    .all(|map| c.sim_overlap_maps.contains(map)));
                            }
                            "skin_workers" => assert!(next.skin_workers < c.skin_workers),
                            "cap_queue_depth" => {
                                assert_eq!((c.cap_queue_depth, next.cap_queue_depth), (1, 2))
                            }
                            "audio_music_priority" => {
                                assert!(next.audio_music_priority > c.audio_music_priority)
                            }
                            "actor_fogfree_gate_enter_ms" => assert!(
                                next.actor_fogfree_gate_enter_ms > c.actor_fogfree_gate_enter_ms
                            ),
                            "msaa_samples" => assert!(next.msaa_samples == 1 && c.msaa_samples > 1),
                            "render_scale" => {
                                assert!(next.render_scale == 1.0 && c.render_scale < 1.0)
                            }
                            "diag_overlap_burn_ms" | "world_lightmap_overbright_bits" => {
                                assert_eq!(edit.to, "0")
                            }
                            "capture_frames" | "capture_tag" | "replay_record" | "replay_play" => {
                                assert_eq!(edit.to, "\"\"")
                            }
                            "water_stage_merge" | "world_gxm" => assert_eq!(edit.to, "\"off\""),
                            _ => assert_eq!(
                                (edit.from.as_str(), edit.to.as_str()),
                                ("true", "false"),
                                "{}",
                                edit.key
                            ),
                        }
                        if next.sim_overlap {
                            assert!(c.sim_overlap);
                            assert!(
                                !next.sim_overlap_maps.is_empty() || c.sim_overlap_maps.is_empty()
                            );
                        }
                        assert!(!next.sim_overlap_live || c.sim_overlap_live);
                        keys.insert(edit.key);
                        candidates += 1;
                    }
                    false
                },
            );
        }
        assert!(
            candidates > 10_000 && keys.len() >= 48,
            "{candidates} candidates across {keys:?}"
        );
    }
}
