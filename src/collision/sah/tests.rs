use super::*;
fn check(g:&StaticGeometry,a:Vec3,b:Vec3,h:Vec3)->Counts {
    let q=SweepBounds::new(a,b,h);let mut c=Counts::default();
    let expected=g.legacy_trace(a,b,h,&q,&mut Counts::default());
    let actual=g.trace_inner(a,b,h,&q,&mut c);
    let blocked = crate::sim_maps::with_sweep_any(true, || {
        g.sah.as_ref().unwrap().blocked(g, a, b, h, &q, &mut Counts::default())
    }).unwrap_or_else(|| {
        let t = g.legacy_trace(a, b, h, &q, &mut Counts::default());
        t.start_solid || t.fraction < 1.
    });
    assert_eq!(blocked, expected.start_solid || expected.fraction < 1., "unordered a={a:?} b={b:?} half={h:?}");
    assert_eq!(bits(actual),bits(expected),"a={a:?} b={b:?} half={h:?}");c
}
fn accelerated(mut w:World)->World {
    let g=std::sync::Arc::get_mut(&mut w.static_geometry).unwrap();
    g.sah=g.tree.as_ref().map(|t|Hierarchy::build(&g.hulls,t));w
}
#[test]
fn sah_extremes_order_solid_flags_and_fallbacks() {
    let boxes:Vec<_>=(0..300).map(|i|{let p=Vec3::new((i%10)as f32*4.,((i/10)%10)as f32*4.,(i/100)as f32*4.);(p,p+Vec3::ONE*3.)}).collect();
    let w=accelerated(World::fixture(&boxes));let g=&w.static_geometry;
    let values=[0.,-0.,f32::from_bits(1),-f32::from_bits(1),SKIN,-SKIN,3.,4.,1e30,-1e30,f32::MAX,-f32::MAX,f32::INFINITY,f32::NEG_INFINITY,f32::from_bits(0x7fc12345)];
    for &x in &values {for &y in &values {for half in [Vec3::ZERO,Vec3::splat(0.5),PLAYER_HALF,Vec3::splat(-1.),Vec3::splat(f32::MAX)] {
        check(g,Vec3::new(x,y,-0.),Vec3::new(y,x,0.),half);
        check(g,Vec3::new(x,y,3.),Vec3::new(x,y,3.),half);
    }}}
    let c=check(g,Vec3::ZERO,Vec3::ZERO,Vec3::splat(1000.));assert_eq!(c.fallbacks,1);
    assert_eq!(check(g,Vec3::ZERO,Vec3::new(f32::from_bits(1),0.,0.),Vec3::ZERO).fallbacks,1);
    // Equal enter fractions with different normals; negative enter before max(0);
    // an all-solid event preserves the normal contributed earlier in old order.
    let w=accelerated(World::fixture(&[(Vec3::new(0.,-10.,-10.),Vec3::new(1.,10.,10.)),(Vec3::new(-10.,0.,-10.),Vec3::new(10.,1.,10.)),(Vec3::splat(-2.),Vec3::splat(2.))]));
    for a in [Vec3::new(-1.,-1.,0.),Vec3::new(-0.,-0.,0.),Vec3::new(-SKIN/2.,-SKIN/2.,0.),Vec3::ZERO] {
        for b in [Vec3::ONE,Vec3::ZERO,-Vec3::ONE] {check(&w.static_geometry,a,b,Vec3::ZERO);}
    }
    let scope=crate::kernel_alloc::Scope::begin();
    for _ in 0..100 {check(g,Vec3::splat(-1.),Vec3::splat(40.),Vec3::ZERO);}
    assert_eq!(scope.finish(),0);
}
#[test]
fn sah_patches_and_mutable_completion() {
    // `a` is the legacy reference. Its hulls change after construction, so it must not build a
    // hierarchy from the first hull alone, which it would now that collision_sah ships on.
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { crate::collision::set_sah_enabled_for_test(None); } }
    let _reset = Reset;
    crate::collision::set_sah_enabled_for_test(Some(false));
    let mut a=World::fixture(&[(Vec3::splat(50.),Vec3::splat(60.))]);
    crate::collision::set_sah_enabled_for_test(None);
    assert!(a.static_geometry.sah.is_none());
    let g=std::sync::Arc::get_mut(&mut a.static_geometry).unwrap();
    g.hulls.push(triangle_hull(Vec3::ZERO,Vec3::X*10.,Vec3::Y*10.).unwrap());
    g.tree=Some(Node::build(&g.hulls,&mut[0,1]));
    let mut b=accelerated(World::fixture(&[]));b.static_geometry=std::sync::Arc::new(StaticGeometry::new(g.hulls.clone(),g.tree.clone()));
    let g=std::sync::Arc::get_mut(&mut b.static_geometry).unwrap();g.sah=Some(Hierarchy::build(&g.hulls,g.tree.as_ref().unwrap()));
    let mut changed=0;
    for frame in 0..180 {
        let p=Vec3::new((frame%11)as f32,0.,0.);
        for w in [&mut a,&mut b] {
            w.set_dynamic(vec![Collider::box_bounds(p-Vec3::ONE,p+Vec3::ONE)]);
            w.set_settled_supports(vec![Collider::box_bounds(p-Vec3::splat(0.5),p+Vec3::splat(0.5))]);
            w.set_weapon_obstacles(vec![crate::combat::Target{id:7,center:p,half:Vec3::splat(2.)}]);
        }
        for t in [-SKIN,-0.,0.,0.125,5.,10.,10.+SKIN] {for half in [Vec3::ZERO,Vec3::ONE,PLAYER_HALF] {
            let start=Vec3::new(t,t,20.);let end=Vec3::new(t,t,-20.);
            assert_eq!(bits(a.sweep(start,end,half)),bits(b.sweep(start,end,half)));
            assert_eq!(bits(a.sweep_except(start,end,half,Some(7))),bits(b.sweep_except(start,end,half,Some(7))));
            assert_eq!(bits(a.audio_geometry().sweep(start,end)),bits(b.audio_geometry().sweep(start,end)));
            if bits(a.sweep(start,end,half))!=bits(a.static_geometry.legacy_trace(start,end,half,&SweepBounds::new(start,end,half),&mut Counts::default())){changed+=1;}
        }}
    }
    assert!(changed>0);println!("SAH_MUTABLE changes={changed} frames=180");
}
#[test]
#[ignore="requires local assets and recorded 180-frame corpora"]
fn sah_real_maps_corpus_masks_and_load() -> anyhow::Result<()> {
    let output=std::path::PathBuf::from(std::env::var("SAH_OUTPUT")?);
    let mut assets=crate::assets::Assets::open(&std::path::PathBuf::from(std::env::var("LOOKING_GLASS_TEST_DATA")?))?;
    for name in ["hedge3","pandemonium","gvillage","skool2"] {
        let map=Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let data=std::fs::read_to_string(output.join("host").join(format!("{name}-A")).join("sah-corpus.jsonl"))?;
        let rows:Vec<serde_json::Value>=data.lines().map(|s|serde_json::from_str(s).unwrap()).collect();assert_eq!(rows.len(),180);
        let mut world=World::from_bsp(&map)?;
        let g=std::sync::Arc::get_mut(&mut world.static_geometry).unwrap();
        crate::kernel_alloc::heap_begin();let build_start=std::time::Instant::now();
        let hierarchy=Hierarchy::build(&g.hulls,g.tree.as_ref().unwrap());
        let build_ns=build_start.elapsed().as_nanos();let heap=crate::kernel_alloc::heap_finish();
        let storage=hierarchy.storage_bytes();
        println!("SAH_LOAD {}",serde_json::json!({"map":name,"hulls":g.hulls.len(),"nodes":hierarchy.nodes.len(),"certificates":hierarchy.legacy.len(),"build_ns":build_ns,"host_request_retained":heap[0],"host_request_peak_upper_bound":heap[1],"newlib32_retained":heap[2],"newlib32_peak_upper_bound":heap[3],"allocation_calls":heap[4],"storage_bytes":storage,"spatial_node_bytes":std::mem::size_of::<SpatialNode>(),"certificate_bytes":std::mem::size_of::<Certificate>(),"original_bytes":std::mem::size_of::<Original>()}));
        g.sah=Some(hierarchy);let g=&world.static_geometry;
        let mut owner_counts=[[Counts::default();2];5];let mut populations=[0usize;5];
        let v=|s:&serde_json::Value|Vec3::new(f32::from_bits(s[0].as_u64().unwrap()as u32),f32::from_bits(s[1].as_u64().unwrap()as u32),f32::from_bits(s[2].as_u64().unwrap()as u32));
        let mut queries=Vec::new();
        for row in &rows {for q in row["queries"].as_array().unwrap() {
            if q["hulls"].as_u64()!=Some(g.hulls.len()as u64){continue;}
            let owner=q["owner"].as_u64().unwrap()as usize;let a=v(&q["a"]);let b=v(&q["b"]);let h=v(&q["half"]);let query=SweepBounds::new(a,b,h);
            let old=g.legacy_trace(a,b,h,&query,&mut owner_counts[owner][0]);
            let new=g.trace_inner(a,b,h,&query,&mut owner_counts[owner][1]);
            let recorded:[u32;6]=std::array::from_fn(|i|q["trace"][i].as_u64().unwrap()as u32);
            assert_eq!(bits(old),recorded,"recorded {name}");assert_eq!(bits(new),recorded,"SAH {name}");
            populations[owner]+=1;queries.push((owner,a,b,h));
        }}
        for owner in 0..5 {
            let mut rounds=Vec::new();
            for sah_on in [false,true,true,false] {let start=std::time::Instant::now();for _ in 0..5 {for &(o,a,b,h) in &queries {if o==owner {let q=SweepBounds::new(a,b,h);let mut c=Counts::default();std::hint::black_box(if sah_on {g.trace_inner(a,b,h,&q,&mut c)}else{g.legacy_trace(a,b,h,&q,&mut c)});}}}rounds.push(start.elapsed().as_nanos()as f64/(5*populations[owner].max(1))as f64);}
            println!("SAH_CORPUS {}",serde_json::json!({"map":name,"owner":owner,"queries":populations[owner],"mismatches":0,"old":owner_counts[owner][0],"sah":owner_counts[owner][1],"abba_ns_per_query":rounds}));
        }
        let mut masks=vec![0,PLAYER_MASK,1|0x20000,-1,LIQUID_MASK];
        masks.extend(map.shaders.iter().map(|s|s.contents));masks.sort_unstable();masks.dedup();
        let mut checked=0;
        for mask in masks.iter().copied(){
            let w=accelerated(World::from_bsp_mask(&map,mask,true)?);
            for (_,a,b,h) in queries.iter().step_by((queries.len()/200).max(1)) {check(&w.static_geometry,*a,*b,*h);checked+=1;}
            for hull in w.static_geometry.hulls.iter().step_by(100) {
                let p=hull.bounds.min;for h in [Vec3::ZERO,PLAYER_HALF] {check(&w.static_geometry,p,p,h);check(&w.static_geometry,p+Vec3::Z*1000000.,p-Vec3::Z*1000000.,h);checked+=2;}
            }
        }
        println!("SAH_MASKS map={name} distinct_masks={} queries={checked} mismatches=0",masks.len());
    }
    Ok(())
}

