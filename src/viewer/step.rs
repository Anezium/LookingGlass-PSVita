use crate::{
    audio::step::{AudioOp, AudioStep},
    character::{self, ArtOp},
    collision::World,
    hud::HudOp,
    interaction::{self, Interactions},
    inventory::{self, Stats},
    movement::{Controls, FixedClock, Player},
    recovery::{self, Recovery},
    save::{self, Campaign},
};
use anyhow::Result;
use macroquad::prelude::{vec2, vec3, Color, KeyCode, Vec3};
use std::sync::Arc;

/// The owned gameplay state at the synchronous step boundary.
pub(super) struct SimState {
    pub(super) world: World,
    pub(super) interactions: Interactions,
    pub(super) alice: character::AliceSim,
    pub(super) npcs: crate::npc::NpcSim,
    pub(super) steam: crate::particles::SteamSim,
    pub(super) input: crate::input::Input,
    pub(super) weapon_buttons: crate::weapon_rules::Buttons,
    pub(super) pickup_feedback: inventory::PickupFeedback,
    pub(super) third_person: bool,
    pub(super) follow_camera: crate::camera::Follow,
    pub(super) camera_handoff: crate::camera::Handoff,
    pub(super) rail_camera: crate::camera::Follow,
    pub(super) clock: FixedClock,
    pub(super) recovery: Recovery,
    pub(super) retry: recovery::RetryPoint,
    pub(super) paused: bool,
    pub(super) post_game: bool,
    pub(super) skip_scene: crate::cinematic::Skip,
    pub(super) hints: crate::cheshire::Hints,
    pub(super) entry_spawn: Option<String>,
    pub(super) stats: Stats,
    pub(super) pickups: Vec<inventory::Pickup>,
    pub(super) pickup_clock: f32,
    pub(super) environment_clock: f32,
    pub(super) story: crate::story::Story,
    pub(super) pos: Vec3,
    pub(super) yaw: f32,
    pub(super) pitch: f32,
    pub(super) flying: bool,
    pub(super) spawn_landing: bool,
    pub(super) player: Player,
    pub(super) campaign: Campaign,
    pub(super) played: bool,
}

/// In-place gameplay access shared by the owner and the worker.
pub(super) struct StepState<'a> {
    pub(super) world: &'a mut World,
    pub(super) interactions: &'a mut Interactions,
    pub(super) alice: &'a mut character::AliceSim,
    pub(super) npcs: &'a mut crate::npc::NpcSim,
    pub(super) steam: &'a mut crate::particles::SteamSim,
    pub(super) input: &'a mut crate::input::Input,
    pub(super) weapon_buttons: &'a mut crate::weapon_rules::Buttons,
    pub(super) pickup_feedback: &'a mut inventory::PickupFeedback,
    pub(super) third_person: &'a mut bool,
    pub(super) follow_camera: &'a mut crate::camera::Follow,
    pub(super) camera_handoff: &'a mut crate::camera::Handoff,
    pub(super) rail_camera: &'a mut crate::camera::Follow,
    pub(super) clock: &'a mut FixedClock,
    pub(super) recovery: &'a mut Recovery,
    pub(super) paused: &'a mut bool,
    pub(super) post_game: &'a mut bool,
    pub(super) hints: &'a mut crate::cheshire::Hints,
    pub(super) entry_spawn: &'a mut Option<String>,
    pub(super) stats: &'a mut Stats,
    pub(super) pickups: &'a mut Vec<inventory::Pickup>,
    pub(super) pickup_clock: &'a mut f32,
    pub(super) environment_clock: &'a mut f32,
    pub(super) story: &'a mut crate::story::Story,
    pub(super) pos: &'a mut Vec3,
    pub(super) yaw: &'a mut f32,
    pub(super) pitch: &'a mut f32,
    pub(super) flying: &'a mut bool,
    pub(super) spawn_landing: &'a mut bool,
    pub(super) player: &'a mut Player,
    pub(super) played: &'a mut bool,
}

fn publish_actor_bodies(sim: &StepState<'_>, include_alice: bool) {
    use crate::collision::BodyObstacle;
    if !sim.world.solid_actor_bodies() { return; }
    let alice = include_alice.then(|| BodyObstacle::alice(sim.player.feet));
    if sim.story.busy() {
        // Combat targeting is suspended with dialogue. Do not leave an
        // obstacle that Alice temporarily cannot damage.
        sim.world.set_actor_bodies(alice);
        return;
    }
    // Reserve Alice's slot even when a crowd exceeds the hostile budget.
    let hostiles = sim.npcs.hostile_body_targets()
        .chain(sim.interactions.encounters.iter().flat_map(|owner| owner.bodies()))
        .chain(sim.interactions.school2.iter().flat_map(|owner| owner.bodies()))
        .chain(sim.interactions.levels.iter().flat_map(|level| level.ctl.bodies()));
    sim.world.set_actor_bodies(alice.into_iter().chain(hostiles.map(BodyObstacle::from_target)));
}

impl SimState {
    fn borrow_step(&mut self) -> StepState<'_> {
        StepState {
            world: &mut self.world,
            interactions: &mut self.interactions,
            alice: &mut self.alice,
            npcs: &mut self.npcs,
            steam: &mut self.steam,
            input: &mut self.input,
            weapon_buttons: &mut self.weapon_buttons,
            pickup_feedback: &mut self.pickup_feedback,
            third_person: &mut self.third_person,
            follow_camera: &mut self.follow_camera,
            camera_handoff: &mut self.camera_handoff,
            rail_camera: &mut self.rail_camera,
            clock: &mut self.clock,
            recovery: &mut self.recovery,
            paused: &mut self.paused,
            post_game: &mut self.post_game,
            hints: &mut self.hints,
            entry_spawn: &mut self.entry_spawn,
            stats: &mut self.stats,
            pickups: &mut self.pickups,
            pickup_clock: &mut self.pickup_clock,
            environment_clock: &mut self.environment_clock,
            story: &mut self.story,
            pos: &mut self.pos,
            yaw: &mut self.yaw,
            pitch: &mut self.pitch,
            flying: &mut self.flying,
            spawn_landing: &mut self.spawn_landing,
            player: &mut self.player,
            played: &mut self.played,
        }
    }
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<SimState>();
    assert_send::<crate::input::StepInput>();
    assert_send::<(StepJob, StepAInput)>();
    assert_send::<(StepJob, StepBInput)>();
    assert_send::<StepView>();
};

/// Values the owner has already resolved for the current step.
pub(super) struct StepLocals {
    pub(super) simulate: bool,
    pub(super) overlay_before: bool,
    pub(super) menu: bool,
    pub(super) inventory_menu: bool,
    pub(super) console_input: bool,
    pub(super) focused: bool,
    /// A frozen thumbnail frame belongs to the in-game pause menu's audio policy.
    pub(super) pause_menu_audio: bool,
    pub(super) scripted_view: bool,
    pub(super) bench: bool,
    pub(super) elapsed: f32,
    pub(super) dt: f32,
    pub(super) world_dt: f32,
    pub(super) in_transport: bool,
    pub(super) summon_cat: bool,
    pub(super) power_before: Option<crate::powerups::Kind>,
    pub(super) advance_dialogue: bool,
    pub(super) pending_transition: Option<LevelExit>,
    pub(super) weapon_click: Option<bool>,
}

pub(super) type LevelExit = (String, Option<String>);

pub(super) enum Due {
    None,
    Checkpoint,
    Ending,
    Exit(LevelExit),
}

pub(super) struct StepScopes {
    #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
    pub(super) frame: Option<crate::frame_profile::Span>,
    pub(super) census: Option<crate::phase_census::Timer>,
}

impl StepScopes {
    #[cfg(any(target_os = "vita", feature = "sim_maps_probe"))]
    fn frame(&mut self, name: &'static str) {
        drop(self.frame.take());
        self.frame = Some(crate::frame_profile::span(name));
    }

    fn census(&mut self, region: crate::phase_census::Region) {
        drop(self.census.take());
        self.census = Some(crate::phase_census::span(region));
    }
}

#[derive(Default)]
pub(super) struct ConsoleOps {
    pub(super) close: bool,
    pub(super) message: Option<&'static str>,
}

pub(super) struct StepJob {
    pub(super) stamp: crate::sim_pipeline::Stamp,
    pub(super) sim: Box<SimState>,
    pub(super) locals: StepLocals,
    pub(super) art_ops: Vec<ArtOp>,
    pub(super) hud_ops: Vec<HudOp>,
    pub(super) audio_step: AudioStep,
    pub(super) console: ConsoleOps,
    #[cfg(feature = "vita_renderer")]
    pub(super) route_control: Option<crate::route_replay::Control>,
}

macro_rules! capture_replay_probe {
    ($map:expr, $want_state:expr, $player:expr, $stats:expr, $interactions:expr, $npcs:expr, $story:expr, $hints:expr, $alice:expr, $environment_clock:expr, $pickup_clock:expr, $yaw:expr, $pitch:expr, $clock:expr) => {{
            let gather = std::time::Instant::now();
            let targets = $npcs.targets();
            let state = $want_state.then(|| serde_json::to_vec(&serde_json::json!({
                "player": $player, "stats": $stats, "interactions": $interactions.snapshot(),
                "npcs": $npcs.snapshot(), "story": $story.snapshot(), "hints": $hints.snapshot(),
                "character": $alice.snapshot(), "environment_clock": $environment_clock,
                "pickup_clock": $pickup_clock, "yaw": $yaw, "pitch": $pitch, "ticks": $clock.ticks,
            }))).transpose()?;
            crate::replay::OwnedProbe {
                map: $map.to_owned(), feet: $player.feet, velocity: $player.velocity,
                yaw: $yaw, pitch: $pitch, sanity: $stats.sanity(), will: $stats.will(), alive: $stats.alive(),
                weapon: $stats.selected(), ticks: $clock.ticks, environment_clock: $environment_clock, targets, state,
                cost_us: gather.elapsed().as_micros() as u64,
            }
    }};
}
pub(super) use capture_replay_probe;

impl StepJob {
    pub(super) fn replay_probe(&self, map: &str, want_state: bool) -> Result<crate::replay::OwnedProbe> {
        let sim = &self.sim;
        Ok(capture_replay_probe!(map, want_state, sim.player, sim.stats, sim.interactions,
            sim.npcs, sim.story, sim.hints, sim.alice, sim.environment_clock,
            sim.pickup_clock, sim.yaw, sim.pitch, sim.clock))
    }
}

