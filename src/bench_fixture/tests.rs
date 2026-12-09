use super::{sha256_hex, tier1, tier2, PinnedFile};
use macroquad::prelude::*;
use tier1::{CameraKey, CameraSpline, LivePose, PoseTrack, Recorder};
use tier2::{CountingClock, Fixture, Goal, GuardKind, GuardSpec, Snapshot};

pub(super) fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("lg-bench-fixture-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spline() -> CameraSpline {
    CameraSpline {
        keys: vec![
            CameraKey { t: 0., eye: [0., 0., 64.], target: [100., 0., 48.] },
            CameraKey { t: 1., eye: [200., 50., 80.], target: [300., 50., 48.] },
            CameraKey { t: 2.5, eye: [260., 300., 96.], target: [260., 420., 40.] },
            CameraKey { t: 4., eye: [0., 400., 64.], target: [-100., 400., 48.] },
        ],
    }
}

fn recorded(frames: u32) -> PoseTrack {
    let mut r = Recorder::default();
    for n in 0..frames {
        let t = n as f32 / 60.;
        let bone_overrides = [tier1::BoneOverride { bone: 1, origin: vec3(t, 0., 1.), rotation: Quat::from_rotation_y(t) }];
        let attachments = [tier1::LiveAttachment { tag: "tag_weapon", model: "staff", origin: vec3(1., 2., t),
            rotation: Quat::from_rotation_x(t), scale: 1.2, time: 0.1 }];
        let mut actors = vec![
            LivePose { actor: 77, model: "cardguard_heart", origin: vec3(100. + t * 40., 0., 0.), rotation: Quat::from_rotation_z(t), scale: 1.,
                clip: "run", time: t % 1.25, blend: None, flags: tier1::VISIBLE, render: Default::default() },
            LivePose { actor: 12, model: "alice", origin: vec3(0., 20., 0.), rotation: Quat::from_rotation_x(0.35) * Quat::from_rotation_y(0.2) * Quat::from_rotation_z(0.5), scale: 1.,
                clip: "idle", time: t % 2., blend: Some(("walk", t % 1., 0.25)), flags: tier1::VISIBLE | tier1::GHOST,
                render: tier1::LiveRender {
                    mouth: 0.4, mouth_angle: Some(0.2 + t), publication_time: Some(t + 0.1),
                    dissolve: t * 0.2, power: t * 0.5,
                    bone_scales: &[0.8, 1.1],
                    bone_overrides: &bone_overrides,
                    hidden_surfaces: &["eyelid", "body_extra"], materials: &[("eye", "eye_closed")],
                    attachments: &attachments,
                } },
        ];
        if n % 3 == 0 {
            actors.push(LivePose { actor: 5, model: "cardguard_club", origin: vec3(-50., 0., 0.), rotation: Quat::from_rotation_z(3.), scale: 1.2,
                clip: "die", time: 1.0, blend: None, flags: tier1::VISIBLE | tier1::DEAD, render: Default::default() });
        }
        if n % 2 == 1 { actors.swap(0, 1); }
        r.frame(actors).unwrap();
    }
    r.finish().unwrap()
}

fn scene_manifest(frames: u32, snapshot: PinnedFile, pose_track: PinnedFile) -> tier1::Manifest {
    tier1::Manifest {
        version: tier1::VERSION,
        name: "school-hall".into(),
        map: "skool1".into(),
        entry: None,
        snapshot,
        pose_track,
        frames,
        frame_seconds: 1. / 60.,
        camera: spline(),
    }
}

fn pin(path: &str, bytes: &[u8]) -> PinnedFile {
    PinnedFile { path: path.into(), sha256: sha256_hex(bytes) }
}

