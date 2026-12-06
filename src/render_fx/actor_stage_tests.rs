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
    for name in EXTRA_ACTOR_LAYER_SHADERS {
        let s = surface(name);
        assert_eq!(s.layers.len(), 3, "{name}");
        assert_eq!(actor_layer_cap(c, &s), 3, "{name}");
    }
    let s = surface("models/characters/jabberwock/skin01");
    assert_eq!(actor_layer_cap(c, &s), 2);
    Ok(())
}
