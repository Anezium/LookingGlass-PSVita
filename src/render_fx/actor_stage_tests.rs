//! Stock-data checks on the layers actor and model surfaces keep (playtest of v1.1-rc5 and the
//! full-game bug hunt). Each test returns early without `ALICE_BASE_DIR`.
use super::*;
use crate::materials::Stage;

type Specs = std::rc::Rc<BTreeMap<String, texture::MaterialSpec>>;

fn stock() -> Result<Option<(Assets, Specs)>> {
    let Some(base) = std::env::var_os("ALICE_BASE_DIR") else { return Ok(None) };
    let mut assets = Assets::open(std::path::Path::new(&base))?;
    let specs = texture::read_materials(&mut assets)?;
    Ok(Some((assets, specs)))
}

/// Each TIKI surface of `model`, the shader `register_identified` finds for it with the names
/// the actor loaders pass, and the stages it keeps.
fn surfaces(assets: &mut Assets, specs: &Specs, model: &str) -> Result<Vec<(String, Option<String>, Vec<Stage>)>> {
    let def = assets.parsed_definition(&format!("models/{model}.tik"))?;
    Ok(def.skins.iter().map(|(surface, skin)| {
        let found = surface_spec(&[format!("{}/{skin}", def.path), skin.clone()], specs);
        let (mut stages, _) = surface_stages(found.map(|(_, spec)| spec));
        if stages.is_empty() { stages.push(fallback_stage()); }
        (surface.clone(), found.map(|(name, _)| name.clone()), stages)
    }).collect())
}

fn kept(specs: &Specs, name: &str) -> Vec<Stage> {
    surface_stages(Some(specs.get(name).unwrap_or_else(|| panic!("{name}")))).0
}

/// Ordinary actors keep their diffuse light; a surface without a script draws the lit
/// default layer.
#[test]
fn ordinary_actor_skins_stay_lit() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    for model in ["alice", "cardguard_club", "cardguard_diamond", "cardguard_heart", "cardguard_spade", "c_madhatter"] {
        let found = surfaces(&mut assets, &specs, model)?;
        let mut checked = 0;
        for (surface, shader, stages) in found {
            // The gib caps (`models/fx/fx_caps`) are hidden until a limb is cut.
            if surface == "cap_body" || shader.as_deref().is_some_and(|s| s.starts_with("models/fx/")) { continue; }
            for (index, stage) in stages.iter().enumerate() {
                assert!(!stage.model_unlit(), "{model} {surface} {shader:?} layer {index}");
                checked += 1;
            }
        }
        assert!(checked >= 2, "{model}: {checked} layers");
    }
    Ok(())
}

/// Every molten stage (no `rgbGen`) of the four cooling shaders glows; the crust stages
/// (`rgbGen lightingDiffuse`) stay lit, and the shaders are the DR-24 cap exceptions.
#[test]
fn magma_molten_stages_are_unlit_and_the_crust_is_lit() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    for (name, unlit) in [
        ("models/characters/magmamen/skin01", [true, true, false]),
        ("models/characters/magmamen/magmaskin03", [true, true, false]),
        ("models/characters/magmamen/skin01a", [true, false, false]),
        ("models/characters/magmamen/skin03a", [true, false, false]),
    ] {
        let stages = kept(&specs, name);
        assert_eq!(stages.iter().map(Stage::model_unlit).collect::<Vec<_>>(), unlit, "{name}");
        assert!(stages.iter().zip(unlit).all(|(s, u)| s.rgb_default == u && !s.identity), "{name}");
        assert!(extra_actor_layer(name), "{name}");
    }
    let body = surfaces(&mut assets, &specs, "c_magmamen")?;
    let top = body.iter().find(|(s, ..)| s == "top_torso").unwrap();
    assert_eq!(top.1.as_deref(), Some("models/characters/magmamen/skin01"));
    Ok(())
}

/// H1: the Jabberwock glow (`skin01g.tga`, additive, no `rgbGen`) is unlit, and that does not
/// take it off the actor layer cache or out of the glow subset's material test.
#[test]
fn jabberwock_glow_is_unlit_and_still_simple() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    let found = surfaces(&mut assets, &specs, "c_jabberwock")?;
    let (_, shader, stages) = found.iter().find(|(s, ..)| s == "material1").unwrap();
    assert_eq!(shader.as_deref(), Some("models/characters/jabberwock/skin01"));
    let [base, glow] = stages.as_slice() else { panic!("{stages:?}") };
    assert_eq!((base.blend, glow.blend), (Blend::Alpha, Blend::Add));
    assert!(!base.model_unlit(), "rgbGen lightingDiffuse");
    assert!(glow.model_unlit() && glow.rgb_default && !glow.identity);
    #[cfg(feature = "vita_renderer")]
    {
        assert!(stages.iter().all(actor_cache::simple), "the layer cache accepts both layers");
        assert!(retained::zero_glow::material_pair(base, glow), "the glow subset certifies the pair");
    }
    Ok(())
}