#[test]
fn camera_spline_passes_through_keys_and_holds_the_ends() {
    let s = spline();
    s.validate().unwrap();
    for k in &s.keys {
        let p = s.sample(k.t);
        assert!(p.eye.distance(Vec3::from(k.eye)) < 1e-3 && p.target.distance(Vec3::from(k.target)) < 1e-3);
    }
    assert_eq!(s.sample(-3.), s.sample(0.));
    assert_eq!(s.sample(99.), s.sample(4.));
    // Continuous across a key: no jump between just before and just after t = 1.
    assert!(s.sample(1. - 1e-3).eye.distance(s.sample(1. + 1e-3).eye) < 1.);
    let mut bad = s.clone();
    bad.keys[2].t = 1.;
    assert!(bad.validate().is_err());
    bad = s.clone();
    bad.keys[0].target = bad.keys[0].eye;
    assert!(bad.validate().is_err());
    assert!(CameraSpline { keys: vec![s.keys[0]] }.validate().is_err());
}

#[test]
fn pose_track_round_trips_and_rejects_damage() {
    let track = recorded(90);
    assert_eq!(track.slots.iter().map(|b| b.actor_id).collect::<Vec<_>>(), [77, 12, 5]);
    let render = &track.frames[0][1].render;
    assert_eq!((render.mouth, render.bone_scales.as_slice()), (0.4, &[0.8, 1.1][..]));
    assert_eq!(render.hidden_surfaces.len(), 2);
    assert_eq!(track.strings[render.attachments[0].model as usize], "staff");
    assert_eq!(track.frames[0].iter().map(|p| p.slot).collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(track.frames[1].iter().map(|p| p.slot).collect::<Vec<_>>(), [1, 0]);
    assert_eq!(track.frames[1][0].blend_clip().map(|c| track.strings[c as usize].as_str()), Some("walk"));
    let bytes = track.encode();
    let decoded = PoseTrack::decode(&bytes).unwrap();
    assert_eq!(decoded, track);
    let alice = &decoded.frames[1][0];
    assert_eq!(alice.rotation, Quat::from_rotation_x(0.35) * Quat::from_rotation_y(0.2) * Quat::from_rotation_z(0.5));
    assert_ne!(alice.rotation * Vec3::Z, Vec3::Z, "pitch and roll survive encoding");
    assert_ne!(alice.render.dissolve, render.dissolve);
    assert_ne!(alice.render.power, render.power);
    assert_ne!(alice.render.bone_overrides, render.bone_overrides);
    assert_ne!(alice.render.attachments, render.attachments);
    assert_eq!(track.strings[alice.render.materials[0].material as usize], "eye_closed");
    assert_eq!(track.encode(), bytes, "encoding is stable");

    let mut flipped = bytes.clone();
    flipped[40] ^= 1;
    assert!(PoseTrack::decode(&flipped).unwrap_err().to_string().contains("checksum"));
    assert!(PoseTrack::decode(&bytes[..bytes.len() - 1]).is_err());
    assert!(PoseTrack::decode(&bytes[..10]).is_err());

    // Well-formed checksums over bad content still fail validation.
    let mut wrong = track.clone();
    wrong.frames[3][0].clip = 99;
    assert!(PoseTrack::decode(&wrong.encode()).is_err());
    wrong = track.clone();
    wrong.frames[3][0].rotation = Quat::from_xyzw(0., 0., 0., 0.);
    assert!(PoseTrack::decode(&wrong.encode()).is_err());
    wrong = track.clone();
    wrong.frames[3][0].origin.x = f32::NAN;
    assert!(PoseTrack::decode(&wrong.encode()).is_err());
    let mut body = bytes[..bytes.len() - 32].to_vec();
    body[4] = 1;
    let digest = <sha2::Sha256 as sha2::Digest>::digest(&body);
    body.extend_from_slice(&digest);
    assert!(PoseTrack::decode(&body).unwrap_err().to_string().contains("version"));
}

#[test]
fn recorder_keeps_one_model_per_actor() {
    let mut r = Recorder::default();
    let pose = |model| LivePose { actor: 1, model, origin: Vec3::ZERO, rotation: Quat::IDENTITY, scale: 1., clip: "idle", time: 0.,
        blend: None, flags: 0, render: Default::default() };
    r.frame([pose("alice"), pose("alice")]).unwrap();
    assert!(r.frame([pose("cardguard_heart")]).is_err());
    let track = r.finish().unwrap();
    let decoded = PoseTrack::decode(&track.encode()).unwrap();
    assert_eq!(decoded.slots.len(), 1);
    assert_eq!(decoded.frames[0].iter().map(|p| p.slot).collect::<Vec<_>>(), [0, 0]);
}

#[test]
fn tier1_player_is_frame_indexed_deterministic_and_sim_free() {
    let track = recorded(120);
    let file = pin("x", b"x");
    let m = scene_manifest(120, file.clone(), file.clone());
    let player = tier1::Player::new(&m, &track).unwrap();
    assert!(!player.simulation_enabled());
    let a = player.play_headless();
    let b = tier1::Player::new(&m, &track).unwrap().play_headless();
    assert_eq!(a, b);
    assert_eq!((a.frames, a.actors, a.poses, a.sim), (120, 3, 280, "disabled"));
    let f = player.frame(60);
    assert_eq!(f.index, 60);
    assert!((f.seconds - 1.).abs() < 1e-6);
    assert_eq!(f.camera, m.camera.sample(1.));
    assert_eq!(f.poses, track.frames[60].as_slice());

    let mut moved = track.clone();
    moved.frames[119][0].time += 0.001;
    assert_ne!(tier1::Player::new(&m, &moved).unwrap().digest(), a.digest);
    let mut camera = m.clone();
    camera.camera.keys[1].eye[2] += 1.;
    assert_ne!(tier1::Player::new(&camera, &track).unwrap().digest(), a.digest);

    assert!(tier1::Player::new(&scene_manifest(119, file.clone(), file.clone()), &track).is_err());
    let mut bad = m.clone();
    bad.frame_seconds = 0.;
    assert!(tier1::Player::new(&bad, &track).is_err());
    bad = m.clone();
    bad.map = "../skool1".into();
    assert!(tier1::Player::new(&bad, &track).is_err());
}

pub(super) fn arena(seed: u64, steps: u32, server: bool) -> tier2::Manifest {
    let guard = |kind, x: f32, y: f32| GuardSpec { kind, feet: [x, y, 0.1], yaw: 3.1 };
    tier2::Manifest {
        version: tier2::VERSION,
        name: "arena-four-suits".into(),
        seed,
        steps,
        ai_server_clock: server,
        arena: tier2::Arena {
            boxes: vec![
                [[-3000., -3000., -30.], [3000., 3000., 0.]],
                [[300., 120., 0.], [340., 160., 200.]],
                [[-200., -600., 0.], [-180., -300., 160.]],
            ],
        },
        guards: vec![
            guard(GuardKind::Heart, 520., 0.),
            guard(GuardKind::Spade, 560., 260.),
            guard(GuardKind::Club, 200., -260.),
            guard(GuardKind::Diamond, -120., 420.),
        ],
        mover: Some(tier2::MoverSpec { min: [600., -400., 0.], max: [700., -300., 20.], travel: [0., 300., 0.],
            period: 3. }),
        bot: tier2::BotSpec {
            feet: [0., 0., 0.1],
            goals: vec![
                Goal::MoveTo { at: [200., 0., 0.], within: 24. },
                Goal::Engage { guard: 2, range: 60., swing: 0.5, damage: 30., seconds: 4. },
                Goal::Engage { guard: 0, range: 60., swing: 0.5, damage: 30., seconds: 4. },
                Goal::Wait { seconds: 0.5 },
                Goal::Engage { guard: 1, range: 60., swing: 0.5, damage: 30., seconds: 4. },
                Goal::Engage { guard: 3, range: 60., swing: 0.5, damage: 30., seconds: 4. },
            ],
        },
        expect_digest: None,
    }
}

#[test]
fn tier2_same_seed_same_digest_whatever_the_clock() {
    let m = arena(7, 1800, false);
    let counted = tier2::run(&m, &mut CountingClock::default()).unwrap();
    let wall = tier2::run(&m, &mut tier2::WallClock::default()).unwrap();
    eprintln!("tier2 step cadence: {}", serde_json::to_string(&counted).unwrap());
    assert_eq!(counted.digest, wall.digest);
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    assert_eq!(counted.digest, "c9f69f707b40dd0cea611b2c1bf3a2ae5f002e6945f1140e71e6c9ec028c9843");
    assert_eq!((counted.bot_health, counted.bot_dealt, counted.guards_alive),
        (wall.bot_health, wall.bot_dealt, wall.guards_alive));
    assert!(counted.bot_dealt > 0., "the bot never landed a strike");
    assert!(counted.bot_health < 400., "no guard ever hurt the bot");
    assert_ne!(tier2::run(&arena(8, 1800, false), &mut CountingClock::default()).unwrap().digest, counted.digest);
}

#[test]
fn tier2_reports_every_subclock_for_every_step() {
    let report = tier2::run(&arena(3, 240, false), &mut CountingClock::default()).unwrap();
    assert_eq!(report.steps, 240);
    assert_eq!(report.subclocks.keys().copied().collect::<Vec<_>>(),
        ["body_queries", "collision", "encounters", "movers", "nav"]);
    for (name, c) in &report.subclocks {
        assert_eq!(c.samples, 240, "{name}");
        // The counting clock advances 1 us per read, one read per stage.
        assert_eq!((c.p50_us, c.p95_us, c.p99_us, c.max_us, c.total_us), (1., 1., 1., 1., 240.), "{name}");
    }
    assert_eq!(report.tails.len(), 8);
    assert!(report.tails.iter().all(|t| t.total_us == 5.));
}

#[test]
fn tier2_snapshot_resume_matches_the_uninterrupted_run() {
    let m = arena(11, 900, true);
    let whole = tier2::run(&m, &mut CountingClock::default()).unwrap();
    for cut in [1, 299, 300, 451] {
        let mut first = Fixture::new(&m).unwrap();
        for _ in 0..cut {
            first.step(&mut CountingClock::default());
        }
        let bytes = first.state.encode().unwrap();
        let mut second = Fixture::resume(&m, Snapshot::decode(&m, &bytes).unwrap()).unwrap();
        while !second.done() {
            second.step(&mut CountingClock::default());
        }
        let resumed = second.report();
        assert_eq!(resumed.digest, whole.digest, "resume after step {cut}");
        assert_eq!(resumed.subclocks["nav"].samples, 900 - cut as usize);
    }
    let mut first = Fixture::new(&m).unwrap();
    first.step(&mut CountingClock::default());
    let bytes = first.state.encode().unwrap();
    let changes: [fn(&mut tier2::Manifest); 7] = [
        |m| m.name = "another".into(),
        |m| m.seed += 1,
        |m| m.arena.boxes[0][0][0] -= 1.,
        |m| m.bot.goals[0] = Goal::Wait { seconds: 2. },
        |m| m.ai_server_clock = false,
        |m| m.guards[0].kind = GuardKind::Diamond,
        |m| m.mover.as_mut().unwrap().travel[0] += 1.,
    ];
    for change in changes {
        let mut other = m.clone();
        change(&mut other);
        assert!(Snapshot::decode(&other, &bytes).is_err());
        assert!(Fixture::resume(&other, first.state.clone()).is_err());
    }
    let mut state = first.state;
    state.chain = "!".repeat(64);
    assert!(Snapshot::decode(&m, &state.encode().unwrap()).is_err());
    assert!(Fixture::resume(&m, state).is_err());
}

#[test]
fn tier2_server_clock_cadence_is_deterministic_and_distinct() {
    let step = tier2::run(&arena(5, 1500, false), &mut CountingClock::default()).unwrap();
    let a = tier2::run(&arena(5, 1500, true), &mut CountingClock::default()).unwrap();
    let b = tier2::run(&arena(5, 1500, true), &mut CountingClock::default()).unwrap();
    eprintln!("tier2 server cadence: {}", serde_json::to_string(&a).unwrap());
    assert_eq!(a, b);
    assert_ne!(a.digest, step.digest);
    assert!(a.bot_dealt > 0. && a.bot_health < 400.);
}

#[test]
fn tier2_manifest_rejects_bad_input_and_moved_digests() {
    let mut m = arena(1, 60, false);
    m.expect_digest = Some("0".repeat(64));
    assert!(tier2::run(&m, &mut CountingClock::default()).unwrap_err().to_string().contains("digest"));
    m.expect_digest = Some(tier2::run(&arena(1, 60, false), &mut CountingClock::default()).unwrap().digest);
    tier2::run(&m, &mut CountingClock::default()).unwrap();

    let mut bad = arena(1, 60, false);
    bad.bot.goals.push(Goal::Engage { guard: 9, range: 60., swing: 0.5, damage: 30., seconds: 1. });
    assert!(bad.validate().is_err());
    bad = arena(1, 60, false);
    bad.arena.boxes[0] = [[0., 0., 0.], [0., 1., 1.]];
    assert!(bad.validate().is_err());
    bad = arena(1, 0, false);
    assert!(bad.validate().is_err());
    let mut json = serde_json::to_value(arena(1, 60, false)).unwrap();
    json["surprise"] = 1.into();
    assert!(serde_json::from_value::<tier2::Manifest>(json).is_err());
}

#[test]
fn bench_fixture_runs_both_tiers_from_pinned_files() {
    let dir = temp_dir("cli");
    let track = recorded(30).encode();
    std::fs::write(dir.join("hall.lgpose"), &track).unwrap();
    std::fs::write(dir.join("hall.save"), b"snapshot bytes").unwrap();
    let mut scene = serde_json::to_value(scene_manifest(30, pin("hall.save", b"snapshot bytes"),
        pin("hall.lgpose", &track))).unwrap();
    scene["tier"] = "scene_anchored".into();
    std::fs::write(dir.join("scene.json"), serde_json::to_vec(&scene).unwrap()).unwrap();
    let out = dir.join("out");
    let (path, digest) = super::run_to(&dir.join("scene.json"), &out).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(path, out.join("school-hall.json"));
    assert_eq!((report["tier"].as_str(), report["sim"].as_str()), (Some("scene_anchored"), Some("disabled")));
    assert_eq!(report["digest"].as_str(), Some(digest.as_str()));
    assert_eq!(super::run_to(&dir.join("scene.json"), &out).unwrap().1, digest);

    // A changed pinned file stops the run.
    std::fs::write(dir.join("hall.save"), b"snapshot bytez").unwrap();
    assert!(super::run_to(&dir.join("scene.json"), &out).unwrap_err().to_string().contains("changed"));
    scene["snapshot"]["sha256"] = sha256_hex(b"snapshot bytez").into();
    std::fs::write(dir.join("scene.json"), serde_json::to_vec(&scene).unwrap()).unwrap();
    assert_ne!(super::run_to(&dir.join("scene.json"), &out).unwrap().1, digest,
        "changed snapshot with a correct new pin must change the digest");
    let mut renamed = recorded(30);
    renamed.strings[0] = "different_model".into();
    renamed.strings[1] = "different_clip".into();
    let revised = renamed.encode();
    std::fs::write(dir.join("hall.lgpose"), &revised).unwrap();
    scene["pose_track"]["sha256"] = sha256_hex(&revised).into();
    std::fs::write(dir.join("scene.json"), serde_json::to_vec(&scene).unwrap()).unwrap();
    let rewritten = super::run_to(&dir.join("scene.json"), &out).unwrap().1;
    assert_ne!(rewritten, digest);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 1, "replace leaves no temp file");

    scene["snapshot"]["path"] = "../hall.save".into();
    std::fs::write(dir.join("scene.json"), serde_json::to_vec(&scene).unwrap()).unwrap();
    assert!(super::run_to(&dir.join("scene.json"), &out).is_err());

    let mut live = serde_json::to_value(arena(2, 120, true)).unwrap();
    live["tier"] = "live_sim".into();
    std::fs::write(dir.join("live.json"), serde_json::to_vec(&live).unwrap()).unwrap();
    let (path, digest) = super::run_to(&dir.join("live.json"), &out).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(report["tier"].as_str(), Some("live_sim"));
    assert_eq!(report["subclocks"].as_object().unwrap().len(), 5);
    assert_eq!(digest, tier2::run(&arena(2, 120, true), &mut CountingClock::default()).unwrap().digest);
    let _ = std::fs::remove_dir_all(&dir);
}


