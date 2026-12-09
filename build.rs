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

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(vitagl_scaled_stencil_abi)");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("vita") {
        // Bind persistent GPU binaries to the exact linked vitaGL archive.
        let sdk = std::env::var("VITASDK").expect("VITASDK is required for binary cache identity");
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
        // Only this archive has the framebuffer layout verified by the scaled
        // stencil owner. Other VitaGL builds keep the depth-only scaled target.
        if identity.starts_with("6842d410b2571fe4a31d4fe933dd76c5679330a28e80a5c27b1539a534d91b3b:") {
            println!("cargo:rustc-cfg=vitagl_scaled_stencil_abi");
        }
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
        if std::env::var_os("CARGO_FEATURE_ARM3_POOL_OBSERVER").is_some() {
            println!("cargo:rustc-link-arg=-Wl,--wrap=vglReserveUniformCircularPoolBuffer");
        }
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
