//! Stock-data checks on the Magma Man skin pose (playtest of v1.1-rc5, `grounds2`).
use super::*;

/// The surfaces a Magma Man draws: `cap_body` and `bot_inner` are hidden by the TIKI.
const DRAWN: [&str; 3] = ["top_torso", "bot_outer", "bot_body"];

fn stock() -> Result<Option<(Assets, ModelData)>> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(None) };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let data = ModelData::load(&mut assets, crate::magma::MODEL, &[])?;
    Ok(Some((assets, data)))
}

/// The model-space Z range of the drawn surfaces under `pose`, per surface.
fn heights(data: &ModelData, pose: &[crate::skeletal::Transform]) -> Vec<(String, f32, f32)> {
    data.skeleton.surfaces.iter().filter(|s| DRAWN.contains(&s.name.as_str())).map(|s| {
        let (lo, hi) = s.vertices.iter().map(|v| v.position(pose).z)
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), z| (lo.min(z), hi.max(z)));
        (s.name.clone(), lo, hi)
    }).collect()
}

#[test]
fn magma_men_are_skinned_with_the_model_space_pose() -> Result<()> {
    let Some((_assets, data)) = stock()? else { return Ok(()) };
    assert_eq!(data.def.scale, 0.75);
    for hidden in ["cap_body", "bot_inner"] { assert!(data.meta.hidden.contains(hidden), "{hidden}"); }
    for name in DRAWN { assert!(data.skeleton.surfaces.iter().any(|s| s.name == name), "{name}"); }

    // The draw's pose is the global pose of the clip sample, not the parent-relative sample.
    let g = crate::magma::Magma::new(Vec3::ZERO, 0., 1., 7);
    let clip = &data.clips[g.clip()];
    let raw = clip.sample(g.sample_time(&data), g.loops());
    let drawn = magma_art::pose(&data, &g);
    let global = data.skeleton.global_pose(&raw);
    assert_eq!(drawn.len(), global.len());
    for (a, b) in drawn.iter().zip(&global) {
        assert_eq!((a.translation, a.rotation), (b.translation, b.rotation));
    }

    // Every clip, at its start, middle and end. Model space has the feet at Z = 0, so the
    // drawn body stays on the floor and a standing torso is over 70 units tall (unscaled).
    // Skinning the parent-relative sample instead sinks the torso at least 15 units under the
    // floor in every sample: the heap of triangles seen in Battle Royale.
    for name in crate::magma::CLIPS {
        let clip = &data.clips[*name];
        for t in [0., clip.duration() * 0.5, clip.duration()] {
            let sample = clip.sample(t, false);
            let upright = heights(&data, &data.skeleton.global_pose(&sample));
            for (surface, lo, hi) in &upright {
                assert!(*lo >= -8. && hi > lo, "{name} t={t} {surface} z {lo}..{hi}");
            }
            let torso = |h: &[(String, f32, f32)]| h.iter().find(|(s, ..)| s == "top_torso").map(|(_, lo, hi)| (*lo, *hi)).unwrap();
            if !name.starts_with("death") {
                assert!(torso(&upright).1 >= 70., "{name} t={t} torso {:?}", torso(&upright));
            }
            let folded = torso(&heights(&data, &sample));
            assert!(folded.0 <= -15., "{name} t={t}: the parent-relative pose is not folded {folded:?}");
        }
    }
    Ok(())
}