#[test]
fn sah_reorders_candidates_but_preserves_raw_enter_and_all_solid_normal() {
    let mut world=accelerated(World::fixture(&[
        (Vec3::new(0.,-10.,-10.),Vec3::new(1.,10.,10.)),
        (Vec3::new(-10.,0.,-10.),Vec3::new(10.,1.,10.)),
        (Vec3::splat(-2.),Vec3::splat(2.)),
    ]));
    let g=std::sync::Arc::get_mut(&mut world.static_geometry).unwrap();
    // Force discovery in the opposite order. The required rank sort, rather
    // than a coincidentally ordered tiny SAH leaf, must establish exactness.
    g.sah.as_mut().unwrap().indices.reverse();
    let a=Vec3::new(-1.,-1.,0.);let b=Vec3::new(1.,1.,0.);
    let mut wrong=Trace::default();
    for i in [1,0,2] {clip_hull(&g.hulls[i],a,b,Vec3::ZERO,&mut wrong);}
    let expected=g.legacy_trace(a,b,Vec3::ZERO,&SweepBounds::new(a,b,Vec3::ZERO),&mut Counts::default());
    assert_eq!(expected.fraction.to_bits(),0f32.to_bits());assert!(expected.all_solid);
    assert_eq!(expected.normal,-Vec3::X);assert_eq!(wrong.normal,-Vec3::Y);
    assert_ne!(bits(expected),bits(wrong));check(g,a,b,Vec3::ZERO);
    let a=Vec3::new(-SKIN/2.,-SKIN/2.,0.);
    let trace=g.legacy_trace(a,b,Vec3::ZERO,&SweepBounds::new(a,b,Vec3::ZERO),&mut Counts::default());
    // Both negative raw enters compare below the already-clamped zero, so the
    // second hull replaces the first normal. Comparing final fractions fails.
    assert_eq!(trace.fraction.to_bits(),0f32.to_bits());assert_eq!(trace.normal,-Vec3::Y);
    check(g,a,b,Vec3::ZERO);
}