pub(super) struct StepAInput<Map = Arc<crate::bsp::Bsp>, Prefs = Arc<crate::preferences::Preferences>> {
    pub(super) gameplay: bool,
    pub(super) map: Map,
    pub(super) preferences: Prefs,
    pub(super) saves_writable: bool,
    /// A host-scheduled natural exit and its destination map (never set on the Vita).
    pub(super) host_natural_exit: Option<String>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    pub(super) force_checkpoint: bool,
}

pub(super) struct StepBInput<
    MapName = String,
    Prefs = Arc<crate::preferences::Preferences>,
    Pose = crate::cinematic::ActorPose,
> {
    pub(super) story_active: bool,
    pub(super) dispatched: bool,
    pub(super) map_name: MapName,
    pub(super) preferences: Prefs,
    pub(super) aspect: f32,
    pub(super) handoff_pose: Option<Pose>,
    pub(super) loot_visit: String,
    pub(super) loot_before: Vec<crate::loot::Source>,
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    pub(super) frame: u64,
    #[cfg(target_os = "vita")]
    pub(super) bench_camera: Option<(Vec3, Vec3, bool)>,
}

pub(super) struct CameraOut {
    pub(super) position: Vec3,
    pub(super) target: Vec3,
    pub(super) up: Vec3,
    /// The unwarped lens and the validated aspect used to derive it.
    pub(super) fovy: f32,
    pub(super) aspect: f32,
    /// The camera point is in a liquid.
    pub(super) water_wave: bool,
}

pub(super) struct StepView {
    pub(super) stamp: crate::sim_pipeline::Stamp,
    pub(super) presentation: crate::presentation_input::PresentationInput,
    pub(super) camera_out: CameraOut,
    pub(super) dynamic: crate::render_snapshot::DynamicInput,
    pub(super) active: bool,
    pub(super) direction: Vec3,
    pub(super) targets: Vec<crate::combat::Target>,
    pub(super) pand_cinematic: bool,
    pub(super) scripted_camera: Option<crate::cinematic::Camera>,
    pub(super) show_alice: bool,
    #[cfg(target_os = "vita")]
    pub(super) gameplay_alice: bool,
}

// If the checkpoint is due, its acknowledgement can affect later tests. Resume
// here afterwards without retesting the checkpoint. The ending branch likewise
// leaves before the story or host exit is consumed.
pub(super) fn step_due(
    checkpoint_allowed: bool,
    story_active: bool,
    post_game: bool,
    interactions: &mut Interactions,
    story: &mut crate::story::Story,
    pending_transition: &mut Option<LevelExit>,
    host_natural_exit: Option<String>,
) -> Due {
    if checkpoint_allowed
        && story_active
        && interactions
            .levels
            .iter()
            .any(|s| s.ctl.checkpoint_requested())
    {
        return Due::Checkpoint;
    }
    if story_active && interactions.levels.iter().any(|s| s.ctl.ending_ready()) && !post_game {
        return Due::Ending;
    }
    if let Some(exit) = pending_transition.take() {
        story.defer_exit(exit);
    }
    if story_active {
        *pending_transition = interactions.take_story_exit(story);
    }
    if let Some(destination) = host_natural_exit {
        *pending_transition = Some((destination, None));
    }
    match pending_transition.take() {
        Some(exit) => Due::Exit(exit),
        None => Due::None,
    }
}

pub(super) fn step_a(
    mut job: StepJob, input: StepAInput, scopes: &mut StepScopes,
) -> (StepJob, Result<(bool, Due)>) {
    let StepAInput {
        gameplay,
        map,
        preferences,
        saves_writable,
        host_natural_exit,
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        force_checkpoint,
    } = input;
    let result = step_a_in_place(
        &mut job.sim.borrow_step(),
        &mut job.locals,
        &mut job.art_ops,
        &mut job.hud_ops,
        &mut job.audio_step,
        &mut job.console,
        #[cfg(feature = "vita_renderer")]
        job.route_control.as_mut(),
        StepAInput {
            gameplay,
            map: &map,
            preferences: &preferences,
            saves_writable,
            host_natural_exit,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            force_checkpoint,
        },
        scopes,
    );
    (job, result)
}

/// Resident NPCs still report a message and a sound. A chess shield's block
/// is audible but refuses the damage, so it is not pain.
/// Debit an owner's strikes on Alice, after queueing her `blood_spray`
/// (`alice.tik` `bloodmodel`) where they land.
fn enemy_damage(stats: &mut Stats, alice: &mut character::AliceSim, feet: Vec3, f: &crate::combat::Feedback) {
    if let Some(request) = crate::bursts::alice_struck(stats.alive(), feet + crate::collision::PLAYER_CENTER, f) {
        alice.queue_burst(request);
    }
    stats.feedback_damage(f);
}

fn npc_outcome(message: &str, sound: &'static str, damage: f32) -> crate::combat::HitOutcome {
    if message == "Shield blocked the hit" {
        crate::combat::HitOutcome::blocked(Some(sound))
    } else {
        crate::combat::HitOutcome::from_sound(damage, Some(sound))
    }
}

fn apply_world_hazard(
    stats: &mut crate::inventory::Stats, player: &mut Player, events: &interaction::Events,
) -> bool {
    if events.fatal_fall && stats.alive() {
        player.begin_fatal_fall();
        false
    } else if events.damage > 0. {
        stats.damage(events.damage);
        true
    } else {
        false
    }
}

fn advance_world_fall(
    stats: &mut crate::inventory::Stats, player: &mut Player, world: &World, dt: f32,
) {
    let ended = player.advance_fatal_fall(world, dt);
    if player.fatal_fall_frozen() {
        stats.god = false;
    }
    if ended && stats.alive() {
        // A placed fatal fall finishes with the script's explicit health
        // change, not with ordinary damage subject to gameplay mitigation.
        let _ = stats.set_health(0.);
    }
}