#[test]
fn bench_fixture_pins_require_normal_confined_regular_files() {
    let dir = temp_dir("confined");
    let root = dir.join("fixture");
    std::fs::create_dir_all(root.join("nested")).unwrap();
    let sample = b"fixture pin control";
    std::fs::write(root.join("nested/ok.pose"), sample).unwrap();
    let confined = super::ConfinedRoot::open(&root).unwrap();
    for allowed in ["nested/ok.pose", r"nested\ok.pose"] {
        assert_eq!(pin(allowed, sample).read(&confined, 32).unwrap(), sample);
    }
    for bad in ["/absolute", r"\rooted", "C:relative", r"C:\absolute", r"\\server\share",
        "../parent", r"nested\..\parent", "./dot", "nested//empty", "nested/.", "nested/"] {
        assert!(pin(bad, sample).read(&confined, 32).is_err(), "{bad}");
    }
    assert!(pin("nested", sample).read(&confined, 32).is_err(), "directory is not a regular file");
    #[cfg(all(unix, not(target_os = "vita")))]
    {
        let outside = dir.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("ok.pose"), sample).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("outside-dir")).unwrap();
        std::os::unix::fs::symlink(outside.join("ok.pose"), root.join("outside-link")).unwrap();
        std::os::unix::fs::symlink(root.join("nested/ok.pose"), root.join("inside-link")).unwrap();
        for link in ["outside-dir/ok.pose", "outside-link", "inside-link"] {
            assert!(pin(link, sample).read(&confined, 32).is_err(), "{link}");
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(not(target_os = "vita"))]
#[test]
fn one_fixture_root_serves_manifest_snapshot_and_track() {
    use std::{fs, path::Path};

    let dir = temp_dir("single-root");
    let base = dir.join("fixture");
    let out = dir.join("out");
    fs::create_dir_all(base.join("nested")).unwrap();
    let track = recorded(30).encode();
    fs::write(base.join("nested/hall.lgpose"), &track).unwrap();
    fs::write(base.join("nested/hall.save"), b"original snapshot").unwrap();
    let mut scene = serde_json::to_value(scene_manifest(30,
        pin("nested/hall.save", b"original snapshot"),
        pin("nested/hall.lgpose", &track))).unwrap();
    scene["tier"] = "scene_anchored".into();
    let name = Path::new("scene.json");
    fs::write(base.join(name), serde_json::to_vec(&scene).unwrap()).unwrap();

    let root = super::ConfinedRoot::open(&base).unwrap();
    let expected = super::run_to(&base.join(name), &out).unwrap();
    #[cfg(unix)]
    {
        fs::rename(&base, dir.join("renamed")).unwrap();
        fs::create_dir_all(base.join("nested")).unwrap();
        for path in [name, Path::new("nested/hall.save"), Path::new("nested/hall.lgpose")] {
            fs::write(base.join(path), b"replacement").unwrap();
        }
        assert!(super::run_to(&base.join(name), &out).is_err());
    }
    assert_eq!(super::run_in_root(&root, name, &out).unwrap(), expected);
    drop(root);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bench_fixture_rejects_oversized_inputs_and_checks_names_before_dependencies() {
    use std::{fs, path::Path};
    let dir = temp_dir("limits");
    let manifest = dir.join("manifest.json");
    let out = dir.join("out");
    let oversized = |at: &Path, cap: usize| {
        fs::File::create(at).unwrap().set_len(cap as u64 + 1).unwrap();
    };
    oversized(&manifest, super::MAX_MANIFEST_BYTES);
    assert!(format!("{:#}", super::run_to(&manifest, &out).unwrap_err()).contains("exceeds"));

    let mut scene = serde_json::to_value(scene_manifest(1, pin("save", b"save"), pin("track", b"track"))).unwrap();
    scene["tier"] = "scene_anchored".into();
    scene["name"] = "CoM1".into();
    let write = |scene: &serde_json::Value| fs::write(&manifest, serde_json::to_vec(scene).unwrap()).unwrap();
    write(&scene);
    assert!(format!("{:#}", super::run_to(&manifest, &out).unwrap_err()).contains("non-reserved"));
    scene["name"] = "valid-name".into();
    write(&scene);
    oversized(&dir.join("save"), super::MAX_SNAPSHOT_BYTES);
    assert!(format!("{:#}", super::run_to(&manifest, &out).unwrap_err()).contains("exceeds"));
    fs::write(dir.join("save"), b"save").unwrap();
    oversized(&dir.join("track"), tier1::MAX_TRACK_BYTES);
    assert!(format!("{:#}", super::run_to(&manifest, &out).unwrap_err()).contains("exceeds"));
    assert!(!out.exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bench_fixture_camera_rejects_bad_sampled_frames() {
    let track = recorded(3);
    let file = pin("x", b"x");
    let mut m = scene_manifest(3, file.clone(), file);
    m.frame_seconds = 0.05;
    m.camera.keys = vec![
        CameraKey { t: 0., eye: [0.; 3], target: [1., 0., 0.] },
        CameraKey { t: 0.1, eye: [0.; 3], target: [-1., 0., 0.] },
    ];
    m.camera.validate().unwrap();
    assert!(tier1::Player::new(&m, &track).err().unwrap().to_string().contains("frame 1"));
    for key in &mut m.camera.keys {
        key.eye[0] = f32::MAX;
        key.target = [f32::MAX, 1., 0.];
    }
    m.camera.validate().unwrap();
    assert!(tier1::Player::new(&m, &track).is_err(), "finite keys may overflow the cubic");
}

#[test]
fn bench_fixture_tier1_digest_binds_each_scene_identity() {
    let track = recorded(3);
    let file = pin("x", b"x");
    let m = scene_manifest(3, file.clone(), file);
    let digest = |m: &tier1::Manifest, track: &PoseTrack| tier1::Player::new(m, track).unwrap().digest();
    let base = digest(&m, &track);
    let mut changed = m.clone();
    changed.map = "skool2".into();
    assert_ne!(digest(&changed, &track), base);
    changed = m.clone();
    changed.entry = Some("skool1_start2".into());
    assert_ne!(digest(&changed, &track), base);
    let mut changed = track.clone();
    changed.strings[0] = "new_model".into();
    assert_ne!(digest(&m, &changed), base);
    changed = track.clone();
    changed.strings[1] = "new_clip".into();
    assert_ne!(digest(&m, &changed), base);
    changed = track.clone();
    changed.slots[2].model = changed.slots[0].model;
    assert_eq!(changed.slots[0].model, changed.slots[2].model);
    let restored = PoseTrack::decode(&changed.encode()).unwrap();
    assert_ne!(restored.slots[0].actor_id, restored.slots[2].actor_id);
    changed.slots[2].actor_id = changed.slots[0].actor_id;
    assert!(PoseTrack::decode(&changed.encode()).is_err());
}


#[test]
fn bench_fixture_cli_mode_is_exclusive_before_startup() {
    let parse = |args: &[&str]| super::cli_manifest(args.iter().map(std::ffi::OsString::from));
    assert_eq!(parse(&["--bench-fixture", "fixture.json"]).unwrap().unwrap(),
        std::path::Path::new("fixture.json"));
    assert!(parse(&["--list"]).unwrap().is_none());
    for bad in [&["--bench-fixture"][..], &["--bench-fixture", "--list"][..],
        &["--list", "--bench-fixture", "fixture.json"][..],
        &["--bench-fixture", "fixture.json", "--list"][..]] {
        assert!(parse(bad).is_err());
    }
}