#[cfg(feature="vita_renderer")]
#[test]
fn sah_config_is_one_strict_default_on_boolean() {
    use crate::render::vita_renderer::Config;
    // collision_sah, audio_static_cache and skin_actual_consumers ship on, as the console measured them (r25 review M1).
    for c in [Config::default(),serde_json::from_str("{}").unwrap()] {
        assert!(c.collision_sah);assert!(c.audio_static_cache);assert!(!c.phase_census);assert!(c.skin_actual_consumers);
    }
    let c:Config=serde_json::from_str(r#"{"collision_sah":false}"#).unwrap();
    assert!(!c.collision_sah);assert!(c.audio_static_cache);assert!(!c.phase_census);assert!(c.skin_actual_consumers);
    for v in [serde_json::json!(1),serde_json::json!("on"),serde_json::Value::Null] {
        assert!(serde_json::from_value::<Config>(serde_json::json!({"collision_sah":v})).is_err());
    }
}

#[test]
fn shared_footing_matches_legacy_and_builds_sah_once() {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) { crate::collision::set_sah_enabled_for_test(None); } }
    let _reset = Reset;
    let boxes = [(Vec3::new(-100., -100., -2.), Vec3::new(100., 100., 0.))];
    let origin = Vec3::new(0., 0., 10.);
    let bits = |p: Option<Vec3>| p.map(|v| v.to_array().map(f32::to_bits));
    crate::collision::set_sah_enabled_for_test(Some(true));
    let before = builds();
    let main = World::fixture(&boxes);
    assert_eq!(builds(), before + 1, "the main world builds one hierarchy");
    assert!(main.static_geometry.sah.is_some());
    let shared_at = builds();
    let foot = World::footing_shared(main.audio_geometry(), main.min, main.max);
    assert_eq!(builds(), shared_at, "sharing the immutable hierarchy must not build again");
    assert!(std::sync::Arc::ptr_eq(&foot.static_geometry, &main.static_geometry));
    let legacy = World::fixture_unaccelerated(&boxes);
    assert_eq!(builds(), shared_at, "accelerate=false skips the hierarchy even when the switch is on");
    assert!(legacy.static_geometry.sah.is_none());
    let landed = main.actor_footing(origin, PLAYER_CENTER, PLAYER_HALF, 64.);
    assert!(landed.is_some());
    assert_eq!(bits(landed), bits(foot.actor_footing(origin, PLAYER_CENTER, PLAYER_HALF, 64.)));
    assert_eq!(bits(landed), bits(legacy.actor_footing(origin, PLAYER_CENTER, PLAYER_HALF, 64.)));
}
#[test]
fn geometry_share_reuses_only_a_live_bit_identical_geometry() {
    struct Reset;
    impl Drop for Reset { fn drop(&mut self) {
        crate::collision::set_sah_enabled_for_test(None);
        crate::collision::set_geometry_share_for_test(None);
    } }
    let _reset = Reset;
    crate::collision::set_sah_enabled_for_test(Some(true));
    let boxes: Vec<_> = (0..40).map(|i| { let p = Vec3::new(i as f32 * 8., 0., (i % 3) as f32); (p, p + Vec3::splat(5.)) }).collect();
    let hulls = || World::box_hulls(&boxes);
    let bits = |t: Trace| (t.fraction.to_bits(), t.normal.to_array().map(f32::to_bits), t.start_solid, t.all_solid);
    // Off: every world builds its own tree and hierarchy, as before.
    crate::collision::set_geometry_share_for_test(Some(false));
    let before = builds();
    let a = StaticGeometry::shared_or_built(hulls(), true);
    let b = StaticGeometry::shared_or_built(hulls(), true);
    assert_eq!(builds(), before + 2);
    assert!(!std::sync::Arc::ptr_eq(&a, &b));
    drop((a, b));
    // On: the second identical request shares the live first one.
    crate::collision::set_geometry_share_for_test(Some(true));
    let before = builds();
    let first = StaticGeometry::shared_or_built(hulls(), true);
    let second = StaticGeometry::shared_or_built(hulls(), true);
    assert_eq!(builds(), before + 1, "one hierarchy for two identical worlds");
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    // The shared geometry answers exactly what an independent build answers.
    crate::collision::set_geometry_share_for_test(Some(false));
    let independent = StaticGeometry::shared_or_built(hulls(), true);
    crate::collision::set_geometry_share_for_test(Some(true));
    for (s, e, h) in [(Vec3::new(-10., 2., 2.), Vec3::new(400., 2., 2.), Vec3::ZERO),
                      (Vec3::new(3., 3., 50.), Vec3::new(3., 3., -50.), PLAYER_HALF),
                      (Vec3::new(100., -20., 1.), Vec3::new(130., 30., 4.), Vec3::splat(2.))] {
        let q = SweepBounds::new(s, e, h);
        assert_eq!(bits(second.trace(s, e, h, &q).0), bits(independent.trace(s, e, h, &q).0));
    }
    // A different hull set, a one-bit change, or a different acceleration builds anew.
    let mut moved = hulls();
    moved[7].planes[0].distance = f32::from_bits(moved[7].planes[0].distance.to_bits() ^ 1);
    let before = builds();
    let other = StaticGeometry::shared_or_built(moved, true);
    assert_eq!(builds(), before + 1);
    assert!(!std::sync::Arc::ptr_eq(&other, &first));
    let plain = StaticGeometry::shared_or_built(hulls(), false);
    assert!(plain.sah.is_none() && !std::sync::Arc::ptr_eq(&plain, &first), "accelerate=false never takes a hierarchy");
    // A geometry no world owns any more is never revived.
    let weak = std::sync::Arc::downgrade(&first);
    drop((first, second));
    assert!(weak.upgrade().is_none(), "the share list holds no strong reference");
    let before = builds();
    let fresh = StaticGeometry::shared_or_built(hulls(), true);
    assert_eq!(builds(), before + 1);
    drop(fresh);
}