/// Gameplay movement when its arm is active, followed by the common story suffix.
pub(super) fn step_a_in_place(
    sim: &mut StepState<'_>,
    step: &mut StepLocals,
    art_ops: &mut Vec<ArtOp>,
    hud_ops: &mut Vec<HudOp>,
    audio_step: &mut AudioStep,
    console: &mut ConsoleOps,
    #[cfg(feature = "vita_renderer")] route_control: Option<&mut crate::route_replay::Control>,
    input: StepAInput<&crate::bsp::Bsp, &crate::preferences::Preferences>,
    scopes: &mut StepScopes,
) -> Result<(bool, Due)> {
    let StepLocals {
        simulate,
        overlay_before,
        menu,
        inventory_menu,
        console_input,
        focused,
        scripted_view,
        bench,
        elapsed,
        dt,
        world_dt,
        in_transport,
        summon_cat,
        ..
    } = *step;
    let StepAInput {
        gameplay,
        map,
        preferences,
        saves_writable,
        host_natural_exit,
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        force_checkpoint,
    } = input;
    #[cfg(not(all(feature = "sim_maps_probe", not(target_os = "vita"))))]
    let force_checkpoint = false;
    let original = preferences.controls == crate::preferences::ControlMode::Original;
    let mut advance_dialogue = step.advance_dialogue;
    let mut pending_transition = step.pending_transition.take();
    if simulate && !*sim.paused && !menu && !inventory_menu && !console_input && focused {
        sim.stats.drug_fade.advance(dt);
    }
    sim.stats.damage_context(sim.alice.facing(), sim.player.immersion, sim.world.liquid_at(sim.player.feet));
    macro_rules! pressed {
        ($key:expr) => {
            focused && !console_input && sim.input.key(preferences, $key, true)
        };
    }
    macro_rules! held {
        ($key:expr) => {
            focused && !console_input && sim.input.key(preferences, $key, false)
        };
    }
    let result = (|| -> Result<_> {
        if gameplay && !sim.player.in_fatal_fall() {
            // A held facing (a lever pull) pins the view until control returns.
            let look_free = !sim.interactions.hold_view_facing(sim.yaw, sim.player) && !scripted_view;
            if look_free && !bench {
                #[cfg(target_os = "vita")]
                sim.input
                    .vita_look(preferences, elapsed, sim.yaw, sim.pitch);
                #[cfg(not(target_os = "vita"))]
                if crate::replay::input::cross() {
                    sim.input
                        .vita_look(preferences, elapsed, sim.yaw, sim.pitch);
                } else {
                    let look = sim.input.look(preferences);
                    *sim.yaw -= look.x * dt * 2.5;
                    *sim.pitch += look.y * dt * 2.;
                }
            }
            if look_free && held!(KeyCode::Left) {
                *sim.yaw += dt * 1.3;
            }
            if look_free && held!(KeyCode::Right) {
                *sim.yaw -= dt * 1.3;
            }
            if look_free && held!(KeyCode::Up) {
                *sim.pitch += dt;
            }
            if look_free && held!(KeyCode::Down) {
                *sim.pitch -= dt;
            }
            *sim.pitch = if original {
                crate::input::original_pitch(*sim.pitch)
            } else {
                sim.pitch.clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2)
            };
            let forward = vec3(
                sim.yaw.cos() * sim.pitch.cos(),
                sim.yaw.sin() * sim.pitch.cos(),
                sim.pitch.sin(),
            );
            let right = vec3(sim.yaw.sin(), -sim.yaw.cos(), 0.);
            let mut movement = forward * sim.input.movement().y + right * sim.input.movement().x;
            if held!(KeyCode::W) {
                movement += forward;
            }
            if held!(KeyCode::S) {
                movement -= forward;
            }
            if held!(KeyCode::D) {
                movement += right;
            }
            if held!(KeyCode::A) {
                movement -= right;
            }
            if *sim.flying {
                sim.player.release_rope();
            }
            if *sim.flying && held!(KeyCode::E) {
                movement.z += 1.;
            }
            if *sim.flying && held!(KeyCode::Q) {
                movement.z -= 1.;
            }
            let speed = if held!(KeyCode::LeftShift) {
                800.
            } else {
                220.
            };
            if *sim.flying {
                *sim.pos += movement.normalize_or_zero() * speed * dt;
                sim.clock.pause();
            } else {
                // Looking up/down must not change walking speed or produce flight.
                let aim = vec3(
                    sim.yaw.cos() * sim.pitch.cos(),
                    sim.yaw.sin() * sim.pitch.cos(),
                    sim.pitch.sin(),
                );
                use crate::interaction::friendly::{use_owner, UseOwner};
                let shared_rope = sim.player.rope_prompt(&sim.world).is_some();
                let world_rope = sim
                    .interactions
                    .pandemonium
                    .as_ref()
                    .is_some_and(|p| p.prompt_for(&sim.world, sim.player).is_some());
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    scopes.frame("frame_interaction_search");
                }
                crate::spike_log::sim(crate::spike_log::Sim::Search);
                #[cfg(target_os = "vita")]
                {
                    scopes.frame("frame_interaction_search");
                    crate::frame_profile::set_owner(crate::frame_profile::Owner::InteractionSearch);
                }
                let talk = sim.interactions.resolve_conversation(
                    &sim.world,
                    sim.player.eye(),
                    aim,
                    &sim.story,
                    |name| {
                        sim.npcs
                            .talk_target(name, &sim.world, sim.player.eye(), aim)
                    },
                );
                let owner = use_owner(
                    sim.story.busy(),
                    sim.interactions.scripted(),
                    shared_rope,
                    world_rope,
                    talk.is_some(),
                    sim.interactions
                        .prompt(&sim.world, sim.player, aim)
                        .is_some(),
                );
                let use_pressed = pressed!(KeyCode::E);
                advance_dialogue = use_pressed && owner == UseOwner::Dialogue;
                let mut events = interaction::Events::default();
                if use_pressed && owner == UseOwner::Talk {
                    if let Some(talk) = talk {
                        if let Some(result) =
                            sim.interactions.start_conversation(talk, sim.story)
                        {
                            sim.npcs.begin_talk(talk.actor());
                            events.merge(result);
                        }
                    }
                }
                scopes.census(crate::phase_census::Region::Objects);
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    scopes.frame("frame_interactions");
                }
                crate::spike_log::sim(crate::spike_log::Sim::Interactions);
                #[cfg(target_os = "vita")]
                {
                    scopes.frame("frame_interactions");
                    crate::frame_profile::set_owner(crate::frame_profile::Owner::Interactions);
                }
                events.merge(sim.interactions.update(
                    world_dt,
                    map,
                    sim.world,
                    &sim.player,
                    aim,
                    use_pressed && owner == UseOwner::World,
                )?);
                if apply_world_hazard(sim.stats, sim.player, &events) {
                    hud_ops.push(HudOp::Announce("Hazard / Sanity lost".into()));
                }
                for event in events.story {
                    sim.story.trigger(&event);
                }
                pending_transition = events.transition.or(pending_transition.take());
                if let Some(message) = events.message {
                    hud_ops.push(HudOp::Announce(message.into()));
                }
                if let Some(sound) = events.sound {
                    audio_step.interaction_sound(sim.interactions, sound);
                }
                scopes.census(crate::phase_census::Region::Movers);
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    scopes.frame("frame_movers");
                }
                crate::spike_log::sim(crate::spike_log::Sim::Movers);
                #[cfg(target_os = "vita")]
                {
                    scopes.frame("frame_movers");
                    crate::frame_profile::set_owner(crate::frame_profile::Owner::None);
                    crate::phase_census::set_owner(crate::phase_census::Owner::Other);
                }
                let was_cinematic = sim.interactions.scripted();
                let mover_dt = if sim
                    .interactions
                    .levels
                    .iter()
                    .any(|s| s.ctl.ignores_watch())
                {
                    dt
                } else {
                    world_dt
                };
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                let _movers_companions = crate::sim_maps::timer("movers_companions_ns");
                sim.interactions
                    .companions_for_movers(&sim.npcs.companions());
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                drop(_movers_companions);
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                let _movers_targets = crate::sim_maps::timer("movers_targets_ns");
                let mover_targets = sim.npcs.targets();
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    drop(_movers_targets);
                    crate::sim_maps::count("movers_target_rows", mover_targets.len() as u64);
                }
                sim.interactions.actors_for_movers(&mover_targets);
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                if crate::sim_maps::probe::mover_replay_enabled() {
                    if let Some(s) = &sim.interactions.school2 {
                        crate::sim_maps::probe::mover_ride(s.moving_tops(), sim.player);
                    }
                }
                {
                    let _time = crate::sim_maps::timer("r26_movers_ns");
                    sim.interactions.advance_school(
                        mover_dt,
                        map,
                        sim.world,
                        sim.player,
                    )?;
                }
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                if crate::sim_maps::probe::mover_replay_enabled() {
                    crate::sim_maps::probe::record_movers(
                        &sim.interactions.transforms(),
                        &sim.world,
                        &sim.player,
                    );
                }
                scopes.census(crate::phase_census::Region::PlayerMovement);
                #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
                {
                    scopes.frame("frame_movement");
                }
                crate::spike_log::sim(crate::spike_log::Sim::Movement);
                #[cfg(target_os = "vita")]
                {
                    scopes.frame("frame_movement");
                    crate::frame_profile::set_owner(crate::frame_profile::Owner::Movement);
                    crate::phase_census::set_owner(crate::phase_census::Owner::Player);
                }
                let prepare_path =
                    crate::phase_census::span(crate::phase_census::Region::PlayerPrepare);
                crate::phase_census::count_under(
                    crate::phase_census::Region::PlayerMovement,
                    crate::phase_census::Counter::PlayerPrepare,
                    1,
                );
                if was_cinematic && !sim.interactions.scripted() {
                    *sim.yaw = sim.player.script_facing;
                    *sim.pitch = 0.;
                    sim.clock.pause();
                    *sim.spawn_landing = true;
                }
                let before_feet = sim.player.feet;
                let before_water = sim.player.immersion;
                let before_drowning = sim.player.breath.hits;
                let before_air_warning = sim.player.breath.warning_age().is_some();
                sim.stats.prepare_player(sim.player);
                sim.player.set_gait_context(*sim.yaw, *sim.pitch, sim.stats.equipped(), sim.alice.gait_clips());
                sim.player.locked_view_yaw = original.then_some(*sim.yaw);
                let before_grounded = sim.player.grounded;
                // A supported spawn has already landed before its first tick.
                // Its first later fall must receive ordinary fall damage.
                if before_grounded {
                    *sim.spawn_landing = false;
                }
                sim.interactions
                    .prepare_player(sim.stats, sim.player);
                let before_jumps = sim.player.jumps;
                let before_landings = sim.player.landings;
                let before_fall = sim.player.velocity.z;
                let flat = vec2(sim.yaw.cos(), sim.yaw.sin());
                let right = vec2(sim.yaw.sin(), -sim.yaw.cos());
                let stick = if sim.player.uses_retail_motion() {
                    crate::movement::square_stick(sim.input.movement())
                } else {
                    sim.input.movement()
                };
                let mut wish = flat * stick.y + right * stick.x;
                if held!(KeyCode::W) {
                    wish += flat;
                }
                if held!(KeyCode::S) {
                    wish -= flat;
                }
                if held!(KeyCode::D) {
                    wish += right;
                }
                if held!(KeyCode::A) {
                    wish -= right;
                }
                let mut control = Controls {
                    use_pressed: use_pressed
                        && matches!(owner, UseOwner::SharedRope | UseOwner::Traversal),
                    use_held: held!(KeyCode::E) && !matches!(owner, UseOwner::Dialogue | UseOwner::None),
                    wish,
                    swim: movement.clamp_length_max(1.),
                    rise: f32::from(held!(KeyCode::Space)) - f32::from(held!(KeyCode::LeftControl)),
                    jump: !overlay_before && pressed!(KeyCode::Space),
                    run: sim.input.running(preferences, held!(KeyCode::LeftShift)),
                };
                #[cfg(target_os = "vita")]
                if bench {
                    control = Controls::default();
                }
                sim.interactions.filter_level_controls(&mut control);
                drop(prepare_path);
                let mut control_hooks = Some(crate::phase_census::span(
                    crate::phase_census::Region::PlayerHooks,
                ));
                crate::phase_census::count_under(
                    crate::phase_census::Region::PlayerMovement,
                    crate::phase_census::Counter::PlayerHooks,
                    1,
                );
                let controlled = sim
                    .interactions
                    .pandemonium
                    .as_mut()
                    .is_some_and(|p| p.control(world_dt, &sim.world, sim.player, control));
                if !controlled
                    && !scripted_view
                    && !sim.interactions.scripted()
                    && !sim
                        .interactions
                        .duchess
                        .as_ref()
                        .is_some_and(|d| d.controlled())
                    && !sim
                        .interactions
                        .school
                        .as_ref()
                        .is_some_and(|s| s.cinematic())
                    && !sim.interactions.levels_controlled()
                {
                    if sim.alice.ice_locked() {
                        control = Controls::default();
                        sim.player.velocity = Vec3::ZERO;
                    }
                    if sim.alice.attack_movement_locked() || sim.stats.pain_locks_movement() {
                        control = Controls::default();
                    }
                    drop(control_hooks.take());
                    sim.world.set_weapon_obstacles(sim.alice.ice_targets());
                    publish_actor_bodies(sim, false);
                    #[cfg(feature = "vita_renderer")]
                    if let Some(route) = route_control {
                        sim.clock
                            .advance_route(elapsed as f64, &sim.world, sim.player, |p| {
                                route.control(&sim.world, p, sim.yaw, sim.pitch)
                            });
                    } else {
                        sim.clock
                            .advance(elapsed as f64, &sim.world, sim.player, control);
                    }
                    #[cfg(not(feature = "vita_renderer"))]
                    sim.clock
                        .advance(elapsed as f64, &sim.world, sim.player, control);
                }
                drop(control_hooks);
                *sim.pos = sim.player.eye();
                let jumped = sim.player.jumps > before_jumps && !sim.player.running_launch;
                let landed = !sim.player.uses_retail_motion()
                    && sim.player.landings > before_landings && before_fall < -90.;
                // A run clip, whoever selected it, owns the feet through its
                // TIKI frame sounds; the distance fallback only covers walks.
                let fallback_feet = sim.player.grounded
                    && before_grounded
                    && sim.player.immersion.level == 0
                    && !crate::audio::footstep::clip_owns_feet(
                        sim.player.gait_pose().map(|(clip, _)| clip),
                        sim.input.running(preferences, held!(KeyCode::LeftShift)),
                    );
                let step = audio_step
                    .feet
                    .advance(
                        (sim.player.feet - before_feet).truncate().length(),
                        fallback_feet,
                        jumped || landed,
                    )
                    .map(|foot| crate::audio::footstep::Step {
                        foot,
                        surface: crate::audio::footstep::select(footstep_floor(
                            &sim.world,
                            sim.player.feet,
                        )),
                    });
                audio_step.ops.push(AudioOp::Movement { step, jumped, landed });
                audio_step.ops.push(AudioOp::Water {
                    dt,
                    before: before_water.level,
                    now: sim.player.immersion.level,
                    speed: sim.player.velocity.length(),
                });
                // Water entry: the splash sound's moment also spawns the
                // `fx_splashsmall` crown and drops (player routine 0x100b6ee0).
                if before_water.level == 0 && sim.player.immersion.level > 0 {
                    sim.alice.queue_burst(crate::bursts::Request::Spawn { kind: crate::bursts::Kind::Splash, at: sim.player.feet });
                }
                if before_water.level < 2 && sim.player.immersion.level >= 2 {
                    hud_ops.push(HudOp::Announce(
                        "Swimming / Space rise / Ctrl dive / look and W to swim".into(),
                    ));
                }
                sim.stats.damage_context(sim.alice.facing(), sim.player.immersion, sim.world.liquid_at(sim.player.feet));
                let mut liquid_damage = 0.;
                for (kind, amount) in sim.player.take_liquid_hits() {
                    liquid_damage += amount;
                    sim.stats.liquid_damage(amount, kind);
                }
                if sim.player.breath.hits != before_drowning {
                    audio_step.effect("sound/character/alice/choke1.wav", None);
                }
                if !before_air_warning
                    && sim.player.breath.warning_age().is_some()
                    && sim.player.immersion.level == 3
                    && sim.stats.alive()
                {
                    audio_step.effect("sound/character/alice/choke2.wav", None);
                }
                if liquid_damage > 0. && before_water.kind != sim.player.immersion.kind {
                    hud_ops.push(HudOp::Announce("Harmful liquid / Sanity lost".into()));
                }
                if sim.player.landings > before_landings {
                    let lost = if *sim.spawn_landing {
                        0.
                    } else {
                        sim.stats.fall_event(sim.player.landing_event)
                    };
                    *sim.spawn_landing = false;
                    if lost > 0. {
                        hud_ops.push(HudOp::Announce(
                            format!("Hard landing / -{lost:.0} Sanity").into(),
                        ));
                    }
                }
                sim.hints.sync(&sim.interactions);
                sim.hints.observe(before_feet, sim.player.feet);
                let events = sim.interactions.triggers(dt, before_feet, sim.player.feet);
                for event in &events.story {
                    sim.story.trigger(event);
                }
                if apply_world_hazard(sim.stats, sim.player, &events) {
                    hud_ops.push(HudOp::Announce("Hazard / Sanity lost".into()));
                }
                if let Some(message) = events.message {
                    hud_ops.push(HudOp::Announce(message.into()));
                }
                if let Some(sound) = events.sound {
                    audio_step.effect(sound, None);
                }
                if sim.player.in_fatal_fall() {
                    pending_transition = None;
                } else if sim.stats.alive() {
                    pending_transition = events.transition.or(pending_transition.take());
                    if let Some((feet, angle)) = events.teleport {
                        if sim.world.body_clear(feet) {
                            *sim.player = Player::new(feet);
                            *sim.yaw = angle;
                            *sim.pos = sim.player.eye();
                            art_ops.push(ArtOp::RetireAliceBody);
                            sim.alice.clear_water();
                            art_ops.push(ArtOp::ResetWaterEmitter);
                            sync_water(sim, art_ops);
                            sim.alice.reset(&sim.player, *sim.yaw);
                            art_ops.push(ArtOp::ClearAliceEffects);
                            sim.follow_camera.reset();
                            sim.camera_handoff.reset();
                            sim.clock.pause();
                            *sim.spawn_landing = true;
                            sim.recovery.clear();
                            hud_ops.push(HudOp::Announce("Teleported".into()));
                        } else {
                            hud_ops
                                .push(HudOp::Announce("Teleport destination is obstructed".into()));
                        }
                    }
                }
                if !in_transport && !sim.player.in_fatal_fall()
                    && recovery::outside_world(&sim.world, sim.player.feet)
                {
                    sim.stats.damage(10000.);
                    pending_transition = None;
                    hud_ops.push(HudOp::Announce(
                        "Lost beyond the level / Enter to retry".into(),
                    ));
                }
                if sim.stats.alive() && !sim.player.in_fatal_fall() {
                    let dice_before = sim.stats.copies(6);
                    let rage_before = sim.stats.powers.rage;
                    if let Some(s) = &mut sim.interactions.school {
                        let e = s.collect_secret(sim.stats, sim.player.feet, &sim.world);
                        if let Some(m) = e.message {
                            hud_ops.push(HudOp::Announce(m.into()));
                        }
                        for event in e.story {
                            sim.story.trigger(&event);
                        }
                    }
                    for message in inventory::collect_with(
                        sim.stats,
                        &sim.pickups,
                        sim.player.feet,
                        &sim.world,
                        |item| {
                            art_ops.push(ArtOp::PickupCollected {
                                item: item.clone(),
                                clock: *sim.pickup_clock,
                            })
                        },
                    ) {
                        hud_ops.push(HudOp::Announce(message.into()));
                    }
                    if sim.stats.copies(6) > dice_before {
                        sim.story.trigger("dice_cat");
                    }
                    if sim.stats.powers.rage > rage_before {
                        audio_step.effect("sound/item/ragebox/ragebox_pickup.wav", None);
                    }
                    if sim.player.script_motion == 0 {
                        sim.recovery
                            .observe(&sim.world, &sim.interactions, &sim.player, *sim.yaw);
                    }
                }
            }
        }
        let story_active = !*sim.paused
            && !menu
            && !inventory_menu
            && !console_input
            && focused
            && !*sim.flying
            && sim.stats.alive()
            && !sim.player.in_fatal_fall();
        if simulate {
            scopes.census(crate::phase_census::Region::StoryWeapons);
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            {
                scopes.frame("frame_story");
            }
            crate::spike_log::sim(crate::spike_log::Sim::Story);
            #[cfg(target_os = "vita")]
            {
                scopes.frame("frame_story");
                crate::frame_profile::set_owner(crate::frame_profile::Owner::None);
                crate::phase_census::set_owner(crate::phase_census::Owner::Other);
            }
            sim.hints.sync(&sim.interactions);
            if (summon_cat || (story_active && pressed!(KeyCode::C))) && !in_transport {
                let outcome = if !sim.stats.alive() || *sim.flying {
                    Err("Return to walking and retry before summoning Cheshire.")
                } else {
                    sim.hints.summon(
                        sim.story,
                        &sim.world,
                        sim.player.feet,
                        *sim.yaw,
                        sim.player.swimming,
                    )
                };
                match outcome {
                    Ok(()) => {
                        if sim.hints.visible() {
                            audio_step.effect("sound/character/cheshire_cat/appear.wav", None);
                        }
                        console.close = true;
                    }
                    Err(message) => {
                        hud_ops.push(HudOp::Announce(message.into()));
                        if summon_cat {
                            console.message = Some(message);
                        }
                    }
                }
            }
            sim.interactions
                .sync_pickups(&sim.stats, sim.pickups, sim.story);
            if let Some(b) = &mut sim.interactions.beyond {
                b.bind_rage_player(sim.player, sim.alice.facing());
            }
            let story_ready = sim.interactions.prepare_story(sim.story);
            if let Some(request) = sim.story.update(
                if story_active && story_ready && sim.hints.prepare_story(&sim.story) {
                    elapsed
                } else {
                    0.
                },
                advance_dialogue,
            ) {
                audio_step.ops.push(AudioOp::Voice(request));
            }
            sim.interactions.sync_cinematic_story(&sim.story);
            sim.hints.sync(&sim.interactions);
            if sim
                .hints
                .update(if story_active { dt } else { 0. }, sim.story.hint_active())
            {
                audio_step.effect("sound/character/cheshire_cat/disappear.wav", None);
            }
            for event in sim.story.take_completed() {
                let effects = sim.interactions.completed_dialogue(&event);
                if let Some(message) = effects.message {
                    hud_ops.push(HudOp::Announce(message.into()));
                }
                if let Some(sound) = effects.sound {
                    audio_step.effect(sound, None);
                }
            }
            // The school updates here, earlier than the other combat owners.
            if sim.interactions.school2.is_some() { publish_actor_bodies(sim, true); }
            if let Some(s) = &mut sim.interactions.school2 {
                s.summon(sim.alice.ally_target());
                s.notarget(
                    sim.stats.ignores_alice()
                        || sim
                            .interactions
                            .school
                            .as_ref()
                            .is_some_and(|s| s.cinematic()),
                );
                let (events, feedback) = s.update(
                    if story_active { world_dt } else { 0. },
                    &sim.world,
                    sim.player.feet,
                    sim.story.busy(),
                );
                sim.stats.school_items = s.quest.items.clone();
                for &hit in &feedback.summon_hits {
                    sim.alice.hit_summon(hit);
                }
                enemy_damage(sim.stats, sim.alice, sim.player.feet, &feedback);
                if feedback.will_drain > 0. {
                    sim.stats
                        .spend_will(feedback.will_drain.min(sim.stats.will()));
                }
                sim.player.knockback(feedback.impulse);
                for event in events.story {
                    sim.story.trigger(&event);
                }
                audio_step.feedback(feedback);
                if let Some(sound) = events.sound {
                    audio_step.effect(sound, None);
                }
                if let Some(message) = events.message {
                    hud_ops.push(HudOp::Announce(message.into()));
                }
            }
            if let Some(s) = &mut sim.interactions.school {
                s.sync_inventory(sim.stats);
            }
            if let Some(d) = &mut sim.interactions.duchess {
                if story_active && sim.stats.alive() {
                    if let Some(target) = d.target() {
                        d.threatened(sim.alice.threatens(&sim.world, target));
                    }
                }
                let before_stage = d.state.stage;
                d.state.notarget = sim.stats.ignores_alice();
                d.state.opponents.summon = sim.alice.ally_target();
                let f = d.update(
                    if story_active { world_dt } else { 0. },
                    &sim.world,
                    sim.player,
                    sim.stats,
                    sim.story,
                );
                for &hit in &f.summon_hits {
                    sim.alice.hit_summon(hit);
                }
                enemy_damage(sim.stats, sim.alice, sim.player.feet, &f);
                sim.player.knockback(f.impulse);
                audio_step.feedback(f);
                if before_stage == crate::duchess::Stage::Waiting && d.cinematic() {
                    sim.recovery.clear();
                }
                if in_transport && !d.cinematic() {
                    *sim.yaw = sim.player.script_facing;
                    *sim.pitch = 0.;
                    sim.clock.pause();
                    *sim.spawn_landing = true;
                }
                *sim.pos = sim.player.eye();
            }
        }
        // The host control reaches the same owner continuation as an
        // authored checkpoint without adding a pre-hop fence.
        let due = if simulate && force_checkpoint {
            Due::Checkpoint
        } else if simulate {
            step_due(
                saves_writable,
                story_active,
                *sim.post_game,
                sim.interactions,
                sim.story,
                &mut pending_transition,
                host_natural_exit,
            )
        } else {
            Due::None
        };
        Ok((story_active, due))
    })();
    step.advance_dialogue = advance_dialogue;
    step.pending_transition = pending_transition;
    result
}

