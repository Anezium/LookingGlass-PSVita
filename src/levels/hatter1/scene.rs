use super::*;

#[cfg(test)]
mod port_tests {
    use super::*;

    fn setup() -> Result<(Bsp, Clockwork)> {
        let base = std::env::var("LOOKING_GLASS_TEST_DATA")?;
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        let map = Bsp::parse(&assets.read("maps/hatter1.bsp")?)?;
        let mut o = Clockwork::load(&mut assets, &map)?;
        o.saved.age = 100.;
        o.saved.levers = [Some(0.), Some(1.), Some(4.), Some(40.), None];
        o.saved.hare = Some(30.);
        o.begin(Kind::Port);
        Ok((map, o))
    }

    fn key(o: &mut Clockwork, map: &Bsp) -> Result<(f32, f32)> {
        o.rebuild(map)?;
        let pose = o.objects.iter().find(|o| o.name == "loco_hatter_key").unwrap().pose;
        let d = pose.rotation * Vec3::X;
        Ok((pose.translation.z, d.y.atan2(d.x).to_degrees().rem_euclid(360.)))
    }

    fn tick(o: &mut Clockwork, dt: f32, w: &World, p: &mut Player) -> Result<()> {
        o.saved.age += dt;
        o.advance_scene(dt, w, p)
    }

    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA for the key-turn cue"]
    fn port_key_is_heard_once_only_on_the_watched_path() -> Result<()> {
        let path = "sound/ambience/special/key_turn.wav";
        let base = std::env::var("LOOKING_GLASS_TEST_DATA")?;
        let mut assets = Assets::open(std::path::Path::new(&base))?;
        assert!(!assets.read(path)?.is_empty());
        for skip in [false, true] {
            let (map, mut o) = setup()?;
            let mut w = World::fixture(&[]);
            let mut p = Player::new(Vec3::ZERO);
            let mut audio = crate::audio::world::State::default();
            let count = |o: &Clockwork, audio: &mut crate::audio::world::State| {
                let mut clocks = Vec::new();
                o.sound_state(&mut Vec::new(), &mut clocks);
                audio.update(clocks).into_iter().filter(|(p, _)| *p == path).count()
            };
            tick(&mut o, 11.2, &w, &mut p)?;
            assert_eq!(count(&o, &mut audio), 0);
            if skip {
                assert!(o.skip(&map, &mut w, &mut p, &mut Story::default())?);
            }
            tick(&mut o, 0.1, &w, &mut p)?;
            assert_eq!(count(&o, &mut audio), usize::from(!skip));
            tick(&mut o, 0.05, &w, &mut p)?;
            assert_eq!(count(&o, &mut audio), 0);
            o.restore(&o.snapshot(), &map)?;
            assert_eq!(count(&o, &mut Default::default()), 0);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA for the interrupted camera"]
    fn port_skip_keeps_its_camera_and_finishes_at_all_step_rates() -> Result<()> {
        let mut w = World::fixture(&[]);
        for hz in [20, 30, 60, 120] {
            let (map, mut o) = setup()?;
            let mut p = Player::new(Vec3::ZERO);
            let mut story = Story::default();
            tick(&mut o, 5.85, &w, &mut p)?;
            assert!(o.skip(&map, &mut w, &mut p, &mut story)?);
            let dt = 1. / hz as f32;
            for step in 1..=12 * hz / 5 + 1 {
                tick(&mut o, dt, &w, &mut p)?;
                if step < 12 * hz / 5 {
                    assert!(o.saved.port.is_none());
                    let s = o.saved.scene.as_ref().unwrap();
                    assert_eq!(s.time, 5.85);
                    let eye = o.cameras["hatter1_jdm1"].sample(s.path_clock()-1., false).translation;
                    assert_eq!(o.scene_camera().unwrap().eye, eye);
                    if (0.18..0.38).contains(&(step as f32 * dt)) {
                        assert_eq!(o.scene_fade(), Some((BLACK, 1.)));
                    }
                }
            }
            assert!(o.saved.port.is_some() && o.saved.scene.is_none());
            assert!((key(&mut o, &map)?.0 - 328.).abs() < 0.002);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA for the moving key"]
    fn port_watched_key_keeps_its_half_second_move_time() -> Result<()> {
        let (map, mut o) = setup()?;
        let mut last = 0.;
        let mut p = Player::new(Vec3::ZERO);
        let w = World::fixture(&[]);
        for (t, z) in [(12.65, 458.), (12.7, 445.), (12.9, 393.), (13.15, 328.), (13.6, 328.)] {
            tick(&mut o, t-last, &w, &mut p)?;
            last = t;
            let position = key(&mut o, &map)?;
            assert!((position.0-z).abs()<0.002, "at {t}, key {position:?}");
            let snap = o.snapshot();
            o.restore(&snap, &map)?;
            assert_eq!(key(&mut o, &map)?, position);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires LOOKING_GLASS_TEST_DATA for the interrupted machine"]
    fn port_skip_finishes_the_key_move_before_player_control() -> Result<()> {
        let mut w = World::fixture(&[]);
        let mut story = Story::default();
        for (at, top) in [(0.55,458.), (3.4,458.), (10.95,458.), (12.7,328.), (14.3,328.)] {
            let (map, mut o) = setup()?;
            let mut p = Player::new(Vec3::ZERO);
            tick(&mut o, at, &w, &mut p)?;
            assert!(o.skip(&map, &mut w, &mut p, &mut story)?);
            let mut last = 0.;
            for (elapsed, amount) in [(0.9,0.), (1.4,0.), (1.6,52.), (1.9,130.), (2.38,130.)] {
                tick(&mut o, elapsed-last, &w, &mut p)?;
                last = elapsed;
                assert!(o.saved.port.is_none(), "early handoff at {at}+{elapsed}");
                let fade = o.scene_fade().unwrap();
                assert_eq!(fade.0, WHITE);
                assert!((fade.1 - (elapsed-0.4).min(1.)).abs() < 0.0001);
                let before = key(&mut o, &map)?;
                assert!((before.0 - (top-amount)).abs() < 0.002, "{at}+{elapsed} got {before:?}");
                if at < 11.25 { assert!(before.1.min(360.-before.1)<0.01); }
                let snap = o.snapshot();
                o.restore(&snap, &map)?;
                assert_eq!(key(&mut o, &map)?, before);
                assert!(o.skip(&map, &mut w, &mut p, &mut story)?);
            }
            tick(&mut o, 0.03, &w, &mut p)?;
            assert!(o.saved.port.is_some() && o.saved.scene.is_none());
            let final_pose = key(&mut o, &map)?;
            assert!((final_pose.0 - (top-130.)).abs() < 0.002);
            let snap = o.snapshot();
            o.restore(&snap, &map)?;
            assert_eq!(key(&mut o, &map)?, final_pose);
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
#[ignore = "requires LOOKING_GLASS_TEST_DATA for the laboratory camera paths"]
fn port_machine_keeps_the_cut_black_until_the_hatter_reveal() -> Result<()> {
    let base = std::env::var("LOOKING_GLASS_TEST_DATA")?;
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let map = Bsp::parse(&assets.read("maps/hatter1.bsp")?)?;
    let mut owner = Clockwork::load(&mut assets, &map)?;
    owner.begin(Kind::Port);
    for (time, color, opacity) in [
        (0.25, WHITE, 0.25), (1., WHITE, 1.), (1.75, WHITE, 0.25),
        (4., WHITE, 0.), (5.5, BLACK, 0.5), (6., BLACK, 1.),
        (6.2, BLACK, 1.), (6.9, BLACK, 1.), (7.2, WHITE, 0.),
        (12.15, WHITE, 0.), (13.65, WHITE, 0.), (14.15, WHITE, 0.5),
        (14.7, WHITE, 1.),
    ] {
        let scene = owner.saved.scene.as_mut().unwrap();
        scene.time = time;
        let checkpoint = serde_json::to_value(&*scene)?;
        let before = owner.scene_fade().unwrap();
        owner.saved.scene = Some(serde_json::from_value(checkpoint)?);
        assert_eq!(owner.scene_fade(), Some(before));
        assert_eq!(before.0, color, "cut colour at {time}");
        assert!((before.1 - opacity).abs() < 0.0001, "opacity at {time} {before:?}");
    }
    Ok(())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Kind {
    Hare,
    Port,
    Gryphon,
    Stop,
    Mirror,
    Hint,
}
impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Self::Hare => "Hatter1_Cinema1",
            Self::Port => "Port_Cine",
            Self::Gryphon => "Hatter1_Cinema2",
            Self::Stop => "Hatter1_End",
            Self::Mirror => "mirror_cat",
            Self::Hint => "hatter_cat",
        }
    }
    pub fn dialogue(self) -> Option<&'static str> {
        (!matches!(self, Self::Port | Self::Stop)).then(|| self.id())
    }
    fn delay(self) -> f32 {
        match self {
            Self::Hare => 31.,
            Self::Gryphon => 5.5,
            Self::Mirror | Self::Hint => 2.,
            _ => 0.,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Scene {
    pub kind: Kind,
    pub time: f32,
    pub line: usize,
    pub line_time: f32,
    pub starts: [f32; 12],
    pub ending: Option<f32>,
    pub skip: Option<f32>,
    pub home: Option<Transform>,
}
impl Scene {
    pub fn validate(&self) -> Result<()> {
        state::clock("scene", self.time, 3600.)?;
        state::clock("speech", self.line_time, 180.)?;
        let count = match self.kind {
            Kind::Hare => 12,
            Kind::Gryphon => 7,
            _ => 1,
        };
        ensure!(self.line < count, "Invalid scene cursor");
        for t in self.starts {
            state::clock("speech start", t, self.time)?;
        }
        for t in [self.ending, self.skip].into_iter().flatten() {
            state::clock("scene tail", t, 30.)?;
        }
        ensure!(
            self.home.is_none_or(|p| p.translation.is_finite()
                && p.rotation.is_finite()
                && (p.rotation.length() - 1.).abs() < 0.01),
            "Invalid scene handoff"
        );
        Ok(())
    }
}
impl Clockwork {
    pub(super) fn begin(&mut self, kind: Kind) {
        if self.saved.scene.is_none() {
            self.saved.scene = Some(Scene {
                kind,
                time: 0.,
                line: 0,
                line_time: 0.,
                starts: [0.; 12],
                ending: None,
                skip: None,
                home: None,
            });
        }
    }
    pub(super) fn prepare_scene_story(&self, story: &mut Story) -> bool {
        let Some(s) = &self.saved.scene else {
            return true;
        };
        let Some(n) = s.kind.dialogue() else {
            return false;
        };
        if s.skip.is_some() || s.ending.is_some() || s.time < s.kind.delay() {
            return false;
        }
        story.resume_scene(n, s.line, s.line_time);
        true
    }
    pub(super) fn sync_scene_story(&mut self, story: &Story) {
        if let Some(s) = &mut self.saved.scene {
            if let Some((line, t)) = s.kind.dialogue().and_then(|n| story.progress(n)) {
                if line != s.line {
                    s.starts[line] = s.time;
                }
                s.line = line;
                s.line_time = t;
            }
        }
    }
    pub(super) fn advance_scene(&mut self, dt: f32, w: &World, p: &mut Player) -> Result<()> {
        let Some(s) = &mut self.saved.scene else {
            return Ok(());
        };
        s.home.get_or_insert(Transform {
            translation: p.feet,
            rotation: Quat::from_rotation_z(p.script_facing),
        });
        // The skip kills Port_Cine. Hold its cursor so a pending cut or
        // animation cannot start while PC1_End runs on its own clock.
        if s.kind != Kind::Port || s.skip.is_none() {
            s.time = (s.time + dt).min(3600.);
        }
        if let Some(t) = &mut s.ending {
            *t += dt;
        }
        let tail = if s.kind == Kind::Port { port::TAIL } else { 0.5 };
        if let Some(t) = &mut s.skip {
            *t = (*t + dt).min(tail);
        }
        let complete = s.skip == Some(tail)
            || match s.kind {
                Kind::Port => s.skip.is_none() && s.time >= 14.75,
                Kind::Stop => s.time >= 30.,
                Kind::Mirror => s.ending.is_some_and(|t| t >= 6.),
                Kind::Hint => s.ending.is_some_and(|t| t >= 3.),
                _ => s.ending.is_some_and(|t| t >= 0.5),
            };
        if !matches!(s.kind, Kind::Mirror | Kind::Hint) {
            p.cancel_climb();
            p.release_rope();
            p.velocity = Vec3::ZERO;
            p.script_motion = 1;
        }
        if complete {
            let s = self.saved.scene.clone().unwrap();
            let pose = match s.kind {
                Kind::Hare => Some(self.point("alice_watch_hare")),
                Kind::Gryphon => Some(self.point("alice_pos2")),
                Kind::Port | Kind::Stop => s.home,
                _ => None,
            };
            if let Some(mut at) = pose {
                at.translation = w
                    .actor_footing(
                        at.translation + Vec3::Z * 8.,
                        PLAYER_CENTER,
                        PLAYER_HALF,
                        128.,
                    )
                    .unwrap_or(at.translation);
                crate::cinematic::land_player(p, w, at)?;
            }
            match s.kind {
                Kind::Hare => {
                    self.saved.hare = Some(self.saved.age);
                }
                Kind::Port => {
                    self.saved.port = Some(self.saved.age);
                    self.saved.port_restart = (s.skip.is_some() && s.time >= port::TURN)
                        .then_some(s.time);
                }
                Kind::Gryphon => {
                    self.saved.gryphon = Some(self.saved.age);
                }
                Kind::Stop => self.saved.stopped = true,
                Kind::Mirror => self.saved.hints[0] = true,
                Kind::Hint => self.saved.hints[1] = true,
            }
            self.saved.scene = None;
        }
        Ok(())
    }
    pub(super) fn scene_camera(&self) -> Option<Camera> {
        let s = self.saved.scene.as_ref()?;
        let (n, epoch) = match s.kind {
            Kind::Port => {
                if s.time < 6. {
                    ("hatter1_jdm1", 1.)
                } else if s.time < 12.15 {
                    ("hatter1_jdm2", 6.)
                } else {
                    ("hatter1_jdm3", 12.15)
                }
            }
            Kind::Stop => {
                if s.time < 12. {
                    ("hatter1_end1", 1.5)
                } else if s.time < 23.5 {
                    ("hatter1_end2", 12.)
                } else {
                    ("hatter1_end3", 23.5)
                }
            }
            Kind::Gryphon => match s.line {
                0..=2 => ("hatter1_path2", 1.5),
                3 => ("hatter1_path3", s.starts[3]),
                _ => ("hatter1_path4", s.starts[4]),
            },
            Kind::Hare => {
                if s.time < 16. {
                    ("hatter1_jpath1", 1.5)
                } else if s.time < 31. {
                    ("hatter1_jpath2", 16.)
                } else {
                    (
                        [
                            "hatter1_jpath3",
                            "hatter1_jpath3",
                            "hatter1_jpath4",
                            "hatter1_jpath10",
                            "hatter1_jpath11",
                            "hatter_jpath9",
                            "hatter1_jpath6",
                            "hatter1_jpath6",
                            "hatter1_jpath7",
                            "hatter1_jpath7",
                            "hatter1_jpath8",
                            "hatter1_jpath5",
                        ][s.line],
                        s.starts[match s.line {
                            1 => 0,
                            7 => 6,
                            9 => 8,
                            n => n,
                        }]
                        .max(31.),
                    )
                }
            }
            _ => return None,
        };
        let at = self.cameras[n].sample((s.path_clock() - epoch).max(0.), false);
        Some(Camera {
            eye: at.translation,
            target: at.translation + at.rotation * Vec3::X * 256.,
            up: at.rotation * Vec3::Z,
        })
    }
    pub(super) fn scene_fade(&self) -> Option<(Color, f32)> {
        let s = self.saved.scene.as_ref()?;
        if matches!(s.kind, Kind::Mirror | Kind::Hint) {
            return None;
        }
        if s.kind == Kind::Port {
            let t = s.time;
            let dt = s.skip.unwrap_or(0.);
            // Before PC1_End starts its white fade, only a fade already
            // launched by Port_Cine can keep progressing.
            return Some(if dt >= 0.4 {
                (WHITE, (dt - 0.4).min(1.))
            } else if t < 1. {
                (WHITE, (t + dt).min(1.))
            } else if t < 5. {
                (WHITE, (2. - t - dt).max(0.))
            } else if t < 7. {
                (BLACK, (t + dt - 5.).min(1.))
            } else if t < 13.65 {
                (WHITE, 0.)
            } else {
                (WHITE, (t + dt - 13.65).min(1.))
            });
        }
        let f = if let Some(t) = s.skip {
            (t / 0.5).min(1.)
        } else if let Some(t) = s.ending {
            (t / 0.5).min(1.)
        } else {
            let cuts: &[f32] = match s.kind {
                Kind::Stop => &[1.5, 12., 23.5, 30.],
                _ => &[1.5],
            };
            cuts.iter()
                .map(|at| (1. - (s.time - at).abs()).max(0.))
                .fold(0., f32::max)
        };
        Some((WHITE, f))
    }
    pub(super) fn alice_pose(&self) -> Option<Transform> {
        let s = self.saved.scene.as_ref()?;
        if !self.scripted() {
            return None;
        }
        Some(match s.kind {
            Kind::Gryphon => self.point("alice_pos2"),
            Kind::Hare => {
                if s.time < 1.5 {
                    s.home?
                } else if s.time < 4. {
                    let a = self.point("alice_start_node");
                    let b = self.point("alice_watch_machine");
                    Transform {
                        translation: a.translation.lerp(b.translation, (s.time - 1.5) / 2.5),
                        rotation: b.rotation,
                    }
                } else if s.time < 16. {
                    self.point("alice_watch_machine")
                } else if s.time < 18. {
                    let a = self.point("alice_watch_machine");
                    let b = self.point("alice_watch_machine2");
                    Transform {
                        translation: a.translation.lerp(b.translation, (s.time - 16.) / 2.),
                        rotation: b.rotation,
                    }
                } else if s.line < 8 {
                    self.point("alice_watch_machine2")
                } else if s.line < 10 {
                    self.point("alice_watch_mouse")
                } else {
                    self.point("alice_watch_hare")
                }
            }
            _ => s.home?,
        })
    }
}
