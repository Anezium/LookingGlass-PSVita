# LiveArea artwork

The PS Vita LiveArea assets under `vita/sce_sys/` provide the home screen bubble
icon (`icon0.png`, 128×128), LiveArea background (`livearea/contents/bg.png`,
840×500), startup gate banner (`livearea/contents/startup.png`, 280×158), and
UTF-8 CRLF `livearea/contents/template.xml` (`style="psmobile"`,
`format-ver="01.00"`, `content-rev="1"`).

All three PNGs are 8-bit indexed (`P` mode) with up to 256 colours and stay
under 420 KiB, matching PS Vita LiveArea format limits. Their exact SHA-256
digests are pinned in `tools/check_source.py`.

`python3 tools/vita_livearea.py` validates the local assets before compilation,
and `python3 tools/vita_livearea.py --vpk path/to/file.vpk` verifies dimensions,
indexed palette (`<= 256` colours), image/XML size limits, XML references, and
exact archive member bytes after packaging. Pillow is a host packaging check
dependency only, not a runtime dependency. Cargo's static assets root is `vita`,
so `sce_sys` stays in the VPK.

Format references: [VitaSDK samples](https://github.com/vitasdk/samples),
[minimal template](https://github.com/vitasdk/samples/blob/master/hello_world/sce_sys/livearea/contents/template.xml),
and [cargo-vita asset packing](https://github.com/vita-rust/cargo-vita/blob/main/src/commands/build.rs).