#[test]
fn unordered_boolean_traversal_stops_before_collecting_a_dense_query() {
    let boxes: Vec<_> = (0..300).map(|i| {
        let p = Vec3::new((i % 10) as f32 * 4., ((i / 10) % 10) as f32 * 4., (i / 100) as f32 * 4.);
        (p, p + Vec3::splat(3.))
    }).collect();
    let w = accelerated(World::fixture(&boxes));
    let g = &w.static_geometry;
    let a = Vec3::splat(-1.);
    let b = Vec3::splat(40.);
    let h = Vec3::splat(100.);
    let q = SweepBounds::new(a, b, h);
    let scope = crate::kernel_alloc::Scope::begin();
    let mut counts = Counts::default();
    let answer = crate::sim_maps::with_sweep_any(true, || {
        g.sah.as_ref().unwrap().blocked(g, a, b, h, &q, &mut counts)
    });
    assert_eq!(scope.finish(), 0);
    assert_eq!(answer, Some(true), "no candidate-buffer overflow fallback");
    assert!(counts.tested < 8 && counts.clipped == 1, "{counts:?}");
    let expected = g.legacy_trace(a, b, h, &q, &mut Counts::default());
    assert!(expected.start_solid || expected.fraction < 1.);
}

fn shipped_assets() -> Option<crate::assets::Assets> {
    let dir = std::env::var_os("LOOKING_GLASS_TEST_DATA").map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/Users/anezium/vita-work/alice-data/Alice1/bin/base".into());
    if !dir.is_dir() {
        println!("skipping shipped map case: {} absent", dir.display());
        return None;
    }
    Some(crate::assets::Assets::open(&dir).unwrap())
}
struct SwitchReset;
impl Drop for SwitchReset { fn drop(&mut self) {
    crate::collision::set_sah_enabled_for_test(None);
    crate::collision::set_geometry_share_for_test(None);
} }
#[test]
fn natural_arrival_footing_on_shared_static_matches_legacy_on_hedge3() {
    let _reset = SwitchReset;
    let Some(mut assets) = shipped_assets() else { return; };
    crate::collision::set_sah_enabled_for_test(Some(true));
    let map = crate::bsp::Bsp::parse(&assets.read("maps/hedge3.bsp").unwrap()).unwrap();
    let main = World::from_bsp(&map).unwrap();
    let pose = |(eye, yaw): (Vec3, f32)| (eye.to_array().map(f32::to_bits), yaw.to_bits());
    for entry in [None, Some("hedge3_start1")] {
        let legacy = crate::interaction::spawn_with_static(&map, entry, None);
        let shared = crate::interaction::spawn_with_static(&map, entry, Some(main.audio_geometry()));
        assert_eq!(pose(legacy), pose(shared), "{entry:?}");
    }
}
/// Deterministic sweeps across a world's bounds, as trace bits.
fn probe(world: &World) -> Vec<[u32; 6]> {
    let span = world.max - world.min;
    let at = |i: u32| world.min + span * Vec3::new(
        (i * 37 % 101) as f32 / 101., (i * 53 % 103) as f32 / 103., (i * 71 % 107) as f32 / 107.);
    (0..96).flat_map(|i| [Vec3::splat(0.5), PLAYER_HALF].map(|half| bits(world.sweep(at(i), at(i + 1), half))))
        .collect()
}
#[test]
fn retry_collision_reuses_only_static_data() {
    let _reset = SwitchReset;
    let Some(mut assets) = shipped_assets() else { return; };
    crate::collision::set_sah_enabled_for_test(Some(true));
    // Build an independent, cold geometry as the comparison arm.
    crate::collision::set_geometry_share_for_test(Some(false));
    for name in ["hedge3", "potears1", "gvillage"] {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp")).unwrap()).unwrap();
        let fresh = World::from_bsp(&map).unwrap();
        let mut live = World::from_bsp(&map).unwrap();
        let geometry = live.static_geometry.clone();
        let obstacle = Collider::box_bounds(Vec3::splat(-8.), Vec3::splat(8.));
        live.set_dynamic(vec![obstacle.clone()]);
        live.set_settled_supports(vec![obstacle.clone()]);
        live.set_dynamic_liquids(vec![Liquid { contents: 8, volume: obstacle }]);
        live.set_weapon_obstacles(vec![crate::combat::Target {
            id: 7, center: Vec3::ZERO, half: Vec3::ONE,
        }]);
        live.query_cache_active.set(true);
        live.flight_counts.set([1; 4]);
        for rope in &mut live.traversal.ropes { rope.enabled = false; }
        let reuse = live.take_retry_collision().expect("map player collision");
        drop(live);
        let retry = World::from_bsp_retry(&map, Some(reuse)).unwrap();
        assert!(std::sync::Arc::ptr_eq(&geometry, &retry.static_geometry));
        assert!(crate::collision::same_bits(&fresh.static_geometry.hulls, &retry.static_geometry.hulls));
        assert_eq!((fresh.brush_count, fresh.patch_count), (retry.brush_count, retry.patch_count));
        assert_eq!(fresh.liquids.len(), retry.liquids.len());
        for ((contents, a), (other, b)) in fresh.liquids.iter().zip(&retry.liquids) {
            assert_eq!(contents, other);
            assert!(crate::collision::same_bits(std::slice::from_ref(a), std::slice::from_ref(b)));
        }
        assert_eq!(format!("{:?}", fresh.traversal), format!("{:?}", retry.traversal));
        assert!(retry.dynamic.is_empty() && retry.settled_supports.is_empty());
        assert!(retry.dynamic_liquids.is_empty() && retry.weapon_obstacles.is_empty());
        assert!(retry.query_cache.borrow().is_empty() && !retry.query_cache_active.get());
        assert_eq!(retry.flight_counts.get(), [0; 4]);
        assert_eq!(probe(&fresh), probe(&retry), "{name}");
        eprintln!("RETRY_COLLISION_FIELDS map={name} sweep_fields_exact=192");
    }
}
#[test]
fn transition_releases_pool_static_worlds_and_rollback_restores_them_bit_identical() {
    let _reset = SwitchReset;
    let Some(mut assets) = shipped_assets() else { return; };
    crate::collision::set_sah_enabled_for_test(Some(true));
    crate::collision::set_geometry_share_for_test(Some(true));
    let crate::campaign::Loaded { map, world, mut interactions, .. } = crate::campaign::load_visit(
        &mut assets, "potears1", None, None, Default::default(), false).unwrap();
    let mut before = Vec::new();
    interactions.static_worlds(&mut |w| before.push((probe(w), std::sync::Arc::downgrade(&w.static_geometry),
        std::sync::Arc::ptr_eq(&w.static_geometry, &world.static_geometry))));
    assert_eq!(before.len(), 2, "camera_world and rabbit_world");
    assert_eq!(before.iter().map(|b| b.2).collect::<Vec<_>>(), [true, false], "only camera_world shares the level world");
    assert!(before.iter().all(|b| b.0.iter().any(|t| t[0] != 1f32.to_bits())), "the probes must hit geometry");
    // `unload_scene!`: the level world goes, then the controllers' hold on its geometry.
    drop(world);
    interactions.release_static_worlds();
    let mut released = 0;
    interactions.static_worlds(&mut |w| { released += 1; assert!(w.static_released() && w.static_geometry.hulls.is_empty()); });
    assert_eq!(released, 2);
    assert!(before.iter().all(|b| b.1.upgrade().is_none()), "no static geometry of the outgoing level survives");
    // `rebuild_outgoing`: the recovered level world, then the controllers.
    let world = World::from_bsp(&map).unwrap();
    interactions.restore_static_worlds(&map).unwrap();
    let mut after = Vec::new();
    interactions.static_worlds(&mut |w| { assert!(!w.static_released());
        after.push((probe(w), std::sync::Arc::ptr_eq(&w.static_geometry, &world.static_geometry))); });
    assert_eq!(after, before.into_iter().map(|b| (b.0, b.2)).collect::<Vec<_>>());
    interactions.restore_static_worlds(&map).unwrap();
}
/// Live, non-empty static geometries registered by `shared_or_built` on this thread.
fn live_geometries() -> Vec<std::sync::Arc<StaticGeometry>> {
    crate::collision::LIVE_GEOMETRY.with(|live| live.borrow().iter().filter_map(std::sync::Weak::upgrade)
        .filter(|g| !g.hulls.is_empty()).collect())
}
#[test]
fn every_campaign_visit_releases_and_restores_all_controller_static_worlds() {
    let _reset = SwitchReset;
    let Some(mut assets) = shipped_assets() else { return; };
    crate::collision::set_sah_enabled_for_test(Some(true));
    crate::collision::set_geometry_share_for_test(Some(true));
    let ptrs = |v: &[std::sync::Arc<StaticGeometry>]| v.iter().map(|g| std::sync::Arc::as_ptr(g) as usize).collect::<Vec<_>>();
    let mut holders = 0;
    for &(name, entry) in crate::campaign::route() {
        let before = ptrs(&live_geometries());
        let crate::campaign::Loaded { map, world, mut interactions, .. } = crate::campaign::load_visit(
            &mut assets, name, entry, None, Default::default(), true).unwrap();
        let mut probes = Vec::new();
        interactions.static_worlds(&mut |w| probes.push(probe(w)));
        holders += usize::from(!probes.is_empty());
        drop(world);
        interactions.release_static_worlds();
        // A controller World missing from `static_worlds` keeps its geometry alive here.
        let leaked: Vec<_> = live_geometries().into_iter().filter(|g| !before.contains(&(std::sync::Arc::as_ptr(g) as usize)))
            .map(|g| g.hulls.len()).collect();
        assert!(leaked.is_empty(), "{name} {entry:?}: static geometry survives the release, hulls {leaked:?}");
        let world = World::from_bsp(&map).unwrap();
        interactions.restore_static_worlds(&map).unwrap();
        let mut after = Vec::new();
        interactions.static_worlds(&mut |w| { assert!(!w.static_released()); after.push(probe(w)); });
        assert_eq!(after, probes, "{name} {entry:?}: restored sweeps differ");
        drop((world, interactions));
    }
    assert!(holders >= 10, "only {holders} visits hold controller worlds");
}


