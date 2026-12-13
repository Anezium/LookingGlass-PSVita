#!/usr/bin/env bash
# Release build of the PS Vita SELF and VPK.
#
# Usage: tools/vita_release_build.sh --out DIR --lib-dir DIR
#        tools/vita_release_build.sh --check-libraries --lib-dir DIR
#        tools/vita_release_build.sh --private-test --out DIR [--lib-dir DIR]
#
#   --uncapped    embed the uncapped renderer profile instead of the 30 fps one
#   --cap30       accepted for older commands; the 30 fps profile is the default
#   --out DIR      new or empty directory for the artifacts and BUILD.txt
#   --lib-dir DIR  explicitly selected directory containing the pinned LGPL archive.
#                  Release mode validates its bytes before and after the native link.
#   --private-test builds a non-release test package, permitting the SDK archives.
#                  Does not generate or claim qualified release notices.
#   --check-libraries performs only the read-only release-library preflight.
#   --with-updater opt into the extended homebrew permissions required to update
#                  ALICELG01. Set LG_VITA_UPDATE_DEPS to the verified offline cache.
#   --source-bundle NAME  source bundle named in the VPK source offer
#                  (default: alice-lgpl-<head7>.tar.gz)
#   --source-bundle-sha256 HEX  SHA-256 of that bundle, written into the offer
#
# Release mode repacks the VPK with tools/vita_package.py so the package carries
# THIRD_PARTY_NOTICES-vita.txt, the licence texts and SOURCE-OFFER.txt. The ELF
# and every runtime input are unchanged; only packaging differs.
#
# Needs VITASDK, the pinned Rust toolchain with rust-src, and cargo-vita. Refuses a tree with
# uncommitted or untracked files. Honours CARGO_TARGET_DIR, CARGO_BUILD_JOBS and
# CARGO_NET_OFFLINE from the caller. Prints the SHA-256 of the ELF, SELF and VPK.
# LiveArea validation also needs Python3 with Pillow (11.3.0 is pinned for art regeneration).
set -euo pipefail

TOOLCHAIN=nightly-2026-10-11
CARGO_VITA_VERSION=0.2.2
FEATURES=native_timing,vita_renderer,frame_total_only
HEAP_BYTES=$((208 * 1024 * 1024))
APP_VER=01.10
# vdpm package and archive name of each C library linked statically.
SDK_LIBRARIES="vitaGL:libvitaGL.a vitaShaRK:libvitashark.a SceShaccCgExt:libSceShaccCgExt.a libmathneon:libmathneon.a"

out=""
lib_dir=""
private_test=false
updater=false
notice_args=()
check_libraries=false
source_bundle=""
source_bundle_sha256=""
while [ $# -gt 0 ]; do
    case "$1" in
        --out|--lib-dir|--source-bundle|--source-bundle-sha256)
            [ $# -ge 2 ] || { echo "missing value for $1" >&2; exit 2; }
            case "$1" in
                --out) out="$2" ;;
                --lib-dir) lib_dir="$2" ;;
                --source-bundle) source_bundle="$2" ;;
                --source-bundle-sha256) source_bundle_sha256="$2" ;;
            esac
            shift 2 ;;
        --uncapped) FEATURES="$FEATURES,release_uncapped"; shift ;;
        --cap30) shift ;;
        --private-test) private_test=true; shift ;;
        --with-updater) updater=true; shift ;;
        --check-libraries) check_libraries=true; shift ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
[ -n "$out" ] || "$check_libraries" || { echo "usage: $0 --out DIR --lib-dir DIR" >&2; exit 2; }
: "${VITASDK:?VITASDK must point to the Vita SDK}"

repo=$(git -C "$(dirname "$0")" rev-parse --show-toplevel)
cd "$repo"
if "$private_test"; then
    "$check_libraries" && { echo "--check-libraries is a release check, not a private-test bypass" >&2; exit 2; }
    echo "PRIVATE TEST: not a release build; library compatibility/notices are not qualified"
