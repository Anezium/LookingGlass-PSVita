//! Repair cross-key conflicts from overlaying a private file on the ship profile.
use super::{Config, WorldLightmapMode};
use serde_json::{Map, Value};

#[cfg_attr(test, derive(Debug))]
pub(super) struct Adjustment {
    pub key: &'static str,
    pub from: String,
    pub to: String,
}

type Apply = Box<dyn FnOnce(&mut Config) -> Adjustment>;

pub(super) fn reconcile(
    mut c: Config,
    private: &Map<String, Value>,
) -> anyhow::Result<(Config, Vec<Adjustment>)> {
    let mut changes = Vec::<Adjustment>::new();
    // Try the preferred repairs first (usually disable an inherited feature). Retain
    // alternatives so an explicit dependent can keep an inherited prerequisite on.
    let mut alternatives = Vec::<(Config, usize, Apply)>::new();
    loop {
        if let Some(fixes) = candidates_for_conflict(&c, |key| {
            !private.contains_key(key) && !changes.iter().any(|change| change.key == key)
        }) {
            let mut fixes = fixes.into_iter();
            if let Some(first) = fixes.next() {
                alternatives.extend(fixes.rev().map(|fix| (c.clone(), changes.len(), fix)));
                changes.push(first(&mut c));
                continue;
            }
        }
        let error = match c.validate() {
            Ok(()) => return Ok((c, changes)),
            Err(error) => error,
        };
        if let Some((previous, kept, fix)) = alternatives.pop() {
            c = previous;
            changes.truncate(kept);
            changes.push(fix(&mut c));
        } else {
            // No repair can overwrite an explicit field. Retain the validator's error.
            return Err(error);
        }
    }
}