#[cfg(feature = "vita_renderer")]
fn bounds_bits(bounds: Bounds) -> ([u32; 3], [u32; 3]) {
    (bounds.min.to_array().map(f32::to_bits), bounds.max.to_array().map(f32::to_bits))
}

#[cfg(feature = "vita_renderer")]
fn assert_tree(base: MedianRef<'_>, fast: MedianRef<'_>) {
    match (base.view(), fast.view()) {
        (MedianView::Leaf(a, x), MedianView::Leaf(b, y)) => {
            assert_eq!(bounds_bits(a), bounds_bits(b));
            assert_eq!(x, y);
        }
        (MedianView::Branch(a, x, y), MedianView::Branch(b, left, right)) => {
            assert_eq!(bounds_bits(a), bounds_bits(b));
            assert_tree(x, left);
            assert_tree(y, right);
        }
        _ => panic!("collision tree shape differs"),
    }
}

#[cfg(feature = "vita_renderer")]
fn assert_same_geometry(a: &StaticGeometry, b: &StaticGeometry) {
    assert!(same_bits(&a.hulls, &b.hulls), "hull planes, order or bounds differ");
    match (&a.tree, &b.tree) {
        (Some(a), Some(b)) => assert_tree(MedianRef::Nested(a), MedianRef::Nested(b)),
        (None, None) => {}
        _ => panic!("collision tree presence differs"),
    }
    assert_eq!(a.flight_grid, b.flight_grid);
    match (&a.sah, &b.sah) {
        (Some(a), Some(b)) => {
            assert_eq!(a.finite, b.finite);
            assert_eq!(a.indices, b.indices);
            assert_eq!(a.nodes.len(), b.nodes.len());
            for (a, b) in a.nodes.iter().zip(&b.nodes) {
                assert_eq!((bounds_bits(a.bounds), a.first, a.second),
                           (bounds_bits(b.bounds), b.first, b.second));
            }
            assert_eq!(a.legacy.len(), b.legacy.len());
            for (a, b) in a.legacy.iter().zip(&b.legacy) {
                assert_eq!((bounds_bits(a.bounds), a.parent), (bounds_bits(b.bounds), b.parent));
            }
            assert_eq!(a.order.len(), b.order.len());
            for (a, b) in a.order.iter().zip(&b.order) {
                assert_eq!((a.hull, a.leaf), (b.hull, b.leaf));
            }
        }
        (None, None) => {}
        _ => panic!("SAH presence differs"),
    }
}