else
    python3 -I "$repo/tools/vita_release_libraries.py" --lib-dir "$lib_dir"
    if "$check_libraries"; then exit 0; fi
fi
if "$updater"; then
    : "${LG_VITA_UPDATE_DEPS:?Run python3 tools/vita_update_deps.py on an isolated directory and set LG_VITA_UPDATE_DEPS to it}"
    if "$private_test"; then
        echo "--with-updater requires a full VPK with licences and release checks" >&2
        exit 2
    fi
    echo "UPDATER: building with extended homebrew permissions for in-place updates"
    FEATURES="$FEATURES,vita_updater"
    notice_args+=(--with-updater)
fi
if [ -n "$(git status --porcelain=v1 --untracked-files=all)" ]; then
    echo "refusing to build: the tree has uncommitted or untracked files" >&2
    exit 1
fi
python3 "$repo/tools/vita_livearea.py"
head=$(git rev-parse HEAD)

mkdir -p "$out"
out=$(cd "$out" && pwd)
[ -z "$(ls -A "$out")" ] || { echo "refusing to build: $out is not empty" >&2; exit 1; }
if [ -n "$lib_dir" ]; then
    lib_dir=$(cd "$lib_dir" && pwd)
fi

rustup run "$TOOLCHAIN" rustc --version >/dev/null
rustup component list --toolchain "$TOOLCHAIN" --installed | grep -q '^rust-src' \
    || { echo "rust-src is missing for $TOOLCHAIN" >&2; exit 1; }
cargo install --list | grep -q "^cargo-vita v$CARGO_VITA_VERSION:" \
    || { echo "cargo-vita $CARGO_VITA_VERSION is required" >&2; exit 1; }

# Path remapping keeps the build machine's directories out of panic locations.
# rustc applies the last matching prefix, so the more specific ones come after HOME.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
rustflags="-C target-feature=-neon"
rustflags="$rustflags --remap-path-prefix=$HOME=/home"
rustflags="$rustflags --remap-path-prefix=$cargo_home=/cargo"
rustflags="$rustflags --remap-path-prefix=$rustup_home=/rustup"
rustflags="$rustflags --remap-path-prefix=$repo=/build/looking-glass"

export RUSTUP_TOOLCHAIN="$TOOLCHAIN"
export RUSTFLAGS="$rustflags"
export CARGO_INCREMENTAL=0
export PATH="$VITASDK/bin:$PATH"
export LG_VITA_LINK_MAP="$out/link.map"
if [ -n "$lib_dir" ]; then
    export LG_VITA_LIB_DIR="$lib_dir"
else
    unset LG_VITA_LIB_DIR
fi
target_dir=${CARGO_TARGET_DIR:-$repo/target}
release="$target_dir/armv7-sony-vita-newlibeabihf/release"
rm -f "$release/looking-glass.elf" "$release/looking-glass.velf" "$release/looking-glass.self" \
      "$release/looking-glass.sfo" "$release/looking-glass.vpk"

start=$(date +%s)
cargo vita build vpk --release --locked --features "$FEATURES" 2>&1 | tee "$out/build.log"
seconds=$(( $(date +%s) - start ))

# Check the archive actually loaded, including every contributing member, before
# copying a candidate package out. An -L flag alone is not selection evidence.
if ! "$private_test"; then
    python3 -I "$repo/tools/vita_release_libraries.py" --lib-dir "$lib_dir" \
        --link-map "$out/link.map" | tee "$out/libraries.txt"
fi

[ "$(git rev-parse HEAD)" = "$head" ] || { echo "HEAD moved during the build" >&2; exit 1; }
[ -z "$(git status --porcelain=v1 --untracked-files=all)" ] || { echo "the tree changed during the build" >&2; exit 1; }

cp "$release/looking-glass.elf" "$out/looking-glass.elf"
if "$updater"; then
    # Cargo stays safe by default. Change permissions only for this explicit
    # variant and repackage the converted binary below.
    "$VITASDK/bin/vita-make-fself" "$release/looking-glass.velf" "$out/eboot.bin"