/// The cap exception admits a third layer only for the listed shaders.
#[cfg(feature = "vita_renderer")]
#[test]
fn extra_actor_layer_shaders_keep_three_layers_under_the_ship_cap() -> Result<()> {
    let Some((_assets, specs)) = stock()? else { return Ok(()) };
    let c = crate::render::vita_renderer::config();
    assert_eq!(c.actor_max_layers, 2);
    let surface = |name: &str| {
        let layers = kept(&specs, name).into_iter()
            .map(|stage| Layer { stage, textures: Vec::new(), upload_identities: Vec::new() }).collect::<Vec<_>>();
        Surface {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            label: (false, None),
            layers, transparent: false, preserve_skin: false, actors: RefCell::default(),
            glow_subset: None, extra_actor_layer: extra_actor_layer(name),
        }
    };
    assert_eq!(EXTRA_ACTOR_LAYER_SHADERS.len(), 7);
    for name in EXTRA_ACTOR_LAYER_SHADERS {
        let s = surface(name);
        assert_eq!(s.layers.len(), 3, "{name}");
        assert_eq!(actor_layer_cap(c, &s), 3, "{name}");
    }
    let s = surface("models/characters/jabberwock/skin01");
    assert_eq!(actor_layer_cap(c, &s), 2);
    Ok(())
}

/// A1: the King's ball and Heart staff skins are a lightmap-first world shader on a model.
/// The skin after the dropped `$lightmap` covers the frame instead of multiplying it.
#[test]
fn lightmap_first_model_skins_cover_the_frame() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    let mut seen = Vec::new();
    for model in ["prj_kingball", "prj_kingballseek", "w_kingball", "w_heartstaff"] {
        for (surface, shader, stages) in surfaces(&mut assets, &specs, model)? {
            let Some(shader) = shader.filter(|s| s.ends_with("king_ball/skin01") || s.ends_with("heartstaff/skin01")) else { continue };
            assert_eq!(stages.iter().map(|s| s.blend).collect::<Vec<_>>(), [Blend::Opaque, Blend::Add], "{model} {surface}");
            assert!(stages[0].identity && stages[0].model_unlit(), "{model} {surface}: the skin stays unlit");
            assert!(stages[1].rgb.is_some(), "{model} {surface}: the pulsing glow keeps its wave");
            seen.push((model, shader));
        }
    }
    for model in ["prj_kingball", "prj_kingballseek", "w_kingball", "w_heartstaff"] {
        assert!(seen.iter().any(|(m, _)| *m == model), "{model}: {seen:?}");
    }
    // The rule needs the opaque lightmap base: a shader that starts with its own filter keeps it.
    let specs = crate::materials::parse("own\n{\n{\nmap a.tga\nblendfunc filter\n}\n}").unwrap();
    assert_eq!(surface_stages(specs.get("own")).0[0].blend, Blend::Filter);
    Ok(())
}

/// A2: the Torch Gnome lantern and the Centipede boss glow keep all three stages.
#[test]
fn torch_gnome_lantern_and_centipede_glow_are_cap_exceptions() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    for (model, shader) in [("c_torchgnome", "torchgnome_ball"), ("c_centipede", "models/characters/centipede/skin02")] {
        let found = surfaces(&mut assets, &specs, model)?;
        let (_, _, stages) = found.iter().find(|(_, s, _)| s.as_deref() == Some(shader))
            .unwrap_or_else(|| panic!("{model}: {:?}", found.iter().map(|(a, b, _)| (a, b)).collect::<Vec<_>>()));
        assert_eq!(stages.len(), 3, "{model} {shader}");
        assert!(extra_actor_layer(shader), "{shader}");
    }
    Ok(())
}

/// R1: the Rage Box pickup (`w_ragebox`) resolves to `models/weapons/ragebox/skin01` and keeps
/// both glow stages and the box art under the ship cap of 2.
#[test]
fn rage_box_keeps_its_box_art_under_the_ship_cap() -> Result<()> {
    let Some((mut assets, specs)) = stock()? else { return Ok(()) };
    let shader = "models/weapons/ragebox/skin01";
    let found = surfaces(&mut assets, &specs, "w_ragebox")?;
    let (_, _, stages) = found.iter().find(|(_, s, _)| s.as_deref() == Some(shader))
        .unwrap_or_else(|| panic!("{:?}", found.iter().map(|(a, b, _)| (a, b)).collect::<Vec<_>>()));
    assert_eq!(stages.iter().map(|s| s.blend).collect::<Vec<_>>(), [Blend::Opaque, Blend::Add, Blend::Alpha]);
    assert_eq!(stages[2].images, ["models/weapons/ragebox/skin01.tga"], "the box art is the third stage");
    assert!(extra_actor_layer(shader));
    #[cfg(feature = "vita_renderer")]
    {
        let c = crate::render::vita_renderer::config();
        assert_eq!(c.actor_max_layers, 2);
        let surface = Surface {
            #[cfg(all(feature="sim_maps_probe",not(target_os="vita")))]
            label: (false, None),
            layers: stages.iter().cloned().map(|stage| Layer { stage, textures: Vec::new(), upload_identities: Vec::new() }).collect(),
            transparent: false, preserve_skin: false, actors: RefCell::default(),
            glow_subset: None, extra_actor_layer: extra_actor_layer(shader),
        };
        assert_eq!(actor_layer_cap(c, &surface), 3);
    }
    Ok(())
}