#[cfg(feature = "vita_renderer")]
#[test]
fn fast_collision_matches_curved_patch() -> anyhow::Result<()> {
    use crate::bsp::{MapVertex, Shader, Surface};
    use crate::render::vita_renderer::with_config;
    use macroquad::prelude::Vec2;

    let vertices = (0..15)
        .map(|i| {
            let (x, y) = ((i % 5) as f32, (i / 5) as f32);
            MapVertex {
                position: Vec3::new(x * 4., y * 4., x * y - x * x),
                normal: Vec3::Z,
                uv: Vec2::new(x, y),
                light_uv: Vec2::ZERO,
                color: [255; 4],
            }
        })
        .collect();
    let map = Bsp {
        identity: crate::bsp::Identity::new(),
        vertices,
        surfaces: vec![Surface {
            shader: 0,
            kind: 2,
            first_vertex: 0,
            vertex_count: 15,
            first_index: 0,
            index_count: 0,
            lightmap: -1,
            patch_width: 5,
            patch_height: 3,
        }],
        shaders: vec![Shader { name: "patch".into(), flags: 0, contents: 1 }],
        world_surfaces: 0..1,
        world_min: Vec3::new(0., 0., -16.),
        world_max: Vec3::new(16., 8., 1.),
        visibility: Default::default(),
        difficulty: Default::default(),
        models: vec![],
        fogs: vec![],
        indices: vec![],
        lightmaps: vec![],
        entities: vec![],
        planes: vec![],
        side_planes: vec![],
        brushes: vec![],
        world_brushes: 0..0,
    };
    let surface = &map.surfaces[0];
    let (vertices, indices) = map.triangulate(surface);
    let (mut positions, mut fast_indices) = map.patch_positions(surface);
    let buffers = (positions.as_ptr(), fast_indices.as_ptr());
    for _ in 0..2 {
        map.patch_positions_into(surface, &mut positions, &mut fast_indices);
        assert_eq!(buffers, (positions.as_ptr(), fast_indices.as_ptr()));
        assert_eq!(indices, fast_indices);
        assert_eq!(vertices.len(), positions.len());
        for (vertex, position) in vertices.iter().zip(&positions) {
            assert_eq!(vertex.position.to_array().map(f32::to_bits), position.to_array().map(f32::to_bits));
        }
    }

    let build = |fast, flat| with_config(|c| {
        c.collision_build_fast = fast;
        c.load_fast_r3 = flat;
        c.collision_geometry_share = false;
        c.collision_sah = true;
    }, || World::from_bsp_mask(&map, PLAYER_MASK, true));
    let base = build(false, false)?;
    let uncached = build(false, true)?;
    let fast = build(true, true)?;
    assert_same_geometry(&base.static_geometry, &uncached.static_geometry);
    let (base, fast) = (&base.static_geometry, &fast.static_geometry);
    assert_eq!(base.hulls.len(), 64);
    assert!(base.sah.as_ref().unwrap().nodes.len() > 1);
    assert!(fast.hulls.iter().zip(&base.hulls).any(|(a, b)| a.planes.capacity() < b.planes.capacity()));
    assert_same_geometry(base, fast);
    assert!(triangle_hull_fast(Vec3::ZERO, Vec3::X, Vec3::X * 2.).is_none());
    Ok(())
}

