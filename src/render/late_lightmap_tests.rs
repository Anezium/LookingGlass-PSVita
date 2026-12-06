//! World layers before a late `$lightmap` stage (playtest of v1.1-rc5, `grounds2` pillars).
use super::*;

fn plan(source: &str) -> (Vec<(Stage, bool)>, bool) {
    let specs = crate::materials::parse(source).unwrap();
    let (name, spec) = specs.iter().next().unwrap();
    (world_layer_plan(name, Some(spec)), detail_before_lightmap(Some(spec)))
}
fn lits(source: &str) -> Vec<bool> {
    plan(source).0.into_iter().map(|(_, lit)| lit).collect()
}

#[test]
fn layers_before_a_late_lightmap_carry_the_lightmap() {
    // `textures/skin/flehblobber`: opaque, alpha, then the lightmap multiplies both.
    let fleh = "fleh\n{\n{\nmap inner.tga\n}\n{\nmap outer.tga\nblendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA\n}\n{\nmap $lightmap\nblendfunc gl_dst_color gl_zero\nrgbgen identity\n}\n}";
    assert_eq!(lits(fleh), [true, true]);
    // Additive layers distribute too; a glow added after the lightmap stays unlit.
    let add = "add\n{\n{\nmap a.tga\n}\n{\nmap b.tga\nblendfunc add\n}\n{\nmap c.tga\nblendfunc gl_src_alpha gl_one\n}\n{\nmap $lightmap\nblendfunc filter\n}\n{\nmap glow.tga\nblendfunc add\n}\n}";
    assert_eq!(lits(add), [true, true, true, false]);
    // A multiplicative layer before the lightmap scales a destination that already carries it.
    let filter = "filter\n{\n{\nmap a.tga\n}\n{\nmap b.tga\nblendfunc filter\n}\n{\nmap c.tga\nblendfunc gl_dst_color gl_src_color\n}\n{\nmap $lightmap\nblendfunc filter\n}\n}";
    assert_eq!(lits(filter), [true, false, false]);
    // DR-03: base, detail, lightmap keeps one lit base and an unlit detail, `clamp(2 b D) L`.
    let detail = "detail\n{\n{\nmap base.tga\n}\n{\nmap d.tga\nblendfunc gl_dst_color gl_src_color\ndetail\n}\n{\nmap $lightmap\nblendfunc gl_dst_color gl_zero\n}\n}";
    let (layers, before) = plan(detail);
    assert!(before);
    assert_eq!(layers.iter().map(|(_, lit)| *lit).collect::<Vec<_>>(), [true, false]);
    // The canonical lightmap-first order is unchanged: only the base folds the lightmap.
    let canonical = "canon\n{\n{\nmap $lightmap\n}\n{\nmap base.tga\nblendfunc filter\n}\n{\nmap over.tga\nblendfunc blend\n}\n}";
    let (layers, _) = plan(canonical);
    assert_eq!(layers.iter().map(|(s, lit)| (s.blend, *lit)).collect::<Vec<_>>(),
        [(Blend::Opaque, true), (Blend::Alpha, false)]);
    // A late lightmap that does not multiply (`gl_dst_color gl_src_color`) is not distributed.
    let double = "double\n{\n{\nmap a.tga\n}\n{\nmap b.tga\nblendfunc blend\n}\n{\nmap $lightmap\nblendfunc gl_dst_color gl_src_color\n}\n}";
    assert_eq!(lits(double), [true, false]);
    // `surfaceparm nolightmap` keeps every layer unlit.
    let unlit = "unlit\n{\nsurfaceparm nolightmap\n{\nmap a.tga\n}\n{\nmap b.tga\nblendfunc blend\n}\n{\nmap $lightmap\nblendfunc filter\n}\n}";
    assert_eq!(lits(unlit), [false, false]);
}