else
    cp "$release/looking-glass.self" "$out/eboot.bin"
fi
cp "$release/looking-glass.sfo" "$out/param.sfo"
cp "$release/looking-glass.vpk" "$out/looking-glass.vpk"

# Record the final redacted link-map identity and exact contributing object hashes.
# Notices for a release must match the committed text; a private test makes no such claim.
# This runs before packaging because the release VPK carries the notices and licences.
notices_status=0
notices_problem=0
check_status=0
if "$private_test"; then
    echo "PRIVATE TEST ONLY: not a release artifact; release library/notices checks bypassed explicitly." \
        | tee "$out/PRIVATE-TEST.txt"
else
python3 -I "$repo/tools/vita_release_libraries.py" --lib-dir "$lib_dir" --link-map "$out/link.map" \
    --output "$out/library-selection.json" | tee -a "$out/libraries.txt"
python3 -I "$repo/tools/vita_notices.py" "${notice_args[@]}" --link-map "$out/link.map" --output "$out/THIRD_PARTY_NOTICES-vita.txt" \
    --credits-output "$out/CREDITS.txt" \
    || notices_status=$?
if [ "$notices_status" -ne 0 ]; then
    echo "FAIL notices generation" | tee -a "$out/check.txt"
elif { "$updater" && [ "$(shasum -a 256 "$out/THIRD_PARTY_NOTICES-vita.txt" | cut -d' ' -f1)" = "$(cat "$repo/tools/vita_licenses/updater-notices.sha256")" ]; } ||
     { ! "$updater" && cmp -s "$out/THIRD_PARTY_NOTICES-vita.txt" "$repo/THIRD_PARTY_NOTICES-vita.txt"; }; then
    echo "PASS THIRD_PARTY_NOTICES-vita.txt matches this link" | tee -a "$out/check.txt"
    if cmp -s "$out/CREDITS.txt" "$repo/CREDITS.txt"; then
        echo "PASS CREDITS.txt matches the notices generator" | tee -a "$out/check.txt"
    else
        echo "FAIL CREDITS.txt differs from the notices generator" | tee -a "$out/check.txt"
        notices_problem=1
    fi
else
    echo "FAIL THIRD_PARTY_NOTICES-vita.txt differs from the notices generated for this link" | tee -a "$out/check.txt"
    notices_problem=1
fi
check_status=$notices_status
fi
if [ "$notices_status" -ne 0 ] || [ "$notices_problem" -ne 0 ]; then
    echo "release checks failed: notices are missing or uncommitted, refusing to package" >&2
    exit 1
fi

# Repack the VPK with the notices, licence texts and source offer. This uses the
# same VitaSDK commands and flags as the release packaging; the ELF is only read.
if ! "$private_test"; then
    if [ -z "$source_bundle" ]; then
        source_bundle="alice-lgpl-${head:0:7}.tar.gz"
    fi
    package_args=(--vitasdk "$VITASDK" --sfo "$out/param.sfo" --eboot "$out/eboot.bin"
        --elf "$out/looking-glass.elf" --head "$head" --notices "$out/THIRD_PARTY_NOTICES-vita.txt"
        --source-bundle "$source_bundle" --out "$out/looking-glass.vpk")
    if [ -n "$source_bundle_sha256" ]; then
        package_args+=(--source-bundle-sha256 "$source_bundle_sha256")
    fi
    set +e
    python3 -I "$repo/tools/vita_package.py" "${package_args[@]}" | tee -a "$out/check.txt"
    package_pipeline=("${PIPESTATUS[@]}")
    set -e
    if [ "${package_pipeline[0]}" -ne 0 ] || [ "${package_pipeline[1]}" -ne 0 ]; then
        check_status=1
    fi
fi

python3 "$repo/tools/vita_livearea.py" --vpk "$out/looking-glass.vpk" | tee "$out/livearea.txt"