#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
#[test]
fn fast_collision_matches_every_map() -> anyhow::Result<()> {
    use crate::render::vita_renderer::with_config;

    let Some(data) = std::env::var_os("LOOKING_GLASS_TEST_DATA").map(std::path::PathBuf::from)
        .filter(|path| path.is_dir())
    else {
        println!("SKIP fast collision proof: set LOOKING_GLASS_TEST_DATA to the game data directory");
        return Ok(());
    };
    let mut assets = crate::assets::Assets::open(&data)?;
    let maps = assets.maps();
    assert_eq!(maps.len(), 36, "expected the full set of maps");

    for name in maps {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        for mask in [PLAYER_MASK, 1 | 0x20000] {
            // Both worlds must actually build all fields, including the accelerators.
            let build = |fast, prefix, round_two, round_three, round_four| with_config(|c| {
                c.load_fast_r3 = round_three;
                c.load_fast_r4 = round_four;
                c.load_fast_r2 = round_two;
                c.collision_build_fast = fast;
                c.collision_sah_prefix = prefix;
                c.collision_geometry_share = false;
                c.collision_sah = true;
                c.sim_flight_memo = true;
            }, || World::from_bsp_mask(&map, mask, true));
            let base = build(false, false, false, false, false)?;
            let r2 = build(true, true, true, false, false)?;
            let fast = build(true, true, true, true, false)?;
            let round_four = build(true, true, true, true, true)?;
            assert_same_geometry(&base.static_geometry, &r2.static_geometry);
            println!("Comparing {name} mask={mask:#x}");
            for candidate in [&fast, &round_four] {
                assert_eq!(base.brush_count, candidate.brush_count);
                assert_eq!(base.patch_count, candidate.patch_count);
                assert_eq!(bounds_bits(Bounds { min: base.min, max: base.max }),
                           bounds_bits(Bounds { min: candidate.min, max: candidate.max }));
                assert_eq!(base.liquids.len(), candidate.liquids.len());
                for ((kind, a), (other_kind, b)) in base.liquids.iter().zip(&candidate.liquids) {
                    assert_eq!(kind, other_kind);
                    assert!(same_bits(std::slice::from_ref(a), std::slice::from_ref(b)));
                }
                assert_same_geometry(&base.static_geometry, &candidate.static_geometry);
            }
            if mask == PLAYER_MASK {
                let camera = with_config(|c| c.load_fast_r2 = true,
                    || World::player_camera(&map, Some(&fast)))?;
                assert!(std::sync::Arc::ptr_eq(&fast.static_geometry, &camera.static_geometry));
                assert_eq!((camera.brush_count, camera.patch_count), (base.brush_count, base.patch_count));
                assert_eq!(camera.liquids.len(), base.liquids.len());
                for ((kind, a), (other_kind, b)) in camera.liquids.iter().zip(&base.liquids) {
                    assert_eq!(kind, other_kind);
                    assert!(same_bits(std::slice::from_ref(a), std::slice::from_ref(b)));
                }
                assert!(camera.dynamic.is_empty() && camera.settled_supports.is_empty());
            }
            println!("PASS fast collision {name} mask={mask:#x} hulls={}", base.static_geometry.hulls.len());
        }
    }
    Ok(())
}

#[test]
fn retry_reinstalls_camera_sharing_without_retaining_rabbit_geometry() {
    let _reset = SwitchReset;
    let Some(mut assets) = shipped_assets() else { return; };
    crate::collision::set_sah_enabled_for_test(Some(true));
    crate::collision::set_geometry_share_for_test(Some(true));
    let crate::campaign::Loaded { map, mut world, mut interactions, .. } =
        crate::campaign::load_visit(&mut assets, "potears1", None, None, Default::default(), false).unwrap();
    let snapshot = interactions.snapshot();
    let mut before = Vec::new();
    interactions.static_worlds(&mut |w| before.push(std::sync::Arc::downgrade(&w.static_geometry)));
    assert_eq!(before.len(), 2, "camera_world and rabbit_world");
    let player = std::sync::Arc::downgrade(&world.static_geometry);
    assert!(before[0].ptr_eq(&player));
    assert!(!before[1].ptr_eq(&player));

    let reuse = world.take_retry_collision().unwrap();
    drop(world);
    interactions.release_static_worlds();
    assert!(before[1].upgrade().is_none(), "outgoing rabbit world retained");
    let mut restored = World::from_bsp_retry(&map, Some(reuse)).unwrap();
    let mut controllers = crate::interaction::Interactions::load(&map).unwrap();
    controllers.set_entry(&mut assets, &map, "potears1", None).unwrap();
    controllers.restore(&snapshot, &map).unwrap();
    controllers.sync(&mut restored);
    let after_player = std::sync::Arc::downgrade(&restored.static_geometry);
    assert!(player.ptr_eq(&after_player));
    let mut after = Vec::new();
    controllers.static_worlds(&mut |w| after.push(std::sync::Arc::downgrade(&w.static_geometry)));
    assert_eq!(after.len(), 2);
    assert!(after[0].ptr_eq(&after_player), "camera should share player geometry");
    assert!(!after[1].ptr_eq(&after_player), "rabbit must use actor geometry");
    assert!(!after[1].ptr_eq(&before[1]), "rabbit must rebuild, not reuse outgoing geometry");
}

#[test]
fn retry_restores_tower2_controller_liquid_to_the_checkpoint_height() {
    let Some(mut assets) = shipped_assets() else { return; };
    let crate::campaign::Loaded { map, mut world, mut interactions, .. } =
        crate::campaign::load_visit(&mut assets, "tower2", None, None, Default::default(), false).unwrap();
    let checkpoint = interactions.snapshot();
    let dry = World::from_bsp(&map).unwrap();
    let bounds = |w: &World| {
        assert_eq!(w.dynamic_liquids.len(), 1);
        w.dynamic_liquids[0].volume.bounds_for_review().unwrap()
    };
    let (_, checkpoint_max) = bounds(&world);
    let tower = interactions.levels.iter_mut().find(|slot| !slot.ctl.liquids().is_empty()).unwrap();
    // Load the authored state after the first two flushes, where the controller
    // raises the moving water. This is the state that must not cross death.
    tower.ctl.restore(&serde_json::json!({"version":1,"stages":[8.,2.5,null]}), &map).unwrap();
    interactions.sync(&mut world);
    let (lo, hi) = bounds(&world);
    assert!(hi.z > checkpoint_max.z + 1.);
    let probe = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, (hi.z + checkpoint_max.z) * 0.5);
    assert_ne!(world.liquid_at(probe), dry.liquid_at(probe), "raised water must cover the probe");

    let reuse = world.take_retry_collision().unwrap();
    drop(world);
    let mut restored = World::from_bsp_retry(&map, Some(reuse)).unwrap();
    let mut controllers = crate::interaction::Interactions::load(&map).unwrap();
    controllers.set_entry(&mut assets, &map, "tower2", None).unwrap();
    controllers.restore(&checkpoint, &map).unwrap();
    controllers.sync(&mut restored);
    assert_eq!(bounds(&restored).1, checkpoint_max);
    assert_eq!(restored.liquid_at(probe), dry.liquid_at(probe));
}