pub(super) fn step_b(
    mut job: StepJob, input: StepBInput, scopes: &mut StepScopes,
) -> (StepJob, StepView) {
    let StepBInput {
        story_active,
        dispatched,
        map_name,
        preferences,
        aspect,
        handoff_pose,
        loot_visit,
        loot_before,
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        frame,
        #[cfg(target_os = "vita")]
        bench_camera,
    } = input;
    let view = step_b_in_place(
        job.stamp,
        &mut job.sim.borrow_step(),
        &mut job.locals,
        &mut job.art_ops,
        &mut job.hud_ops,
        &mut job.audio_step,
        StepBInput {
            story_active,
            dispatched,
            map_name: &map_name,
            preferences: &preferences,
            aspect,
            handoff_pose: handoff_pose.as_ref(),
            loot_visit,
            loot_before,
            #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
            frame,
            #[cfg(target_os = "vita")]
            bench_camera,
        },
        scopes,
    );
    (job, view)
}

/// Particles, combat, camera and listener commands at their original serial cut.
pub(super) fn step_b_in_place(
    stamp: crate::sim_pipeline::Stamp,
    sim: &mut StepState<'_>,
    step: &mut StepLocals,
    art_ops: &mut Vec<ArtOp>,
    hud_ops: &mut Vec<HudOp>,
    audio_step: &mut AudioStep,
    input: StepBInput<&str, &crate::preferences::Preferences, &crate::cinematic::ActorPose>,
    scopes: &mut StepScopes,
) -> StepView {
    let StepLocals {
        simulate,
        menu,
        inventory_menu,
        console_input,
        focused,
        pause_menu_audio,
        elapsed,
        dt,
        world_dt,
        power_before,
        ..
    } = *step;
    let StepBInput {
        story_active,
        dispatched,
        map_name,
        preferences,
        aspect,
        handoff_pose,
        loot_visit,
        loot_before,
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        frame,
        #[cfg(target_os = "vita")]
        bench_camera,
    } = input;
    let loot_visit = loot_visit.as_str();
    let loot_before = loot_before.as_slice();
    macro_rules! held {
        ($key:expr) => {
            focused && !console_input && sim.input.key(preferences, $key, false)
        };
    }
    scopes.census(crate::phase_census::Region::Particles);
    if simulate {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            scopes.frame("frame_particles");
        }
        crate::spike_log::sim(crate::spike_log::Sim::Particles);
        #[cfg(target_os = "vita")]
        {
            scopes.frame("frame_particles");
            crate::frame_profile::set_owner(crate::frame_profile::Owner::None);
            crate::phase_census::set_owner(crate::phase_census::Owner::Other);
        }
        if !*sim.paused && !menu && !inventory_menu && !console_input && focused && sim.stats.alive()
        {
            *sim.environment_clock += world_dt;
            {
                #[cfg(target_os = "vita")]
                let _hotspot = crate::frame_profile::span("steam_animate");
                sim.steam.animate(*sim.environment_clock);
            }
            if sim
                .interactions
                .school
                .as_ref()
                .is_some_and(|s| s.theatre_finished())
            {
                sim.steam.stop();
            }
            {
                #[cfg(target_os = "vita")]
                let _hotspot = crate::frame_profile::span("steam_sync");
                sim.steam.sync(&sim.interactions.event_world);
            }
            if let Some(v) = &sim.interactions.village {
                {
                    #[cfg(target_os = "vita")]
                    let _hotspot = crate::frame_profile::span("village_particle_bindings");
                    v.place_particles(sim.steam);
                }
            }
            if let Some(p) = &sim.interactions.pandemonium {
                p.gate_particles(sim.steam);
            }
            sim.interactions.place_level_particles(sim.steam);
            sim.steam.update_clocks(dt, world_dt, *sim.pos, &sim.world);
        }
    } // simulation: particles
    scopes.census(crate::phase_census::Region::StoryWeapons);
    crate::spike_log::sim(crate::spike_log::Sim::Combat);
    #[cfg(target_os = "vita")]
    if simulate {
        scopes.frame("frame_combat");
        crate::frame_profile::set_owner(crate::frame_profile::Owner::Combat);
    }
    // Scene controllers may finish during movement, dialogue or boss updates.
    // Resolve the handoff once, after all three, before animation/aim/rendering.
    let still_scripted = sim.interactions.scripted()
        || sim
            .interactions
            .duchess
            .as_ref()
            .is_some_and(|d| d.cinematic())
        || sim
            .interactions
            .school
            .as_ref()
            .and_then(|s| s.return_visit.as_ref())
            .is_some_and(|s| s.camera().is_some());
    if simulate && sim.camera_handoff.was_scripted() && !still_scripted {
        if handoff_pose.is_some() {
            assert!(!dispatched, "dispatched step consumed a draw-produced handoff pose");
        }
        if !*sim.third_person {
            sim.camera_handoff.skip();
        }
        *sim.yaw = sim.player.script_facing;
        *sim.pitch = 0.;
        *sim.pos = sim.player.eye();
        sim.clock.pause();
        *sim.spawn_landing = true;
        step.weapon_click = None;
        sim.weapon_buttons.block();
        sim.alice
            .resume_scene(&sim.player, *sim.yaw, handoff_pose);
    }
    let direction = vec3(
        sim.yaw.cos() * sim.pitch.cos(),
        sim.yaw.sin() * sim.pitch.cos(),
        sim.pitch.sin(),
    );
    let active = !*sim.paused
        && !menu
        && !inventory_menu
        && !console_input
        && focused
        && !*sim.flying
        && sim.stats.alive()
        && !sim.player.in_fatal_fall();
    if active && simulate {
        *sim.played = true;
        sim.stats.update_for_visit(dt, loot_visit);
        *sim.pickup_clock += dt;
    }
    // Keep conversation participants safe while listening. Exploration continues;
    // enemies and attacks resume after the conversation.
    let pand_cinematic = sim
        .interactions
        .duchess
        .as_ref()
        .is_some_and(|d| d.cinematic())
        || sim.interactions.scripted();
    if simulate {
        if sim.story.busy()
            || pand_cinematic
            || sim
                .interactions
                .school
                .as_ref()
                .is_some_and(|s| s.cinematic())
        {
            step.weapon_click = None;
            sim.weapon_buttons.block();
            sim.alice.cancel_weapon_action();
            sim.alice.dismiss_summon();
        }
        if *sim.flying {
            sim.alice.cancel_weapon_action();
        }
        if sim
            .interactions
            .levels
            .iter()
            .any(|s| s.ctl.dismiss_summons())
        {
            sim.alice.dismiss_summon();
        }
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            scopes.frame("frame_combat");
        }
        crate::spike_log::sim(crate::spike_log::Sim::Encounters);
        #[cfg(target_os = "vita")]
        {
            scopes.frame("frame_combat");
            crate::frame_profile::set_owner(crate::frame_profile::Owner::Combat);
        }
        sim.interactions.activate_enemies();
        publish_actor_bodies(sim, true);
        let scripted_motion = sim.interactions.scripted();
        if let Some(s) = &mut sim.interactions.encounters {
            s.summon(sim.alice.ally_target());
            s.notarget(
                sim.stats.ignores_alice()
                    || sim
                        .interactions
                        .school
                        .as_ref()
                        .is_some_and(|s| s.cinematic()),
            );
            let f = s.update(
                if active
                    && !sim.story.busy()
                    && !sim
                        .interactions
                        .school
                        .as_ref()
                        .is_some_and(|s| s.cinematic())
                    && !scripted_motion
                {
                    world_dt
                } else {
                    0.
                },
                &sim.world,
                sim.player.eye(),
            );
            for &hit in &f.summon_hits {
                sim.alice.hit_summon(hit);
            }
            enemy_damage(sim.stats, sim.alice, sim.player.feet, &f);
            sim.player.knockback(f.impulse);
            audio_step.feedback(f);
        }
        crate::spike_log::sim(crate::spike_log::Sim::Levels);
        if sim.interactions.has_level_combat() {
            // Pool's scene-owned ants and registered controllers share the route's combat hook.
            let notarget = sim.stats.ignores_alice();
            let summon = sim.alice.ally_target();
            let dt = if active
                && !sim.story.busy()
                && !sim
                    .interactions
                    .school
                    .as_ref()
                    .is_some_and(|s| s.cinematic())
                && !scripted_motion
            {
                if sim
                    .interactions
                    .levels
                    .iter()
                    .any(|s| s.ctl.ignores_watch())
                {
                    dt
                } else {
                    world_dt
                }
            } else {
                0.
            };
            let threatens = |t: &crate::combat::Target| sim.alice.threatens(&sim.world, *t);
            let f = sim.interactions.levels_step(&mut crate::level::Combat {
                dt,
                world: &sim.world,
                player: sim.player,
                stats: sim.stats,
                story: sim.story,
                notarget,
                summon,
                threatens: &threatens,
            });
            for &hit in &f.summon_hits {
                sim.alice.hit_summon(hit);
            }
            enemy_damage(sim.stats, sim.alice, sim.player.feet, &f);
            sim.player.knockback(f.impulse);
            audio_step.feedback(f);
        }
        crate::spike_log::sim(crate::spike_log::Sim::Npcs);
        sim.npcs.summon(sim.alice.ally_target());
        sim.npcs.victim_health(crate::snark::VictimHealth {
            alice: Some(sim.stats.sanity()),
            summon: sim.alice.summon_health(),
        });
        sim.npcs.activate_levels(&sim.interactions.levels);
        sim.npcs.notarget(sim.stats.ignores_alice());
        if active && !sim.story.busy() && !sim.interactions.scripted() && world_dt > 0. {
            sim.npcs
                .chess_threats(|t| sim.alice.threatens(&sim.world, *t));
        }
        sim.npcs.level_patrols(&sim.interactions.levels);
        publish_actor_bodies(sim, true);
        let feedback = sim.npcs.update(
            if active
                && !sim.story.busy()
                && !sim
                    .interactions
                    .school
                    .as_ref()
                    .is_some_and(|s| s.cinematic())
                && !sim.interactions.scripted()
            {
                world_dt
            } else {
                0.
            },
            &sim.world,
            sim.player.eye(),
        );
        crate::spike_log::sim(crate::spike_log::Sim::CombatRest);
        sim.alice
            .story_pose(&sim.story, if story_active { dt } else { 0. });
        sim.npcs.story_pose(
            &sim.story,
            if active { world_dt } else { 0. },
            &sim.world,
            sim.player.eye(),
        );
        if let Some(v) = &sim.interactions.village {
            v.cinema.apply_npc_sim(sim.npcs);
        }
        for &hit in &feedback.summon_hits {
            sim.alice.hit_summon(hit);
        }
        enemy_damage(sim.stats, sim.alice, sim.player.feet, &feedback);
        if feedback.will_drain > 0. {
            sim.stats
                .spend_will(feedback.will_drain.min(sim.stats.will()));
        }
        sim.player.knockback(feedback.impulse);
        if feedback.damage > 0. {
            println!(
                "Guard struck Alice: {} damage, {} sanity",
                feedback.damage,
                sim.stats.sanity()
            );
            hud_ops.push(HudOp::Announce("Card guard struck you".into()));
        }
        audio_step.feedback(feedback);
        if sim.player.script_motion > 0
            || sim.player.ledge.is_some()
            || sim.interactions.level_blocks_weapons()
        {
            step.weapon_click = None;
            sim.weapon_buttons.block();
        }
        if !sim.stats.alive() || sim.player.in_fatal_fall() {
            if sim.alice.die() {
                art_ops.push(ArtOp::ClearAliceEffects);
            }
        }
    } // simulation: combat, encounters and NPC poses
    let death_animation = (!sim.stats.alive() || sim.player.in_fatal_fall())
        && focused && !*sim.paused && !menu && !inventory_menu && !console_input;
    if simulate && death_animation && sim.player.in_fatal_fall() {
        advance_world_fall(sim.stats, sim.player, &sim.world, dt);
        *sim.pos = sim.player.eye();
    }
    crate::spike_log::sim(crate::spike_log::Sim::Alice);
    #[cfg(target_os = "vita")]
    if simulate {
        scopes.frame("frame_alice");
        crate::frame_profile::set_owner(crate::frame_profile::Owner::Alice);
    }
    let mut targets = if sim.story.busy() {
        Vec::new()
    } else {
        sim.npcs.targets()
    };
    if !sim.story.busy() {
        if sim.stats.equipped() == Some(2) || sim.alice.croquet_contacts() {
            targets.extend(sim.npcs.mallet_contacts());
        }
        if let Some(t) = sim.interactions.duchess.as_ref().and_then(|d| d.target()) {
            targets.push(t);
        }
        if let Some(summon) = sim.alice.summon_target() {
            targets.push(summon);
        }
        targets.extend(sim.interactions.shot_targets());
        if let Some(s) = &sim.interactions.encounters {
            targets.extend(s.targets());
        }
        if let Some(s) = &sim.interactions.school2 {
            targets.extend(s.targets());
        }
        targets.extend(sim.interactions.levels_targets());
    }
    targets.extend(sim.alice.ice_targets());
    if simulate {
        sim.alice.world_time(dt, world_dt);
        sim.alice.notarget(sim.stats.ignores_alice());
        sync_water(sim, art_ops);
        sim.player.locked_view_yaw = (preferences.controls == crate::preferences::ControlMode::Original)
            .then_some(*sim.yaw);
        let ice_occupants = |summon| sim.interactions.ice_wall_occupants(
            sim.player.feet,
            sim.npcs.ice_wall_occupants(map_name, sim.entry_spawn.as_deref()),
            summon,
        );
        let weapon_sounds = sim.alice.update_with_ice_occupants(
            if (active && !pand_cinematic) || death_animation {
                dt
            } else {
                0.
            },
            &sim.player,
            sim.input.running(preferences, held!(KeyCode::LeftShift)),
            character::WeaponInput {
                dice: sim.stats.copies(6),
                first_person: !*sim.third_person && !*sim.flying,
                selected: sim.stats.equipped().unwrap_or(crate::weapons::UNARMED),
                click: step.weapon_click,
                aim: direction,
            },
            &crate::combat::Context {
                world: &sim.world,
                targets: &targets,
            },
            Some(sim.stats),
            Some(&ice_occupants),
        );
        let recoil = sim.alice.take_blunderbuss_recoil();
        if recoil != Vec3::ZERO {
            let hit = sim.world.body_trace(sim.player.feet, sim.player.feet + recoil);
            if !hit.start_solid {
                sim.player.feet += recoil * hit.fraction;
            }
        }
        if let Some(message) = sim.alice.take_weapon_notice() {
            hud_ops.push(HudOp::Announce(message.into()));
        }
        let mut actor_contacts = false;
        for contact in sim.alice.take_contacts() {
            use crate::combat::HitOutcome;
            let mut hit = contact.hit();
            hit.damage = sim.stats.weapon_hit_amount(hit);
            // The dispatch below normalizes summoned damage kinds to their
            // means of death. The contact keeps the original attacker for scoring.
            let contact = crate::combat::Contact { damage: hit.damage, ..contact };
            if sim.alice.hit_ice(hit) {
                continue;
            }
            let hit_origin = targets
                .iter()
                .find(|t| t.id == hit.id)
                .map_or(sim.player.eye(), |t| t.center);
            if hit.id == crate::dice::ALICE {
                // `alice.tik` declares `bloodmodel blood_spray.tik`.
                if sim.stats.alive() {
                    let at = contact.point.unwrap_or(sim.player.feet + crate::collision::PLAYER_CENTER);
                    sim.alice.queue_burst(crate::bursts::Request::Blood {
                        victim: hit.id as u64, spray: crate::bursts::Kind::Blood, at, means: hit.kind,
                    });
                }
                sim.stats.weapon_damage(hit);
                sim.stats.kick_player(sim.player, hit);
                continue;
            }
            if hit.id == crate::dice::SUMMON {
                sim.alice.hit_summon(hit);
                continue;
            }
            actor_contacts = true;
            if hit.kind.is_demon() {
                sim.npcs.provoke_summon(hit.id);
                if let Some(s) = &mut sim.interactions.encounters {
                    s.provoke_summon(hit.id);
                }
                if let Some(s) = &mut sim.interactions.school2 {
                    s.provoke_summon(hit.id);
                }
                sim.interactions.levels_provoke_summon(hit.id);
                if hit.id == crate::duchess::ID {
                    if let Some(d) = &mut sim.interactions.duchess {
                        d.state.opponents.demon = true;
                    }
                }
                hit.kind = hit.kind.means();
            }
            let delivered = crate::combat::Contact { kind: hit.kind, ..contact };
            // Only a live, traceable victim bleeds: a corpse is not in `targets`.
            // Every owner names the stock model behind the id; NPCs carry it parsed.
            let spray = targets.iter().any(|t| t.id == hit.id).then(|| {
                sim.interactions.blood_model(hit.id).and_then(crate::bursts::spray_of)
                    .or_else(|| sim.npcs.blood_model(hit.id))
            }).flatten();
            let blood = crate::bursts::Request::Blood {
                victim: hit.id as u64, spray: spray.unwrap_or(crate::bursts::Kind::Blood),
                at: contact.point.unwrap_or(hit_origin), means: hit.kind,
            };
            let score = |alice: &mut character::AliceSim, audio_step: &mut AudioStep, outcome: &HitOutcome| {
                audio_step.alice_inflicted_pain(&contact, outcome);
                if let Some(sound) = outcome.sound {
                    audio_step.effect(sound, Some(hit_origin));
                }
                // Blood marks damage the owner accepted: no spray for a block or a refused hit.
                if spray.is_some() && outcome.accepted > 0. {
                    alice.queue_burst(blood);
                }
            };
            if hit.id == crate::duchess::ID {
                // A projectile still in flight after Alice dies must not lock retry in a defeat cinematic.
                if !sim.stats.alive() {
                    continue;
                }
                if let Some(outcome) = sim.interactions.duchess.as_mut().map(|d| d.hit_outcome(hit.damage)) {
                    score(sim.alice, audio_step, &outcome);
                }
                continue;
            }
            // Each registration's exact hit range comes before the `>= encounters::BASE`
            // catch-all below, which would otherwise swallow every registry id.
            // Same order as `Interactions::hit_level`: Pool's ants, then the registry.
            let level = match sim.interactions.pool.as_mut().and_then(|p| p.hit(hit)) {
                Some(sound) => Some(HitOutcome::from_sound(hit.damage, sound)),
                None => crate::level::hit_outcome(&mut sim.interactions.levels, &delivered),
            };
            if let Some(outcome) = level {
                score(sim.alice, audio_step, &outcome);
                continue;
            }
            if hit.id >= crate::encounters::BASE {
                if let Some(sound) = sim
                    .interactions
                    .encounters
                    .as_mut()
                    .and_then(|s| s.hit(hit))
                {
                    score(sim.alice, audio_step, &HitOutcome::from_sound(hit.damage, Some(sound)));
                }
                continue;
            }
            if hit.id >= crate::interaction::SHOT_BASE {
                let e = sim.interactions.shoot(hit);
                if let Some(message) = e.message {
                    hud_ops.push(HudOp::Announce(message.into()));
                }
                if let Some(sound) = e.sound {
                    audio_step.effect(sound, Some(hit_origin));
                }
                sim.interactions.sync(sim.world);
                continue;
            }
            if hit.id >= crate::school2::ENEMY_BASE {
                if let Some(sound) = sim
                    .interactions
                    .school2
                    .as_mut()
                    .and_then(|s| s.hit_attack(hit))
                {
                    score(sim.alice, audio_step, &HitOutcome::from_sound(hit.damage, Some(sound)));
                }
                continue;
            }
            if let Some((message, sound)) = sim.npcs.hit(hit) {
                let outcome = npc_outcome(&message, sound, hit.damage);
                hud_ops.push(HudOp::Announce(message.into()));
                score(sim.alice, audio_step, &outcome);
            }
        }
        // A killed target stops blocking this frame, before the next player tick.
        if actor_contacts { publish_actor_bodies(sim, true); }
        sim.world.set_weapon_obstacles(sim.alice.ice_targets());
        if active && loot_visit == save::visit_key(map_name, sim.entry_spawn.as_deref()) {
            let mut after = sim.interactions.loot_sources();
            after.extend(sim.npcs.loot_sources());
            for message in crate::loot::tick_with(
                sim.stats,
                loot_visit,
                world_dt,
                loot_before,
                &after,
                sim.player.feet,
                &sim.world,
                |item| {
                    art_ops.push(ArtOp::PickupCollected {
                        item: item.clone(),
                        clock: *sim.pickup_clock,
                    })
                },
            ) {
                hud_ops.push(HudOp::Announce(message.into()));
                audio_step.effect("sound/item/essence/small/mtespu.wav", None);
            }
            if let Some(message) = sim.pickup_feedback.update(
                &sim.stats,
                &sim.pickups,
                loot_visit,
                sim.player.feet,
                &sim.world,
            ) {
                hud_ops.push(HudOp::Announce(message.into()));
            }
        }
        if sim.stats.active_power().map(|(k, _)| k) != power_before {
            if let Some((kind, _)) = sim.stats.active_power() {
                audio_step.effect(
                    match kind {
                        crate::powerups::Kind::Rage => "sound/item/ragebox/ragebox_power.wav",
                        crate::powerups::Kind::Tea => "sound/item/tea/powerup.wav",
                        crate::powerups::Kind::Glass => "sound/item/glass/powerup.wav",
                    },
                    None,
                );
                // `fx_lookingglass` `splash`: the glass poof round Alice.
                if kind == crate::powerups::Kind::Glass {
                    sim.alice.queue_burst(crate::bursts::Request::Spawn { kind: crate::bursts::Kind::GlassPoof, at: sim.player.feet });
                }
            }
        }
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            scopes.frame("frame_audio");
        }
        crate::spike_log::sim(crate::spike_log::Sim::Audio);
        #[cfg(target_os = "vita")]
        {
            scopes.frame("frame_audio");
            crate::frame_profile::set_owner(crate::frame_profile::Owner::None);
            crate::phase_census::set_owner(crate::phase_census::Owner::Other);
        }
        for sound in weapon_sounds {
            audio_step.effect(sound, None);
        }
        for (path, origin) in sim.alice.take_world_audio() {
            audio_step.effect(path, Some(origin));
        }
        audio_step.world(&sim.interactions, sim.alice.audio_loops());
        for cue in sim.alice.take_audio() {
            audio_step.ops.push(AudioOp::Animation(cue));
        }
        audio_step.ops.push(AudioOp::Player {
            sanity: sim.stats.sanity() as f32,
            swimming: sim.player.swimming,
            underwater: sim.player.immersion.level == 3,
            drowning: sim.player.immersion.level == 3 && sim.player.breath.remaining() <= 0.,
        });
        sim.alice.power_appearance(&sim.stats);
        sync_water(sim, art_ops);
    } // simulation: Alice, weapons and world audio
    let rage_scene = sim
        .interactions
        .beyond
        .as_ref()
        .and_then(|b| b.rage_scene());
    if let Some((time, finished)) = rage_scene.filter(|_| simulate) {
        sim.alice.rage_scene(time, finished, &sim.player);
    }
    scopes.census(crate::phase_census::Region::CameraScene);
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    {
        scopes.frame("frame_camera");
    }
    crate::spike_log::sim(crate::spike_log::Sim::Camera);
    #[cfg(target_os = "vita")]
    {
        scopes.frame("frame_camera");
        crate::frame_profile::set_owner(crate::frame_profile::Owner::Camera);
        crate::phase_census::set_owner(crate::phase_census::Owner::Camera);
    }
    let census_leaf = crate::phase_census::span(crate::phase_census::Region::CameraScripted);
    let mut pand_camera = sim.interactions.camera_after(
        sim.interactions
            .duchess
            .as_ref()
            .and_then(|d| d.camera(&sim.world))
            .or_else(|| {
                sim.interactions
                    .pandemonium
                    .as_ref()
                    .and_then(|p| p.camera())
            })
            .or_else(|| sim.interactions.pool.as_ref().and_then(|p| p.camera()))
            .or_else(|| {
                sim.interactions
                    .school
                    .as_ref()
                    .and_then(|s| s.scene_camera())
            })
            .or_else(|| {
                sim.interactions
                    .school2
                    .as_ref()
                    .and_then(|s| s.scene_camera())
            })
            .or_else(|| {
                sim.interactions
                    .beyond
                    .as_ref()
                    .and_then(|b| b.scene_camera_in(&sim.world))
            })
            .or_else(|| {
                sim.interactions
                    .fortress
                    .as_ref()
                    .and_then(|f| f.cinema.camera(&f.state.cinema))
            })
            .or_else(|| {
                sim.interactions
                    .village
                    .as_ref()
                    .and_then(|v| v.cinema.camera())
            }),
        &sim.world,
    );
    if let Some(camera) = pand_camera.filter(|_| {
        sim.interactions
            .pandemonium
            .as_ref()
            .is_some_and(|p| p.rail_camera_active())
    }) {
        pand_camera = Some(
            sim.rail_camera.rail(
                &sim.world,
                camera,
                &sim.interactions
                    .pandemonium
                    .as_ref()
                    .unwrap()
                    .rail_camera_ahead(),
                if active { dt } else { 0. },
            ),
        );
    } else {
        sim.rail_camera.reset();
    }
    let cinematic_camera = sim
        .interactions
        .school
        .as_ref()
        .and_then(|s| s.return_visit.as_ref())
        .and_then(|s| s.camera());
    let scripted_camera = pand_camera.or_else(|| {
        cinematic_camera.map(|(eye, target, _)| crate::cinematic::Camera::look(eye, target))
    });
    drop(census_leaf);
    let census_leaf = crate::phase_census::span(crate::phase_census::Region::CameraFollow);
    let original = preferences.controls == crate::preferences::ControlMode::Original;
    let (eye, aim, gameplay_alice) = (|| {
        #[cfg(target_os = "vita")]
        if let Some(pose) = bench_camera {
            return pose;
        }
        if *sim.third_person && !*sim.flying {
            sim.follow_camera.select_original(original);
            if original {
                return sim.follow_camera.update_original(
                    &sim.world,
                    sim.player.feet,
                    direction,
                    preferences.controls.camera_distance(preferences.camera_distance),
                    if active { dt } else { 0. },
                );
            }
            sim.follow_camera.update(
                &sim.world,
                sim.player.feet,
                direction,
                preferences.camera_distance,
                if active { dt } else { 0. },
            )
        } else {
            sim.follow_camera.reset();
            (*sim.pos, *sim.pos + direction, false)
        }
    })();
    drop(census_leaf);
    let census_leaf = crate::phase_census::span(crate::phase_census::Region::CameraHandoff);
    let fade = sim
        .interactions
        .fade_after(
            sim.interactions
                .village
                .as_ref()
                .map(|v| v.cinema.fade())
                .or_else(|| {
                    sim.interactions
                        .fortress
                        .as_ref()
                        .map(|f| f.cinema.fade(&f.state.cinema))
                })
                .or_else(|| {
                    sim.interactions
                        .pandemonium
                        .as_ref()
                        .map(|p| (p.fade_color(), p.fade()))
                })
                .or_else(|| sim.interactions.pool.as_ref().map(|p| p.fade()))
                .or_else(|| sim.interactions.beyond.as_ref().map(|b| b.scene_fade()))
                .or_else(|| sim.interactions.school.as_ref().map(|s| s.scene_fade()))
                .or_else(|| sim.interactions.school2.as_ref().map(|s| s.scene_fade())),
        )
        .map_or(Color::new(0., 0., 0., 0.), |(c, a)| Color { a, ..c });
    if scripted_camera.is_some() {
        sim.camera_handoff.return_duration(
            if sim
                .interactions
                .pool
                .as_ref()
                .is_some_and(|p| p.scene_id() == Some(crate::pool::cinema::ENTRY))
            {
                2.
            } else {
                0.45
            },
        );
    }
    let view = (|| {
        #[cfg(target_os = "vita")]
        if let Some((eye, target, _)) = bench_camera {
            return crate::cinematic::Camera::look(eye, target);
        }
        sim.camera_handoff.update(
            &sim.world,
            scripted_camera,
            crate::cinematic::Camera::look(eye, aim),
            fade,
            if active { dt } else { 0. },
        )
    })();
    // Retail earthquakes: the levels report their sources, the global state
    // draws the 20 Hz view-angle jitter. The eye does not move.
    let quake = sim.camera_handoff.quakes.step_camera(if active { dt } else { 0. }, |feed| {
        if let Some(pool) = sim.interactions.pool.as_ref() {
            pool.earthquakes(feed);
        }
        for s in sim.interactions.levels.iter() {
            s.ctl.earthquakes(feed);
        }
        sim.alice.earthquakes(feed, sim.player.feet);
    });
    // C4: publish the scene state the renderer will draw from in Phase 2.
    // Nothing below reads it for the picture yet.
    sim.camera_handoff.scene.publish(crate::camera::scene::Step {
        cinematic: sim.interactions.scripted(),
        scripted_camera: scripted_camera.is_some(),
        lens: sim.interactions.beyond.as_ref().and_then(|b| b.scene_lens()),
        fade: [fade.r, fade.g, fade.b, fade.a],
        shake: quake,
        dt: if active { dt } else { 0. },
    });
    let (camera, target) = (view.eye, view.target);
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    let (camera, target) = crate::sim_maps::probe::moving_view(frame, camera, target);
    #[cfg(target_os = "vita")]
    let (camera, target) = bench_camera.map_or((camera, target), |(eye, target, _)| (eye, target));
    let show_alice = !sim.interactions.level_hides_player()
        && if scripted_camera.is_some() {
            rage_scene.is_some_and(|(_, finished)| !finished)
                || (cinematic_camera.is_some_and(|(_, _, show)| show) && pand_camera.is_none())
        } else {
            gameplay_alice && camera.distance(sim.player.feet + Vec3::Z * 32.) > 30.
        };
    drop(census_leaf);
    #[cfg(not(target_os = "vita"))]
    if crate::camera::log_enabled() {
        crate::camera::log_step(
            &map_name.to_string(),
            sim.follow_camera,
            sim.player.feet,
            direction,
            camera,
            target,
            gameplay_alice,
            show_alice,
            &sim.camera_handoff.scene,
        );
    }
    let liquid_contents = if simulate {
        #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
        {
            scopes.frame("frame_audio_mix");
        }
        crate::spike_log::sim(crate::spike_log::Sim::AudioMix);
        #[cfg(target_os = "vita")]
        {
            scopes.frame("frame_audio_mix");
            crate::frame_profile::set_owner(crate::frame_profile::Owner::None);
            crate::phase_census::set_owner(crate::phase_census::Owner::Other);
        }
        let listen_direction = target - camera;
        let liquid_contents = sim.world.liquid_at(camera);
        audio_step.ops.push(AudioOp::Listen {
            listener: camera,
            submerged: liquid_contents != 0,
            dt: elapsed,
            world_dt,
            yaw: listen_direction.y.atan2(listen_direction.x),
            paused: console_input || menu || *sim.paused || inventory_menu || !focused,
            pause_menu_audio,
            voice_paused: !story_active,
        });
        liquid_contents
    } else {
        sim.world.liquid_at(camera)
    };
    let presentation =
        crate::presentation_input::PresentationInput::capture(liquid_contents, &sim.interactions);
    let up = pand_camera.map_or_else(|| crate::camera::gameplay_up(camera, target, *sim.yaw), |c| c.up);
    #[cfg(target_os = "vita")]
    let quake = if bench_camera.is_some() { Vec3::ZERO } else { quake };
    let (target, up) = crate::camera::quake::shaken(camera, target, up, quake);
    #[cfg(all(feature = "sim_maps_probe", not(target_os = "vita")))]
    let aspect = if crate::sim_maps::probe::enabled() { 960. / 544. } else { aspect };
    let aspect = crate::camera::viewport_aspect(aspect);
    let scene_fovy = sim
        .interactions
        .beyond
        .as_ref()
        .and_then(|b| b.scene_fovy(aspect))
        .or_else(|| {
            sim.interactions
                .levels
                .iter()
                .find_map(|s| s.ctl.scene_fovy(aspect))
        });
    let camera_out = CameraOut {
        position: camera,
        target,
        up,
        fovy: scene_fovy.unwrap_or_else(|| crate::camera::gameplay_fovy(aspect)),
        aspect,
        water_wave: liquid_contents & crate::collision::LIQUID_MASK != 0,
    };
    // Restore the pre-overlap census boundary: the transform capture keeps
    // billing to camera_transforms_ropes, under camera_scene, as it did
    // before the step owned it. Accounting only.
    let census_leaf = crate::phase_census::span(crate::phase_census::Region::CameraTransforms);
    let mut transforms = sim.interactions.transforms();
    transforms.extend(sim.world.traversal.transforms(&sim.player));
    drop(census_leaf);
    let dynamic = crate::render_snapshot::DynamicInput {
        alice_feet: sim.player.feet,
        alice_visible: show_alice
            && sim.player.fatal_fall_scale() > 0.
            && !sim
                .interactions
                .school
                .as_ref()
                .is_some_and(|s| s.cinematic()),
        alice_shadow: show_alice && sim.player.fatal_fall_scale() > 0. && sim.stats.invisible <= 0.,
        alice_ghost: sim.stats.invisible > 0.,
        alice_effects: show_alice,
        environment_clock: *sim.environment_clock,
        pickup_clock: *sim.pickup_clock,
        transforms,
        ..Default::default()
    };
    StepView {
        stamp,
        presentation,
        camera_out,
        dynamic,
        active,
        direction,
        targets,
        pand_cinematic,
        scripted_camera,
        show_alice,
        #[cfg(target_os = "vita")]
        gameplay_alice,
    }
}