set +e
python3 -I "$repo/tools/vita_release_check.py" \
    --elf "$out/looking-glass.elf" --self "$out/eboot.bin" --sfo "$out/param.sfo" --vpk "$out/looking-glass.vpk" \
    --heap "$HEAP_BYTES" --forbid "$HOME" --sfo-field "APP_VER=$APP_VER" --sfo-field TITLE_ID=ALICELG01 \
    --sfo-field "TITLE=American McGee's Alice" --sfo-field "STITLE=American McGee's Alice" \
    | tee -a "$out/check.txt"
check_pipeline=("${PIPESTATUS[@]}")
if [ "${check_pipeline[0]}" -ne 0 ]; then check_status=1; fi
if [ "${check_pipeline[1]}" -ne 0 ]; then check_status=1; fi
set -e

redact() { sed "s|$HOME|~|g"; }
pacman_db="$VITASDK/var/lib/pacman/local"
{
    echo "head $head"
    if "$private_test"; then echo "mode private-test"; else echo "mode release"; fi
    echo "seconds $seconds"
    echo "toolchain $(rustup run "$TOOLCHAIN" rustc --version)"
    echo "cargo-vita $CARGO_VITA_VERSION"
    echo "features $FEATURES"
    echo "rustflags $RUSTFLAGS" | redact
    echo "lib-dir ${lib_dir:-none}" | redact
    grep -A2 'source = "git+' Cargo.lock | grep '^source' | sed 's/^source = /dependency /'
    echo "sdk-build $(head -n 1 "$VITASDK/version_info.txt" 2>/dev/null || echo unknown)"
    sed -n '2,$p' "$VITASDK/version_info.txt" 2>/dev/null | sed 's/^/sdk-component /'
    # For each library: the vdpm package installed, the archive the linker actually loaded
    # (from the link map), its hash, and whether it is the file that package installed.
    for pair in $SDK_LIBRARIES; do
        package=${pair%%:*}
        archive=${pair#*:}
        installed=$(ls "$pacman_db" 2>/dev/null | grep "^$package-[0-9]" || true)
        path=$(grep -o "[^ (]*/$archive" "$out/link.map" | sort -u | head -n 1 || true)
        if [ -z "$path" ]; then
            echo "linked $archive not-in-link-map package=${installed:-none}"
            continue
        fi
        sha=$(shasum -a 256 "$path" | cut -d' ' -f1)
        packaged=""
        if [ -n "$installed" ]; then
            packaged=$(gzip -dc "$pacman_db/$installed/mtree" | grep "lib/$archive " | grep -o 'sha256digest=[0-9a-f]*' | cut -d= -f2 || true)
        fi
        if [ "$sha" = "$packaged" ]; then origin=same-as-package; else origin=not-the-package-file; fi
        echo "linked $archive sha256=$sha package=${installed:-none} $origin path=$path" | redact
    done
    echo "vitagl-recipe make NO_TEX_COMBINER=1 HAVE_UNFLIPPED_FBOS=1 SINGLE_THREADED_GC=1 HAVE_CUSTOM_HEAP=1 (documented; the archive does not record its flags)"
    cd "$out"
    shasum -a 256 looking-glass.elf eboot.bin looking-glass.vpk
    wc -c eboot.bin looking-glass.vpk
} | tee "$out/BUILD.txt"
# The link map lists absolute archive paths; keep the record, drop the home directory.
sed -i.bak "s|$HOME|~|g" "$out/link.map" && rm -f "$out/link.map.bak"

if [ "$check_status" -ne 0 ] || grep -q '^FAIL' "$out/check.txt"; then
    echo "release checks failed" >&2
    exit 1
fi
if "$updater"; then
    python3 -I "$repo/tools/vita_updater_audit.py" "$out/looking-glass.vpk" "$APP_VER"
    cp "$out/looking-glass.vpk" "$out/looking-glass-updater.vpk"
fi
if "$private_test"; then echo "private test build done: $out"; else echo "release build checks passed: $out"; fi