#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
#[test]
fn round_two_pool_routes_keep_the_camera_and_rabbit_worlds_distinct() -> anyhow::Result<()> {
    use crate::render::vita_renderer::with_config;
    let Some(mut assets) = shipped_assets() else { return Ok(()); };
    with_config(|c| {
        c.load_fast_r2 = true;
        c.collision_geometry_share = false;
    }, || {
        let crate::campaign::Loaded { map, world, mut interactions, .. } =
            crate::campaign::load_visit(&mut assets, "potears1", None, None, Default::default(), false)?;
        let mut backing = Vec::new();
        interactions.static_worlds(&mut |w| backing.push(w.static_geometry.clone()));
        assert_eq!(backing.len(), 2);
        assert!(std::sync::Arc::ptr_eq(&backing[0], &world.static_geometry));
        assert!(!std::sync::Arc::ptr_eq(&backing[1], &world.static_geometry));

        let mut fresh = World::from_bsp(&map)?;
        fresh.release_static();
        let fallback = World::player_camera(&map, Some(&fresh))?;
        assert!(!std::sync::Arc::ptr_eq(&fallback.static_geometry, &fresh.static_geometry));
        assert_same_geometry(&fallback.static_geometry, &world.static_geometry);
        Ok(())
    })
}


#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
#[test]
fn round_four_keep_and_hedge1_share_only_same_mask_footing() -> anyhow::Result<()> {
    use crate::render::vita_renderer::with_config;
    use std::sync::Arc;
    let Some(mut assets) = shipped_assets() else { return Ok(()); };
    for name in ["keep", "hedge1"] {
        let map = Bsp::parse(&assets.read(&format!("maps/{name}.bsp"))?)?;
        let config = |fast| move |c: &mut crate::render::vita_renderer::Config| {
            c.load_fast_r4 = fast;
            c.collision_geometry_share = false;
            c.collision_sah = true;
        };
        with_config(config(true), || -> anyhow::Result<()> {
            let mut player = World::from_bsp(&map)?;
            let baseline = with_config(config(false),
                || World::player_footing(&map, Some(&player)))?;
            assert!(!Arc::ptr_eq(&baseline.static_geometry, &player.static_geometry));

            player.set_dynamic(vec![Collider::box_bounds(-Vec3::ONE, Vec3::ONE)]);
            player.query_cache_active.set(true);
            let footing = World::player_footing(&map, Some(&player))?;
            assert!(Arc::ptr_eq(&footing.static_geometry, &player.static_geometry));
            assert!(footing.dynamic.is_empty() && !footing.query_cache_active.get());
            assert_same_geometry(&baseline.static_geometry, &footing.static_geometry);
            assert_eq!(probe(&baseline), probe(&footing));

            let actor = World::actor_world(&map)?;
            let fallback = World::player_footing(&map, Some(&actor))?;
            assert!(!Arc::ptr_eq(&fallback.static_geometry, &actor.static_geometry));
            assert_same_geometry(&baseline.static_geometry, &fallback.static_geometry);
            Ok(())
        })?;
    }
    Ok(())
}

#[cfg(all(feature = "vita_renderer", not(target_os = "vita")))]
#[test]
fn secondary_player_refuses_other_bsp_and_drained_donors() -> anyhow::Result<()> {
    use crate::render::vita_renderer::with_config;
    use std::sync::Arc;
    let Some(mut assets) = shipped_assets() else { return Ok(()); };
    let bytes = assets.read("maps/potears1.bsp")?;
    let map = Bsp::parse(&bytes)?;
    let reparse = Bsp::parse(&bytes)?;
    let other = Bsp::parse(&assets.read("maps/keep.bsp")?)?;
    with_config(|c| {
        c.load_fast_r2 = true;
        c.load_fast_r4 = true;
        c.collision_geometry_share = false;
    }, || {
        let mut player = World::from_bsp(&map)?;
        let liquid_count = player.liquids.len();
        assert!(liquid_count > 0);
        for create in [World::player_camera, World::player_footing] {
            for target in [&reparse, &other] {
                let fresh = World::from_bsp(target)?;
                let refused = create(target, Some(&player))?;
                assert!(!Arc::ptr_eq(&refused.static_geometry, &player.static_geometry));
                assert_same_geometry(&fresh.static_geometry, &refused.static_geometry);
            }
        }

        let retry = player.take_retry_collision().expect("live donor");
        assert!(player.liquids.is_empty() && player.take_retry_collision().is_none());
        for create in [World::player_camera, World::player_footing] {
            let refused = create(&map, Some(&player))?;
            assert!(!Arc::ptr_eq(&refused.static_geometry, &player.static_geometry));
            assert_eq!(refused.liquids.len(), liquid_count);
        }
        let foreign = World::from_bsp_retry(&other, Some(retry))?;
        assert!(!Arc::ptr_eq(&foreign.static_geometry, &player.static_geometry));
        assert_same_geometry(&World::from_bsp(&other)?.static_geometry, &foreign.static_geometry);

        let (bytes, bsp) = assets.read_bsp("potears1")?;
        let mounted = Bsp::parse_with_identity(&bytes, bsp)?;
        let mut donor = World::from_bsp(&mounted)?;
        let data = donor.take_retry_collision().expect("mounted donor");
        let reparse = Bsp::parse_with_identity(&bytes, bsp)?;
        let restored = World::from_bsp_retry(&reparse, Some(data))?;
        assert!(Arc::ptr_eq(&donor.static_geometry, &restored.static_geometry));
        let camera = World::player_camera(&reparse, Some(&restored))?;
        assert!(Arc::ptr_eq(&restored.static_geometry, &camera.static_geometry));
        assert_eq!(camera.liquids.len(), liquid_count);
        Ok(())
    })
}