// Keep these repairs paired with Config::validate (including the replay and capture
// checks it calls). Single-field checks have no repair. A candidate is tried only if
// it changes an inherited field, and a field may change at most once per branch.
fn candidates_for_conflict(c: &Config, editable: impl Fn(&str) -> bool) -> Option<Vec<Apply>> {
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
                return Some(fixes);
            }
        };
    }
    // Write conjunctions as implications, so either side can be inherited without
    // sacrificing an unrelated prerequisite or changing a supplied setting.
    macro_rules! requires {
        ($feature:ident => $($field:ident = $value:expr),+ $(,)?) => {
            $(conflict!(c.$feature && c.$field != $value => $feature = false, $field = $value);)+
        };
    }
    requires!(solid_actor_bodies => actor_query_masks = true, retail_npc_nav = true);
    conflict!(c.spike_log_last_frame != 0 && c.spike_log_last_frame < c.spike_log_first_frame =>
        spike_log_last_frame = c.spike_log_first_frame,
        spike_log_first_frame = c.spike_log_last_frame);
    requires!(phase_census_window => phase_census = false);
    // Do not guess a tape name. There is no valid new census window without a tape.
    conflict!(c.phase_census_window && c.replay_play.is_empty() => phase_census_window = false);
    conflict!(c.phase_census_window && c.spike_log_first_frame == 0 => phase_census_window = false, spike_log_first_frame = 1);
    conflict!(c.phase_census_window && c.spike_log_last_frame < c.spike_log_first_frame =>
        phase_census_window = false, spike_log_last_frame = c.spike_log_first_frame);

    conflict!(c.sim_overlap && !c.replay_record.is_empty() => sim_overlap = false, replay_record = String::new());
    requires!(sim_overlap => renderer = String::from("vita"));
    requires!(sim_overlap_lazy_layout => sim_overlap_normal = true);
    requires!(sim_overlap_normal => sim_overlap = true);
    conflict!(c.sim_overlap_normal && c.sim_overlap_maps.is_empty() =>
        sim_overlap_normal = false, sim_overlap_maps = vec!["potears2".into()]);
    requires!(sim_overlap_normal => diag_overlap = false, sim_overlap_live = false, skin_workers = 2,
        skin_overlap = true, audio_pcm_worker = true, audio_producer_affinity = 0x40000);
    conflict!(!c.sim_overlap_maps.is_empty() && !c.sim_overlap => sim_overlap_maps = Vec::new(), sim_overlap = true);
    conflict!(!c.sim_overlap_maps.is_empty() && c.replay_play.is_empty() && !c.sim_overlap_live && !c.sim_overlap_normal =>
        sim_overlap_maps = Vec::new(), sim_overlap_normal = true);
    conflict!(c.sim_overlap_live && !c.replay_play.is_empty() => sim_overlap_live = false, replay_play = String::new());
    conflict!(c.sim_overlap_live && !c.replay_record.is_empty() => sim_overlap_live = false, replay_record = String::new());
    conflict!(c.sim_overlap_live && !crate::replay::parse_start(&c.replay_start).is_ok_and(|s| s.kind == "chapter" && s.map == "potears2") =>
        sim_overlap_live = false, replay_start = "chapter:potears2".into());
    conflict!(c.sim_overlap_live && c.sim_overlap_maps.iter().any(|m| m != "potears2") =>
        sim_overlap_live = false, sim_overlap_maps = vec!["potears2".into()]);
    conflict!(c.sim_overlap_live && c.sim_overlap && c.sim_overlap_maps.is_empty() =>
        sim_overlap = false, sim_overlap_live = false, sim_overlap_maps = vec!["potears2".into()]);
    conflict!(c.sim_overlap_cap_30 && c.sim_overlap_maps.is_empty() =>
        sim_overlap_cap_30 = false, sim_overlap_maps = vec!["potears2".into()]);
    conflict!(c.cap_queue_depth == 1 && !c.sim_overlap_cap_30 => cap_queue_depth = 2, sim_overlap_cap_30 = true);
    conflict!(c.cap_queue_depth == 1 && c.startup_splash => cap_queue_depth = 2, startup_splash = false);

    conflict!(!c.replay_record.is_empty() && !c.replay_play.is_empty() => replay_record = String::new(), replay_play = String::new());
    // Do not invent a recording start or capture labels/frames for an incomplete request.
    conflict!(!c.replay_record.is_empty() && c.replay_start.is_empty() => replay_record = String::new());
    conflict!(c.capture_frames.trim().is_empty() && !c.capture_tag.trim().is_empty() => capture_tag = String::new());
    conflict!(!c.capture_frames.trim().is_empty() && c.capture_tag.trim().is_empty() => capture_frames = String::new());

    requires!(audio_offmain => audio_pcm_worker = true);
    conflict!(c.audio_music_priority <= c.audio_producer_priority =>
        audio_music_priority = c.audio_producer_priority.saturating_add(1).min(191),
        audio_producer_priority = c.audio_music_priority.saturating_sub(1).max(160));
    requires!(actor_single_prepare => renderer = String::from("vita"), skin_overlap = true, actor_fast_path = true,
        actor_layer_cache = true, fx_prepare_cache = true, actor_layer_reuse = false);
    conflict!(c.actor_single_prepare && c.skin_workers == 0 => actor_single_prepare = false, skin_workers = 1);
    conflict!(c.sim_overlap && c.skin_worker_bench => skin_worker_bench = false, sim_overlap = false);
    requires!(skin_worker_bench => skin_workers = 0);
    conflict!(!c.diag_overlap && c.diag_overlap_burn_ms > 0 => diag_overlap_burn_ms = 0, diag_overlap = true);
    requires!(diag_overlap => skin_workers = 1, skin_overlap = true, audio_pcm_worker = true, audio_producer_affinity = 0x40000);
    if c.sim_overlap && !c.sim_overlap_normal {
        conflict!(c.skin_workers != 1 => sim_overlap = false, skin_workers = 1, sim_overlap_normal = true);
        conflict!(!c.skin_overlap => sim_overlap = false, skin_overlap = true);
        conflict!(!c.audio_pcm_worker => sim_overlap = false, audio_pcm_worker = true);
        conflict!(c.audio_producer_affinity != 0x40000 => sim_overlap = false, audio_producer_affinity = 0x40000);
    }
    conflict!(c.skin_overlap && c.skin_workers == 0 => skin_overlap = false, skin_workers = 1);

    requires!(extra_layer_lite_fogfree => extra_layer_lite = true);
    requires!(sprite_lite => autosprite_live = true);
    requires!(sprite_lite_fogfree => sprite_lite = true);
    requires!(world_alpha_lean_fogfree => world_alpha_lean = true);
    requires!(world_alpha_lean => world_alpha_lite = false, water_stage_merge = String::from("off"));
    requires!(water_draw_join => world_shared_buffers = true, world_parameter_reuse = true, water_stage_merge = String::from("off"));
    conflict!(c.render_scale != 1. && c.msaa_samples != 1 => msaa_samples = 1, render_scale = 1.);
    requires!(per_map_render_scale => msaa_samples = 1);
    requires!(actor_glow_subset => msaa_samples = 1);
    conflict!(c.actor_glow_subset && c.actor_glow_subset_maps.is_none() =>
        actor_glow_subset = false, actor_glow_subset_maps = Some(vec!["jlair2".into()]));
    requires!(low_fog_skip => low_fog = true, quality = String::from("low"), simple_fog = false);
    requires!(low_fog_cheaper => low_fog = true, quality = String::from("low"), simple_fog = false);
    requires!(low_fog_per_vertex => low_fog = true, quality = String::from("low"), simple_fog = false);
    requires!(low_fog_per_vertex => low_fog_skip = false, low_fog_cheaper = false);
    requires!(fortress1_sky_fade => low_fog_per_vertex = true, sky = true, sky_live = true,
        opaque_order = String::from("front_to_back"), world_texture_sort = false, world_material_sort = false, world_static_merge = false);
    requires!(fortress1_sky_fade_pixel => fortress1_sky_fade = true);
    requires!(world_list_submit => world_state_cache = true, world_view_reuse = true, world_parameter_reuse = true,
        uniform_field_cache = true, world_static_merge = false, world_binding_cache = false, world_gl_state_cache = false);
    requires!(world_shared_buffers => world_static_merge = false);
    conflict!(c.world_gxm != "off" && !c.world_list_submit => world_gxm = "off".into(), world_list_submit = true);
    conflict!(c.world_lightmap_overbright_bits != 0 && c.world_lightmap_mode.is_legacy() =>
        world_lightmap_overbright_bits = 0, world_lightmap_mode = WorldLightmapMode::PcLm);
    requires!(world_dlight => world_static_merge = false);
    requires!(world_dlight_retail => world_dlight = true);
    requires!(world_adjacent_batch => world_list_submit = true, world_shared_buffers = true);
    conflict!(c.world_gxm != "off" && !c.gpu_mask.is_empty() => world_gxm = "off".into(), gpu_mask = Vec::new());
    requires!(fx_add_fog_free => fx_add_lean = true);
    requires!(fx_alpha_lean => fx_add_lean = true);
    requires!(actor_fogfree_route => actor_lean_shader = true, msaa_samples = 1);
    requires!(actor_fogfree_gpu_gate => actor_fogfree_route = true);
    conflict!(c.actor_fogfree_gate_exit_ms > c.actor_fogfree_gate_enter_ms =>
        actor_fogfree_gate_exit_ms = c.actor_fogfree_gate_enter_ms,
        actor_fogfree_gate_enter_ms = c.actor_fogfree_gate_exit_ms);
    requires!(skin_stream => skin_overlap = true, actor_single_prepare = true, actor_layer_reuse = false);
    requires!(sky_live => authored_sky = false, sky_cube = false);
    None
}
