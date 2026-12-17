#!/bin/sh
# package-pak.sh [--install <serial> | --zip]: assemble target/pak/Goblin Link.pak from release binaries
# (aarch64, glibc 2.28) and, with --install, copy it to the Brick's Tools list side by side
# with MuseGadget.pak (which is left untouched).
set -eu
HERE=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN="$HERE/target/aarch64-unknown-linux-gnu/release"
OUT="$HERE/target/pak/Goblin Link.pak"
for b in goblind goblin-ui goblinctl goblin-nextui-power; do
    [ -f "$BIN/$b" ] || { echo "missing $BIN/$b: run tools/build-device.sh and cargo zigbuild -p goblind -p goblinctl" >&2; exit 1; }
done
rm -rf "$OUT"
mkdir -p "$OUT/bin"
cp "$HERE/packaging/nextui-pak/launch.sh" "$HERE/packaging/nextui-pak/start-daemon.sh" \
    "$HERE/packaging/nextui-pak/on-boot.sh" "$HERE/packaging/nextui-pak/device-report.sh" "$OUT/"
cp "$BIN/goblind" "$BIN/goblin-ui" "$BIN/goblinctl" "$BIN/goblin-nextui-power" "$OUT/bin/"
cp "$HERE/NOTICE" "$HERE/LICENSE" "$HERE/THIRD-PARTY-LICENSES.txt" "$OUT/"
# Keep the license texts referenced by NOTICE beside the embedded assets' paths.
mkdir -p "$OUT/assets/fonts" "$OUT/assets/icons/lucide" "$OUT/assets/hermes"
cp "$HERE"/assets/fonts/*.txt "$OUT/assets/fonts/"
cp "$HERE/assets/icons/lucide/LICENSE" "$OUT/assets/icons/lucide/"
cp "$HERE/assets/hermes/LICENSE-hermes-agent.txt" "$OUT/assets/hermes/"
# The Pak Store reads pak.json from the repository and expects it in the pak too. Its
# version is the release tag, so it must be the version the binaries were built as.
cp "$HERE/pak.json" "$OUT/pak.json"
VERSION="v$(sed -n 's/^version = "\(.*\)"/\1/p' "$HERE/Cargo.toml" | head -1)"
grep -q "\"version\": \"$VERSION\"" "$HERE/pak.json" || { echo "pak.json does not say version $VERSION (Cargo.toml)" >&2; exit 1; }
python3 "$HERE/tools/release.py" notes > "$OUT/WHATS-NEW.txt"
cp -r "$HERE/packaging/nextui-pak/commands.d" "$OUT/commands.d"
# Platform adapters: goblind finds them at <exe>/../platforms.
mkdir -p "$OUT/platforms"
# Materialize shared source hooks: FAT cards and pak extractors need ordinary files.
for p in "$HERE"/platforms/*/platform.toml; do
    hooks="${p%/platform.toml}/hooks"
    if [ -e "$hooks" ] && [ ! -d "$hooks" ]; then
        echo "$hooks is not a directory: check out the repository with symlinks enabled" >&2
        exit 1
    fi
    cp -rL "${p%/platform.toml}" "$OUT/platforms/"
done
chmod 755 "$OUT/launch.sh" "$OUT/start-daemon.sh" "$OUT/on-boot.sh" "$OUT/device-report.sh" "$OUT/bin/"* "$OUT/platforms/"*/hooks/*.sh 2>/dev/null || true
# Ignore local metadata and boot consent in both the checksum list and archive.
(cd "$OUT" && find . \( -name .DS_Store -o -name __MACOSX -o -name .start-on-boot \) -prune -o \
    -type f ! -path ./SHA256SUMS -exec sha256sum {} + | LC_ALL=C sort -k2 > SHA256SUMS)
du -sh "$OUT"
if [ "${1:-}" = "--zip" ]; then
    # A release archive as the Pak Store wants it: the pak's own contents at the top level
    # (no folder around them), named as pak.json's release_filename says.
    ZIP="$HERE/target/pak/Goblin.Link.pak.zip"
    # Fixed entry dates and order make repacking the same binaries reproducible.
    python3 - "$OUT" "$ZIP" <<'PYTHON'
from pathlib import Path
import sys
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED

root = Path(sys.argv[1])
with ZipFile(sys.argv[2], "w") as archive:
    for path in sorted(root.rglob("*")):
        relative = path.relative_to(root)
        if not path.is_file() or {".DS_Store", "__MACOSX", ".start-on-boot"}.intersection(relative.parts):
            continue
        entry = ZipInfo(relative.as_posix())
        entry.external_attr = (0o100755 if path.stat().st_mode & 0o111 else 0o100644) << 16
        archive.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
PYTHON
    ls -la "$ZIP"
fi
if [ "${1:-}" = "--install" ]; then
    SERIAL="$2"
    DEST="/mnt/SDCARD/Tools/tg5040/Goblin Link.pak"
    adb -s "$SERIAL" shell "rm -rf '$DEST.new' && mkdir -p '$DEST.new'" </dev/null
    adb -s "$SERIAL" push "$OUT/." "$DEST.new/" >/dev/null
    adb -s "$SERIAL" shell "cd '$DEST.new' && sha256sum -c SHA256SUMS >/dev/null && chmod 755 launch.sh start-daemon.sh on-boot.sh device-report.sh bin/* platforms/*/hooks/*.sh && rm -rf '$DEST' && mv '$DEST.new' '$DEST' && echo 'installed $DEST'" </dev/null
fi
