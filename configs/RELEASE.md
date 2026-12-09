# Compiled release inputs

The production readers embed the selected v1.3 renderer profile (described
below) and `vita-sim/vita-sim-release.json`. The historical v1.1 renderer
fallback is preserved as `PL-release.json`. None of these inputs changes
serde's `Config::default()`.

The renderer input preserves the immutable played RC3 settings, with
`log_frame_time_every` changed from 10 to 0. Profiler, frame/worker/GPU probes,
spike capture, replay recording/playback/automatic start and the newer visual or
performance opt-ins remain off. `replay_check_every=30` is inert without replay.
`audio_log_thread=true` preserves the proven asynchronous reporting route; it is
not an audio logging enable. Music threading and all live audio values are kept.

RC8 additionally enables three keys measured on the Vita on 2026-11-14:
`sim_flight_memo` (route search 206 to 38 ms), `ant_corpse_opaque_shader` and
`ant_corpse_triangle_cull` (the corpse GPU wait is gone). `sim_sweep_any`, the
`diag_skip_*` keys, the spike window and every other opt-in stay off.
`PL-rc7-release.json` keeps the RC7 release bytes for comparison; the RC8
release differs from it only in those three keys.

RC9 additionally enables `water_draw_join`, measured on the Vita on 2026-11-15
(walk2 43.2 to 38.7 ms, fight2 median 37.4 to 33.6 ms; `docs/validation`,
a2-29 session, on 7c089be). The join requires `world_shared_buffers` and
`world_parameter_reuse`, both already on, and stays exclusive with
`water_stage_merge`, which remains off. `PL-rc8-release.json` keeps the RC8
release bytes for comparison; the RC9 release differs from it only in that key.

RC10 additionally enables `actor_consumer_frustum_cull` (the skool1 actor cull:
actor median 53.7 to 38.7 ms, worst 55.4 to 40.1, draw 52.1 to 37.1 on the Vita
on 2026-11-15) and `fx_unlit_exact` (the hatter2 unlit FX path: median 49.7 to
43.2 ms, worst 54.2 to 45.2). Both were reviewed with fixes applied; the cull
requires `skin_actual_consumers`, already on, and does not need
`actor_opaque_shader`, which stays off. `PL-rc9-release.json` keeps the RC9
release bytes for comparison; the RC10 release differs from it only in those
two keys.

RC11 keeps `load_texture_share` off. The merge brings the sampler-keyed shared
upload and the boot loading screen, but enabling the key fails the nine-map
oracle against RC10: `render_fx::register` keeps its material Surface table keyed
by the base skin texture handle, and sharing makes that handle no longer unique
per material, so materials that resolve to one image exchange their stages. With
the key off this head is draw-for-draw and pixel-equal to RC10 on all nine maps.
`loading_screen` was already on; `texture_cache` stays `off` and `pvs_cache`
stays `false`, so both disk caches remain off. `PL-rc10-release.json` keeps the
RC10 release bytes for comparison; the RC11 release keeps every RC10 value.

RC12 turns `load_texture_share` on. The merge brings the material identity fix
(each project mesh owns its material recipe separately from its GPU texture, and
an image-only load-scoped stage cache preserves the old local-base image alias)
and the review-2 upload identities, which keep merge eligibility independent of
the shared handle. On the A6 branch at 6fd8ada that pair is 9/9 pixel-equal with
zero packet count and order differences, both against RC11 and between the key
off and on. `loading_screen` stays on, `texture_cache` stays `off` and
`pvs_cache` stays `false`, so both disk caches remain off; no other value moves.
`PL-rc11-release.json` keeps the RC11 release bytes for comparison; the RC12
release differs from it only in that one key.

RC13 keeps `alpha_model_pvs` off. The merge brings the model alpha PVS cut: a
world alpha group whose recipe carries a model and has no motion and no vertex
deform is tested against the map's own PVS over its placed bounds, and is
skipped when the descent proves no visible non-solid leaf cell can contain it.
The descent fails open outside the compiled world box, on cycles and on unusable
data; the plane support is evaluated in f64 and widened from the term
magnitudes; the placed box carries a separate outward allowance. The key is
default off, and the release writes it explicitly false: in the release oracle
against RC12 it removes visible, alpha-tested `textures/glass/glass_pane1sh.tga`
panes on hatter2 from scripted frame 155 (eleven of the eighteen culled groups
have visible samples; 2,736 pixels differ at frame 165), so it is not a release
default yet. `PL-rc12-release.json` keeps the RC12 release bytes for comparison;
the RC13 release keeps every RC12 value.

