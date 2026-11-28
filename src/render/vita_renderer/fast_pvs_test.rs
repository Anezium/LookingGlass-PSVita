#![cfg(all(feature = "vita_renderer", not(target_os = "vita")))]

use anyhow::{ensure, Context, Result};
use std::{fs, path::PathBuf, process::Command};

/// Exercises the shipped retained-world grouping, including rank order, deforms and movers.
#[test]
fn fast_pvs_matches_every_map() -> Result<()> {
    let Some(data) = std::env::var_os("LOOKING_GLASS_TEST_DATA")
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
    else {
        println!("SKIP fast PVS proof: set LOOKING_GLASS_TEST_DATA to the game data directory");
        return Ok(());
    };
    let data = data.canonicalize()?;
    let directory = std::env::temp_dir().join(format!("lg-fast-pvs-{}", std::process::id()));
    fs::create_dir(&directory)?;
    struct CleanUp(PathBuf);
    impl Drop for CleanUp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let cleanup = CleanUp(directory);
    let binary = env!("CARGO_BIN_EXE_looking-glass");
    let mut config: serde_json::Value =
        serde_json::from_str(include_str!("../../../configs/PL-v11-2-ship.json"))?;
    config["pvs_method"] = "sources".into();
    config["pvs_cache"] = false.into();
    config["pvs_verify"] = true.into();
    config["pvs_compile_fast"] = true.into();
    config["retained_maps"] = serde_json::json!(["*"]);
    config["legacy_maps"] = serde_json::json!([]);
    let private = cleanup.0.join("private");
    fs::create_dir(&private)?;
    fs::write(
        private.join("vita_renderer.json"),
        serde_json::to_vec(&config)?,
    )?;

    let app = || {
        let mut command = Command::new(binary);
        command.current_dir(&cleanup.0).arg("--data").arg(&data);
        command
    };
    let list = app().arg("--list").output()?;
    ensure!(
        list.status.success(),
        "listing maps failed: {}",
        String::from_utf8_lossy(&list.stderr)
    );
    let maps = String::from_utf8(list.stdout)?;
    let maps: Vec<_> = maps
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('['))
        .collect();
    ensure!(maps.len() == 36, "expected 36 maps, got {maps:?}");

    for map in maps {
        let output = app()
            .args(["--map", map, "--frames", "1"])
            .output()
            .with_context(|| format!("loading map {map}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let pass = stdout.lines().find(|line| {
            line.starts_with("PASS fast PVS matches sources compiler for None and all ")
        });
        ensure!(
            output.status.success() && pass.is_some(),
            "fast PVS proof failed for {map}\n{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        println!("{map}: {}", pass.unwrap());
    }
    Ok(())
}
