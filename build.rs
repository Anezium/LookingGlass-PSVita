fn reads_sce_headroom(mut script: &str) -> bool {
    let uses_symbol = |code: &str| {
        code.lines().any(|line| {
            let line = line.split_once('#').map_or(line, |(code, _)| code);
            let line = line.split_once("//").map_or(line, |(code, _)| code);
            line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word == "__sce_headroom")
        })
    };
    while let Some((code, comment)) = script.split_once("/*") {
        if uses_symbol(code) {
            return true;
        }
        let Some((_, rest)) = comment.split_once("*/") else { return false };
        script = rest;
    }
    uses_symbol(script)
}

// All updater objects live under OUT_DIR so the existing relink capture
// includes both our C ABI bridge and the exact TLS archives.
fn build_updater(sdk: &str) {
    use std::{env, path::PathBuf, process::Command};
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=LG_VITA_UPDATE_DEPS");
    let cache = PathBuf::from(env::var_os("LG_VITA_UPDATE_DEPS")
        .expect("Set LG_VITA_UPDATE_DEPS and run python3 tools/vita_update_deps.py on that directory"));
    println!("cargo:rerun-if-changed=tools/vita_update_deps.py");
    println!("cargo:rerun-if-changed={}", cache.display());
    assert!(Command::new("python3").args(["-I", "tools/vita_update_deps.py"])
        .arg(&cache).arg("--extract").arg(&out).status().unwrap().success());
    for name in ["http", "dialog"] {
        let source = format!("src/vita_update/{name}.c");
        let object = out.join(format!("{name}.o"));
        println!("cargo:rerun-if-changed={source}");
        assert!(Command::new(format!("{sdk}/bin/arm-vita-eabi-gcc"))
            .args(["-std=gnu11", "-Os", "-fno-ident", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(out.join("include")).arg("-c").arg(source).arg("-o").arg(&object)
            .status().unwrap().success());
        println!("cargo:rustc-link-arg={}", object.display());
    }
    println!("cargo:rustc-link-arg=-Wl,--start-group");
    for lib in ["curl", "mbedtls", "mbedx509", "mbedcrypto"] {
        println!("cargo:rustc-link-arg={}/lib/lib{lib}.a", out.display());
    }
    for lib in ["z", "zstd", "SceNet_stub", "SceNetCtl_stub", "SceSysmodule_stub",
                "SceRtc_stub", "SceAppMgr_stub", "SceIofilemgr_stub", "SceCommonDialog_stub",
                "SceProcessmgr_stub", "SceLibKernel_stub"] {
        println!("cargo:rustc-link-arg=-l{lib}");
    }
    println!("cargo:rustc-link-arg=-Wl,--end-group");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        // Bind persistent GPU binaries to the exact linked vitaGL archive.
        let sdk = std::env::var("VITASDK").expect("VITASDK is required for binary cache identity");
        if std::env::var_os("CARGO_FEATURE_VITA_UPDATER").is_some() {
            build_updater(&sdk);
        }
        // The release script can put a directory of rebuilt C archives ahead of the SDK's.
        println!("cargo:rerun-if-env-changed=LG_VITA_LIB_DIR");
        let lib_dir = std::env::var("LG_VITA_LIB_DIR").ok().filter(|dir| !dir.is_empty());
        if let Some(dir) = &lib_dir {
            println!("cargo:rustc-link-search=native={dir}");
        }
        let archive = lib_dir
            .map(|dir| std::path::Path::new(&dir).join("libvitaGL.a"))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| std::path::Path::new(&sdk).join("arm-vita-eabi/lib/libvitaGL.a"));
        let header = std::path::Path::new(&sdk).join("arm-vita-eabi/include/vitaGL.h");
        println!("cargo:rerun-if-env-changed=VITASDK");
        println!("cargo:rerun-if-changed={}", archive.display());
        println!("cargo:rerun-if-changed={}", header.display());
        let identity = [archive, header].iter().map(|path| {
            let bytes = std::fs::read(path).expect("read vitaGL identity input");
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(bytes))
        }).collect::<Vec<_>>().join(":");
        println!("cargo:rustc-env=LG_VITAGL_ID={identity}");
        for symbol in ["malloc", "calloc", "realloc", "free", "memalign", "_malloc_r", "_calloc_r", "_realloc_r", "_memalign_r", "_free_r", "vglGetProcAddress", "glTexImage2D", "vglSwapBuffers", "sceGxmDisplayQueueAddEntry", "sceDisplaySetFrameBuf", "sceCtrlPeekBufferPositive", "pthread_getspecific", "sceGxmBeginScene", "sceGxmEndScene", "sceDisplayWaitVblankStartMulti", "sceGxmSetFragmentTexture", "sceGxmSetVertexStream", "sceGxmSetVertexProgram", "sceGxmSetFragmentProgram", "sceGxmSetVertexDefaultUniformBuffer", "sceGxmSetFragmentDefaultUniformBuffer", "sceGxmDrawInstanced"] {
            println!("cargo:rustc-link-arg=-Wl,--wrap={symbol}");
        }
        // sceGxm scene calls and the vblank wait: src/gpu_timing.rs, off by default, tail-call the real functions.
        // sceGxm draw state and the draw: src/render/vita_renderer/gxm.rs, off by default, same.
        // pthread_getspecific: A7 D2 lookup counter (src/tls_count.rs); off by default, tail-calls the real function.
        // cargo-vita sets RUSTFLAGS, overriding target rustflags in .cargo/config.toml.
        // The release script asks for a link map to record which archives were linked.
        println!("cargo:rerun-if-env-changed=LG_VITA_LINK_MAP");
        if let Ok(map) = std::env::var("LG_VITA_LINK_MAP") {
            println!("cargo:rustc-link-arg=-Wl,-Map={map}");
        }
        println!("cargo:rustc-link-arg=-Wl,--undefined=sceUserMainThreadStackSize");
        println!("cargo:rustc-link-arg=-Wl,--undefined=_newlib_heap_size_user");
        // RW placement. A fixed `.init_array` start (0x82080000, later 0x82180000) gave the
        // code segment a hard ceiling, and ThinLTO inlining drift moves .text by ~100 KB
        // between merges. Let VitaSDK's armvita.x place RW after RX instead, with 64 KiB of
        // explicit headroom (`__sce_headroom`) before its 64 KiB alignment: that covers the
        // SCE module metadata vita-elf-create appends to the entry segment (3,712 B on int10).
        // `tools/vita_release_check.py` checks the linked ELF and converted SELF layouts on every package.
        // The symbol only works with an armvita.x that reads it: fail the build on an SDK without it.
        let script = std::path::Path::new(&sdk).join("arm-vita-eabi/lib/ldscripts/armvita.x");
        let alt = std::path::Path::new(&sdk).join("arm-vita-eabi/lib/armvita.x");
        let script = if script.is_file() { script } else { alt };
        println!("cargo:rerun-if-changed={}", script.display());
        let text = std::fs::read_to_string(&script).expect("read the VitaSDK armvita.x linker script");
        assert!(reads_sce_headroom(&text), "{} has no __sce_headroom: the RW placement needs it", script.display());
        println!("cargo:rustc-link-arg=-Wl,--defsym=__sce_headroom=0x10000");
        if std::env::var_os("CARGO_FEATURE_VITA_RENDERER").is_some() {
            println!("cargo:rustc-link-arg=-Wl,--wrap=invoke_splashscreen");
            println!("cargo:rustc-link-arg=-Wl,--wrap=_write_r");
            println!("cargo:rustc-link-arg=-Wl,--wrap=_exit");
        }
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // A level change loads the destination while the viewer and outgoing
        // scene are still live. Windows' 1 MiB default exhausts the main thread
        // stack in that path; reserve 8 MiB, with pages committed on demand.
        // RUST_MIN_STACK only affects spawned threads, not the window thread.
        let arg = if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
            "/STACK:8388608"
        } else {
            "-Wl,--stack,8388608"
        };
        println!("cargo:rustc-link-arg={arg}");
    }
}