RC15 turns on the three potears1 simulation levers (`sim_snark_move_skip`,
`sim_snark_sight_blocked`, `sim_pool_name_match`) and sets `audio_stats_log`
false. The levers are exact work removals measured on the Vita on 2026-11-16 and
checked against the RC14 configuration frame by frame on the host; the periodic
audio statistics are release diagnostics, not gameplay state. Because a fresh
install has no `ux0:data/alice/private/vita_renderer.json`, this compiled input
is what those users run: it must carry the same four RC15 values as the shipped
play config. `PL-rc15-release-play.json` is this fallback plus only the two
measurement keys (`replay_play=a2-04.lgtape`, `log_frame_time_every=10`), and the
unit tests enforce that relationship. `PL-rc13-release-play04.json` keeps the
RC14 package bytes for comparison.

RC16 turns on the two main-thread audio fixes (`audio_loop_resident`,
`audio_cue_prefetch`) and the exact actor shader specialization
(`actor_discard_free_shader`). All three were measured on the Vita on 2026-11-17
and checked exact on the host against the RC15 configuration, frame by frame and
sample by sample. The picture-changing `actor_frontface_cull` is off in both
shipped inputs and everywhere else: the 2026-11-17 device/host evidence shows it
removes visible surfaces (Alice's apron straps and back ruffles, the gvillage
rabbit-hole tunnel, pickup inner faces), so it waits for a later ants-only design.
Because a fresh install has no
`ux0:data/alice/private/vita_renderer.json`, this compiled input is what those
users run: it carries the same eight RC15/RC16 values as the shipped play config.
`PL-rc16-release-play.json` is this fallback plus only the two measurement keys
(`replay_play=a2-04.lgtape`, `log_frame_time_every=10`), and the unit tests
enforce that relationship, pin the three exact keys true and the front-face cull
false in both shipped inputs.
`PL-rc15-release-play.json` keeps the RC15 package bytes for comparison.

RC17 turns on the exact ant cutout program (`actor_cutout_discard_free`),
measured on the Vita on 2026-11-17 (centipede1 fight p95 81.6 to 54.9 ms) and
pixel-exact on the host and in 19 device capture pairs. Every other value is
RC16's. `PL-rc16-release-play.json` keeps the RC16 package bytes for comparison.

RC18 turns on three keys measured on the Vita on 2026-11-17/18. `fx_add_lean` and
`fx_add_fog_free` draw additive effects with a shorter fragment program and, where
the fog call provably returns its argument, without it: the jlair2 fight p95 goes
from 123.8 to 62.9 ms, and device captures of the Jabberwock fire breath are
byte-identical with and without them. `sky_live` draws the authored sky room
(moving clouds, props and layers) through the retained renderer instead of the
simplified gradient: +0.0 to +1.7 ms p95 on six maps and the hatter2 fight, at
the defaults full size, lite program and all layers, which the shipped inputs do
not name. `PL-rc18-release-play.json` is this fallback plus only the two
measurement keys; `PL-rc17-release-play.json` keeps the RC17 package bytes for
comparison, and the unit tests pin RC18 as RC17 plus exactly those three keys.

RC19 turns on `actor_lean_shader`, measured on the Vita on 2026-11-18. An actor
packet with no dynamic light, no appearance effect and no factor blend draws with
the actor program minus the lines its uniforms prove unreachable; its
discard-free twin replaces only the existing discard-free program. The garden3
entrance p95 goes from 68.4 to 47.0 ms and grounds1 from 53.8 to 32.0 ms; 24
device capture pairs are byte-identical with and without it, and the host oracle
is exact on 45 tapes. `PL-rc19-release-play.json` is this fallback plus only the
two measurement keys; `PL-rc18-release-play.json` keeps the RC18 package bytes
for comparison.

RC20 turns on `audio_level_cues_extra`, measured on the Vita on 2026-11-19. It
decodes each map's measured first-use clips at load, after the existing cue pass
and only where the map keeps 4 MiB of cache headroom, so their first play no
longer reads and decodes the WAV on the main thread. Twice each on the device:
garden3 entrance worst frame 205 to 50 ms, gvillage 89 to 51, tower1 123 to 52,
no late clip decode left in those windows, no audio underrun; the skool1 owner
window is unchanged. On the host the decoded samples and the mixed audio are
byte-identical with and without the key on 16 tapes. `PL-rc20-release-play.json`
is this fallback plus only the two measurement keys; `PL-rc19-release-play.json`
keeps the RC19 package bytes for comparison.