/// Every stock shader whose `$lightmap` stage comes third or later. The script scan in
/// BATTLE-ROYALE-VISUAL-INVESTIGATION.md counts 31 names over every definition; 30 remain
/// after the loader keeps the first file's definition of a duplicated name, as retail does.
/// Each own-colour layer before the lightmap is lit exactly once, no multiplicative layer is
/// lit, nothing after the lightmap is lit, and the detail-before-lightmap shaders keep their
/// DR-03 base.
#[test]
fn stock_late_lightmap_shaders_are_lit_once() -> Result<()> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(()) };
    let mut assets = crate::assets::Assets::open(std::path::Path::new(&base))?;
    let specs = texture::read_materials(&mut assets)?;
    let mut late = Vec::new();
    for (name, spec) in specs.iter() {
        let Some(at) = spec.stages.iter().position(|s| s.images.iter().any(|i| i == "$lightmap")) else { continue };
        if at < 2 { continue; }
        let layers = world_layer_plan(name, Some(spec));
        let before = spec.stages[..at].iter().filter(|s| !s.unsupported).count();
        let multiplies = spec.stages[at].blend == Blend::Filter;
        for (index, (stage, lit)) in layers.iter().enumerate() {
            let own_colour = matches!(stage.blend, Blend::Opaque | Blend::Alpha | Blend::Add | Blend::AlphaAdd);
            let expected = !spec.unlit && (index == 0 || multiplies && index < before && own_colour);
            assert_eq!(*lit, expected, "{name} layer {index} {:?}", stage.blend);
        }
        // `surfaceparm nolightmap` (`grate01_1ash`) leaves every layer unlit, as checked above.
        if detail_before_lightmap(Some(spec)) && !spec.unlit {
            assert!(layers[0].1, "{name}: the DR-03 base stays lit");
            let detail = layers.iter().position(|(s, _)| s.detail).unwrap();
            assert!(!layers[detail].1, "{name}: the detail is not lit twice");
        }
        late.push(name.clone());
    }
    assert_eq!(late.len(), 30, "stock late-lightmap shaders: {late:?}");
    let name = "textures/skin/flehblobber";
    let layers = world_layer_plan(name, specs.get(name));
    assert_eq!(layers.iter().map(|(s, lit)| (s.blend, *lit)).collect::<Vec<_>>(),
        [(Blend::Opaque, true), (Blend::Alpha, true)], "{name}");
    // `q_hearts2_1` and `icewall5_2` have a late-lightmap definition in `chris.shader` and a
    // lightmap-first one in a later `detail_*.shader`; the loader keeps the first, `chris.shader`.
    for name in ["textures/queen/q_hearts2_1", "textures/natural/icewall5_2"] {
        assert!(late.iter().any(|n| n == name), "{name}");
    }
    // The `grounds2` heart patches: both layers before the lightmap carry it.
    let name = "textures/queen/q_hearts2_1";
    let layers = world_layer_plan(name, specs.get(name));
    assert_eq!(layers.iter().map(|(s, lit)| (s.blend, *lit)).collect::<Vec<_>>(),
        [(Blend::Opaque, true), (Blend::Alpha, true)], "{name}");
    // `q_wall1_3` is the reverse: the late-lightmap body is in the later `wall.shader`, and the
    // first file, `detail_queen.shader`, draws a static lightmap-first wall.
    let name = "textures/queen/q_wall1_3";
    let spec = specs.get(name).unwrap();
    assert_eq!(spec.stages[0].images, ["$lightmap"], "{name}");
    assert!(!late.iter().any(|n| n == name), "{name}");
    assert!(spec.stages.iter().flat_map(|s| &s.mods).all(|m| !matches!(m, crate::materials::TcMod::Scroll(_) | crate::materials::TcMod::Turb(_))), "{name}");
    let fleh = world_layer_plan("textures/skin/flehblobber", specs.get("textures/skin/flehblobber"));
    assert_eq!(fleh.iter().map(|(s, _)| s.images[0].as_str()).collect::<Vec<_>>(),
        ["textures/skin/innergoop.tga", "textures/skin/outergoop.tga"]);
    Ok(())
}
