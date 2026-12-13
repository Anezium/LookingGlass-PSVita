# Alice updates on PlayStation Vita

The optional `looking-glass-updater.vpk` follows the title-screen experience of
[MikuPan for Vita](https://github.com/Anezium/MikuPan-PSVita/tree/feature/native-vita-updater).
It is a separate build of Alice with the same title ID, `ALICELG01`. The standard
build keeps VitaSDK safe mode and has no updater or update traffic.

## First installation

1. Back up `ux0:data/alice/private/`, including the `saves/` directory.
2. Install a trusted updater VPK through VitaShell over the existing Alice
   bubble. This edition needs extended homebrew permissions to write its own
   application files. The two editions replace each other. Keep the existing
   game data in `ux0:data/alice/base/`.
3. Leave at least 100 MiB free on `ux0:`. Start Alice with Wi-Fi connected and
   the system clock set correctly.

The check runs in the background once on a normal launch. You can play offline.
A network error or an empty release list leaves the menu available. A newer
compatible release brings up a native dialog at the main title menu showing
both versions and the download size. **No** dismisses the offer for this
launch. **Yes** downloads the update and restarts the game. Keep Alice open
and the console powered while the progress bar is visible. If restart fails,
reopen Alice from LiveArea.

Choose **Settings → Game → Check for Updates**, turn it off, then select
**Apply** to disable future checks. Turning it on again takes effect on the
next launch. Automatic language selection follows the system language for
English, French, German and Spanish, with English as the fallback.

## What changes during an update

Only the [listed application files](../src/vita_update/files.txt) under
`ux0:app/ALICELG01/` are eligible. Alice leaves the game data, saves, language
packs, settings and unrelated application files alone. The client sends no
files, credentials or save information. It makes HTTPS requests to the public
GitHub release API and, after approval, to GitHub and its release asset hosts.
GitHub supplies the asset digest over the same trust channel. The check relies
on GitHub and control of the repository. It provides no independent signature
from the author.

Alice verifies the size and SHA-256 before opening the VPK. It checks every
entry, reads back the staged files, checks the title and version in `param.sfo`
and verifies the Vita executable header before unmounting `app0:`. Only changed
files move. Alice keeps the previous ones until the new files are in place and
the volume is synced. The SFO and executable move last.

**Recovery after an interruption.** An ordinary replacement failure triggers
rollback. A power cut or a second filesystem error can interrupt even rollback.
If `ux0:data/ALICELG01-update/` remains, preserve it. It can contain recovery
copies called `old-N`, where N is the zero-based line in the file list. Alice
refuses to reuse the directory. Copy it to a PC, reinstall a verified VPK over
the existing bubble with VitaShell, and check that the game and saves load.
Move the leftover directory aside before trying another in-game update.

## Building the updater edition

Start with the [standard release setup](../tools/VITA-RELEASE-LIBRARIES.md)
and its linker capture for the source and relink bundle. Use a clean checkout
and external directories. Download the pinned curl and Mbed TLS packages once.

```sh
export LG_VITA_UPDATE_DEPS="$HOME/alice-updater-deps"
python3 -I tools/vita_update_deps.py "$LG_VITA_UPDATE_DEPS"
bash tools/vita_release_build.sh --with-updater --out "$OUT" --lib-dir "$LG_LIB_DIR"
```

The build verifies the pinned archives again offline, extracts them under
Cargo's output directory, generates notices for the actual link and checks
them against `tools/vita_licenses/updater-notices.sha256`. Review any licence
changes before updating this pin. The build reuses the SDK's zlib and zstd.
It does not replace SDK files. Only the explicit release flag selects the
extended homebrew executable. A bare Cargo build still produces a safe SELF.
Use the same linker capture and release output for `tools/vita_lgpl_bundle.sh`.
The bundle preserves the selected edition when rebuilding the executable.

The [six public certificates](../src/vita_update/roots.pem) come from the
[Mozilla CA store](https://hg.mozilla.org/mozilla-central/file/tip/security/nss/lib/ckfw/builtins/certdata.txt)
under MPL-2.0, via Ubuntu's `ca-certificates` package. They are ISRG Root X1
and X2, Sectigo Public Server Authentication Root E46 and R46, and USERTrust
ECC and RSA Certification Authority. If a certificate change prevents
verification, install a newer trusted VPK manually. Keep peer and host
verification enabled.

## Publishing a compatible release

* Put the exact asset `looking-glass-updater.vpk` on an
  [Alice release](https://github.com/Anezium/LookingGlass-PSVita/releases)
  with its matching source and relink material. Keep the standard VPK and
  the updater VPK in separate build directories. Use distinct source bundle
  names for different builds of the same commit, via `--source-bundle NAME`
  and the corresponding bundle output directory.
* The client reads up to ten [public releases](https://docs.github.com/en/rest/releases/releases#list-releases),
  including prereleases. Drafts are excluded. The highest eligible version
  strictly newer than the installed SFO wins. Each release needs one matching,
  fully uploaded [asset with a size and SHA-256 digest](https://docs.github.com/en/rest/releases/assets#get-a-release-asset).
  The maximum feed size is 512 KiB, download 32 MiB and expanded VPK 64 MiB.
* Set `APP_VER` together in `Cargo.toml`, `tools/vita_release_build.sh` and
  `tools/vita_lgpl_bundle.py`. Match the tag to the SFO. `v1.1` means `01.10`,
  `v2.0-beta` means `02.00`, and both `v2.0.1-beta` and `v2.01` mean `02.01`.
  A tag suffix alone never upgrades an installed version. Increment the number
  for every update, including the transition from a beta to a stable version.
* Keep the inventory stable. A new, removed or renamed member needs a migration
  plan for existing clients. The release builder runs
  `tools/vita_updater_audit.py` before making the updater-named copy.

## Verification

Run the tests from the project root. The optional last test accepts two real
updater VPKs, injects a failure on the final rename, verifies restoration,
then installs and compares every file in a temporary directory. Version 201 in
the example means `02.01`. Omit `LG_UPDATER_FROM_VPK` to use a synthetic `01.00`
installation.

```sh
python3 -B -m unittest discover -s tools -p 'test_vita_*.py'
cargo test --locked --features vita_updater --bin looking-glass
LG_UPDATER_FROM_VPK="$PREVIOUS" LG_UPDATER_TEST_VPK="$OUT/looking-glass-updater.vpk" \
LG_UPDATER_TEST_VERSION=201 cargo test --locked --features vita_updater \
  --bin looking-glass -- --ignored --exact vita_update::tests::real_package
```

Before distribution, test on a backed-up Vita. Check an offline launch, opt-out
across a restart and dismissal without a download. With a newer compatible
release, confirm the regional buttons, progress, restart, installed version,
save loading and absence of another prompt on the next launch.