RC22 turns on four picture keys that bring the Vita closer to desktop Looking
Glass: `fog_sky` (the sky tinted by the fog colour instead of a brighter
gradient that outlines fogged geometry), `exact_blends` (slime, flat water,
grates and moss with their authored blends), `water_normals` (animated
normal-driven water bands) and `sky_depth` (scenery behind the sky stays
hidden). Measured on the Vita on 2026-11-19: no measurable cost on fourteen
windows. `low_fog` stays off: it cost up to 11 ms of GPU time per frame on
tower1, centipede1 and jlair2. The owner accepted the pictures against desktop
references. `PL-rc22-release-play.json` is this fallback plus only the two
measurement keys; `PL-rc20-release-play.json` keeps the RC20 package bytes for
comparison.

RC23 enables `low_fog` and `low_fog_per_vertex`. The low-quality world
shader computes fog at each vertex and interpolates it across opaque world
surfaces. The owner accepted the resulting picture on 2026-11-19.
`PL-rc23-release-play.json` is the RC23 fallback plus the two measurement
keys. `PL-rc22-release-play.json` preserves the RC22 package for comparison.

v1.1 ships `PL-v11-4-cand.json` as the fallback, with `log_frame_time_every`
at 0 as in every fallback since RC3. Against RC23 it adds the fourteen v1.1
keys: the `PL-v11-2c-ship.json` keys (GPU-skinned actors on wchess1 and skool1,
mover shape reuse, the jlair2 glow subset, lean actor lights, voice, named and
player-cue prefetch, eager level GPU setup and the navigation sweep cache) and
lag one on potears2 only (`sim_overlap`, `sim_overlap_normal`,
`sim_overlap_maps: ["potears2"]`). `sim_overlap_live`, `sim_overlap_cap_30` and
`diag_sim_timing` stay off, so the display queue keeps its RC23 interval and no
30 fps cap applies. `PL-rc23-release.json` keeps the RC23 fallback bytes for
comparison, and the RC23 tests now read it. The profile files are unchanged.

Both v1.2 ship profiles (`PL-v12-ship.json` and `PL-v12-ship-cap30.json`)
enable `sky_room_sky` to draw the fire-cloud stages visible through the portal
sky rooms in grounds1 and keep. The retained path uses the live sky room with
`sky_live` and `sky` enabled and `authored_sky` disabled, as already set in
both profiles. `Config::validate` imposes no additional constraints for this key.
The historical v1.1 fallback `PL-release.json` leaves it off. Both variants
also enable `fx_water_drop_true_size` for authored waterfall drop sizing and
`blunderbuss_packed_stream` for one upload of the existing weapon particle
draws. `blunderbuss_full_density` stays off. All four v1.2 and v1.3 ship
profiles enable `hit_blood_optimize` without changing the existing spray or
world marks. `mirror_alice` stays explicitly off. If manually enabled, the
reflection path skips Alice when neither her body nor her attachments can
contribute. `actor_silhouette_shadows` stays off by default, keeping blobs.

The 20 renderer keys added after the played RC3 input are explicit neutral
values: `world_adjacent_batch`, `exact_blends`, `sky_cube_finish`, `fog_sky`,
`low_fog`, `sky_cube_clear_only`, `sim_sweep_blocked`, `sky_cube_retain`,
`detail_layers`, `sky_depth`, `sky_cube_capture_only`, `audio_combat_preload` and
`sky_cube` are false; `sky_cube_size=256`, `actor_near_cull=0.0`,
`spike_log_ms=0.0` and `sky_cube_refresh=0`. Water normals remain off. The four
RC8 and RC9 keys are true; `water_draw_join` is the only one added by RC9,
RC10 adds only `actor_consumer_frustum_cull` and `fx_unlit_exact`, both true and
both measured, RC11 changes no measured value, RC12 enables only the shared
upload and RC13 enables no measured value: the model alpha PVS cull stays off.

`PL-played-rc3.json` is a test fixture, copied byte-for-byte from the played input
`rc3/configs/PL-rc3.json` (SHA-256
`61f48046a65b578d345a7eeab5704e0f5cd3a7c05dfd361ee4c3576b947a429f`). It is not
a runtime fallback. Tests pin its bytes and every parsed value: the sole delta
from that played renderer state is the deliberate frame-report shutdown.