fn sync_water(sim: &mut StepState<'_>, art_ops: &mut Vec<ArtOp>) {
    if sim.alice.water_appearance(&sim.player) {
        art_ops.push(ArtOp::ResetWaterEmitter);
    }
}

/// The cgame footstep trace (`0x300220f0`): a point trace 32 units down from
/// the feet, liquid contents at its end and 16 units above, and the shader
/// surface flags of the static face it hit. Only run on a due footstep.
fn footstep_floor(world: &crate::collision::World, feet: Vec3) -> crate::audio::footstep::Floor {
    use crate::audio::footstep::{Floor, TRACE_DEPTH, WADE_PROBE};
    let end = feet - Vec3::Z * TRACE_DEPTH;
    let trace = world.sweep(feet, end, Vec3::ZERO);
    if trace.start_solid || trace.fraction >= 1. {
        return Floor::default();
    }
    let at = feet.lerp(end, trace.fraction);
    Floor {
        hit: true,
        contents: world.liquid_at(at),
        contents_above: world.liquid_at(at + Vec3::Z * WADE_PROBE),
        surface_flags: world
            .static_surface(feet, end, Vec3::ZERO, trace)
            .map_or(0, |material| material.flags),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{level::LevelController, story::Story};
    use std::any::Any;

    /// MU04: an audible shield block is not pain, a silent accepted hit is.
    #[test]
    fn audible_block_scores_nothing_and_silent_pain_scores_a_quarter() {
        use crate::combat::{Contact, DamageKind, Hit, HitOutcome, Inflictor};
        let hit = Hit { id: 3, damage: 40., kind: DamageKind::Knife, knockback: Vec3::ZERO };
        let contact = Contact::from_alice(hit, Inflictor::Projectile);
        let mut audio = AudioStep::default();
        let blocked = npc_outcome("Shield blocked the hit", "sound/shield.wav", hit.damage);
        assert!(blocked.blocked && blocked.sound.is_some() && !blocked.pain);
        audio.alice_inflicted_pain(&contact, &blocked);
        assert!(audio.ops.is_empty());
        let silent = HitOutcome::debit(300., 260., None);
        audio.alice_inflicted_pain(&contact, &silent);
        assert!(matches!(audio.ops.as_slice(), [AudioOp::CombatScore(s)] if *s == 10.));
        let audible = npc_outcome("Enemy hit / 20 health", "sound/pain.wav", hit.damage);
        assert!(audible.pain && !audible.blocked);
    }

    struct Checkpoint {
        pending: bool,
        ending: bool,
    }

    impl LevelController for Checkpoint {
        fn id(&self) -> &'static str {
            "checkpoint-fixture"
        }
        fn as_any(&self) -> &dyn Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn Any {
            self
        }
        fn checkpoint_requested(&self) -> bool {
            self.pending
        }
        fn checkpoint_written(&mut self) {
            self.pending = false;
        }
        fn ending_ready(&self) -> bool {
            self.ending && !self.pending
        }
    }

    fn fixture(ending: bool) -> Interactions {
        let mut interactions = Interactions::empty();
        interactions.levels.push(crate::level::Slot {
            reg: &crate::levels::qlair::REGISTRATION,
            ctl: Box::new(Checkpoint {
                pending: true,
                ending,
            }),
        });
        interactions
    }

    #[test]
    fn fatal_volume_presents_before_committing_the_health_change() {
        let mut stats = crate::inventory::Stats::for_level("gvillage", None);
        let mut player = Player::new(Vec3::Z * 128.);
        let world = World::fixture(&[]);
        player.velocity.z = -120.;
        stats.god = true;
        let event = interaction::Events { damage: 10000., fatal_fall: true, ..Default::default() };
        assert!(!apply_world_hazard(&mut stats, &mut player, &event));
        assert!(player.in_fatal_fall() && stats.alive() && stats.god);
        for _ in 0..2 {
            advance_world_fall(&mut stats, &mut player, &world, 0.05);
        }
        assert!(stats.alive() && !stats.god);
        for _ in 0..39 {
            advance_world_fall(&mut stats, &mut player, &world, 0.05);
        }
        assert!(stats.alive() && player.fatal_fall_scale() > 0.);
        advance_world_fall(&mut stats, &mut player, &world, 0.05);
        assert!(!stats.alive());
        assert_eq!(player.fatal_fall_scale(), 0.);
    }

    #[test]
    fn step_due_checkpoint_ack_and_ending_precede_story_exit() {
        let mut interactions = fixture(true);
        let mut story = Story::default();
        let mut pending = None;
        let exit = ("song".to_owned(), Some("story-spawn".to_owned()));
        story.defer_exit(exit.clone());

        assert!(matches!(
            step_due(
                true,
                true,
                false,
                &mut interactions,
                &mut story,
                &mut pending,
                None
            ),
            Due::Checkpoint
        ));
        assert_eq!(story.pending_exit_map(), Some("song"));
        super::super::acknowledge_checkpoint(Ok(()), &mut interactions.levels).unwrap();
        assert!(matches!(
            step_due(
                false,
                true,
                false,
                &mut interactions,
                &mut story,
                &mut pending,
                None
            ),
            Due::Ending
        ));
        assert_eq!(story.pending_exit_map(), Some("song"));
        assert!(
            matches!(step_due(false, true, true, &mut interactions, &mut story, &mut pending, None), Due::Exit(out) if out == exit)
        );
        assert!(story.pending_exit_map().is_none());
    }

    #[test]
    fn step_due_failed_ack_keeps_checkpoint_pending_and_host_override_wins() {
        let mut interactions = fixture(false);
        let mut story = Story::default();
        let mut pending = None;
        story.defer_exit(("story-only".into(), None));

        assert!(super::super::acknowledge_checkpoint(
            Err(anyhow::anyhow!("write failed")),
            &mut interactions.levels
        )
        .is_err());
        assert!(matches!(
            step_due(
                true,
                true,
                false,
                &mut interactions,
                &mut story,
                &mut pending,
                None
            ),
            Due::Checkpoint
        ));
        assert!(
            matches!(step_due(false, true, false, &mut interactions, &mut story, &mut pending,
                Some("potears3".to_owned())), Due::Exit((map, None)) if map == "potears3")
        );
        assert!(story.pending_exit_map().is_none());
        assert!(interactions.levels[0].ctl.checkpoint_requested());
    }

    #[test]
    fn sim_state_size() {
        println!(
            "SimState {} bytes (boxed at the serial adapter)",
            std::mem::size_of::<SimState>()
        );
    }
}
