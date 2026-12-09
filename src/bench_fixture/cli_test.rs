use std::{fs, process::Command};

#[test]
fn bench_fixture_cli_dispatches_without_assets_and_rejects_conflicting_options() {
    let root = std::env::temp_dir().join(format!("lg-bench-fixture-cli-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_looking-glass")).current_dir(&root)
            .args(args).output().unwrap()
    };
    for args in [&["--bench-fixture"][..], &["--bench-fixture", "--list"][..],
        &["--list", "--bench-fixture", "fixture.json"][..],
        &["--bench-fixture", "fixture.json", "--list"][..]] {
        let result = run(args);
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("--bench-fixture"));
        assert!(!root.join("private").exists());
    }
    fs::write(root.join("fixture.json"), br#"{
        "tier":"live_sim", "version":1, "name":"cli-run", "seed":1, "steps":8,
        "arena":{"boxes":[[[-1000,-1000,-30],[1000,1000,0]]]},
        "guards":[{"kind":"club","feet":[80,0,0.1]}],
        "bot":{"feet":[0,0,0.1],"goals":[]}
    }"#).unwrap();
    for _ in 0..2 {
        let result = run(&["--bench-fixture", "fixture.json"]);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let report: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join("private/bench/cli-run.json")).unwrap()).unwrap();
        assert_eq!(report["steps"], 8);
        assert_eq!(report["digest"].as_str().unwrap().len(), 64);
    }
    assert_eq!(fs::read_dir(root.join("private/bench")).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}