The simulation input is byte-identical to `vita-sim/vita-sim-all.json`, the
seven-key played owner input (SHA-256
`fa64b0c5b79c52d8e028f7fc9d0d3dd2eec57b7641dfc8f76b34212bdcb3334b`).
Tests also require the release key sets to match every field in the production
configuration types, so adding a field requires an explicit release decision.

These are configuration selection guarantees checked on the host. Fresh-install
startup and play on Vita still require separate hardware qualification.

## v1.3 release profiles

`PL-v13-ship.json` and `PL-v13-ship-cap30.json` extend the corresponding
v1.2 profiles with `retry_collision_reuse`, `collision_sah_prefix`,
`mover_sprites`, `sprite_lite`, `sprite_lite_fogfree`, `world_alpha_lean`,
`actor_cpu_fast`, `load_art_read_cache`, `load_audio_summary_only`, `load_fast_r2`
and `load_fast_r3`. No other field changes. The release builder selects the
30 fps profile by default (owner decision #2) and the uncapped profile with
`--uncapped`; `--cap30` is still accepted and changes nothing. A saved Frame
Limit preference overrides the embedded choice at startup. To switch, go to
**Settings → Game Options → Frame Limit**, choose **30 fps** or **Off**, then
Apply and restart. Without a saved preference, a private config can also set
`sim_overlap_cap_30` to `false`. The reader adjusts an inherited queue depth
to 2, or you can set `cap_queue_depth` to `2` explicitly.

The Wave 4 integration adds `per_map_render_scale` to both profiles: the
per-map 3D-target tiers (DR-25), with `render_scale` 0.75 as their floor.
`vita_camera_portals` (DR-18) is on in both since the D41b device run
(fortress1, skool2, hatter1 and keep under the shipping sky).

Load wave 1 adds two load-time keys to both profiles. `load_read_window_kib`
is 256: during a load, pack reads go through one 256 KiB window that never
reads past the member being read, and the window is freed when the load ends.
The process holds at most one window, and a descriptor reopened after a
suspend never serves bytes cached before it. `menu_mirror_deferred` is `true`:
the Settings mirror puppet is not loaded at startup. The first Settings page
opened (Audio through F3 included) shows one frame with a loading cue in the
mirror, then loads it; input pressed during that load is dropped. Set either
to `0` or `false` in a private config to restore the previous behaviour.

v1.2.1 turns on `fx_alpha_lean` in both profiles. Alpha-blended effect packets
drawn without fog take the lean and fog-free effect programs that additive
packets already used. For those packets both programs compute the same colour.
On Vita (S78, gvillage owner tape, v1.2 SELF with the key on) the vent-hitch
window went from 112.6 to 33.5 ms at the median and from about 168 to 38 ms at
p95, with no frame over 50 ms instead of 50, and all 16 captured frames were
byte-identical to the key off. On the host (S85) the key was compared off and
on over 15 replay routes on 13 maps (gvillage, hatter1, hatter2, potears1,
jlair2 with the breath on screen, garden1, garden3, centipede1, utemple, keep,
wchess1, skool1, hedge3): 20,957 frames, 7,346 of them drawing through the
lean alpha route, all identical. The one differing frame, on hedge3, drew no
lean alpha packet and differed the same way between two runs with the key off.
Set `fx_alpha_lean` to `false` in a private config to restore the v1.2
programs.

Both ship profiles enable DXT5 world mipmaps, the streamed front-end and
post-game credits soundtrack, and thunder on the Settings mirror. A private
`vita_renderer.json` must be a JSON object. Its supplied keys override the
build's embedded capped or uncapped profile. Omitted settings normally inherit
that profile's values, but incompatible inherited settings can change to honor
the supplied keys. The startup log lists each such adjustment. To disable only
thunder on Vita, a file containing
`{"menu_thunder":false}` is enough. Likewise, set `world_dxt5_mipmaps`,
`frontend_music`, or `post_game_credits_music` to `false` to disable that
feature. Turning off `frontend_music` also turns off credits music. These
are config keys, not menu checkboxes. Desktop keeps its native mipmap and
menu audio paths.

On Vita, a missing private renderer file uses the embedded profile.
Rejected or unreadable files also fall back to that profile. Unknown keys
still cause rejection. The renderer never writes the private file.
