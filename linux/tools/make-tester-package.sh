#!/usr/bin/env bash
# Packs a tester build from the WORKING TREE (uncommitted changes included):
#   victory.exe (built with paths remapped), start.sh, linux/, dlls/ (vkd3d-proton
#   built from build/vkd3d-proton, with its patch), LICENSE, README.txt, and the
#   source (a tarball of this tree, and the vkd3d-proton patch) for the GPL offer.
#
#   linux/tools/make-tester-package.sh <version> <victory.exe, remapped> <out folder>
#
# Build the exe first, with the paths remapped (see README.txt, "Building"):
#   CARGO_ENCODED_RUSTFLAGS="$(printf '%s\x1f%s' "--remap-path-prefix=$REPO=/src/victory-linux-nvidia" "--remap-path-prefix=$HOME=/build")" \
#     cargo xwin build --release --locked -p victory --target x86_64-pc-windows-msvc
set -euo pipefail
[[ $# == 3 ]] || { sed -n 2,10p "$0"; exit 2; }
VER="$1"; EXE="$2"; OUT="$3"
REPO="$(cd "$(dirname "$0")/../.." && pwd)"
VKD="$(cd "$REPO/../build/vkd3d-proton" && pwd)"
N="victory-linux-nvidia-$VER"
D="$OUT/$N"

for f in d3d12.dll d3d12core.dll; do
  [[ -f "$VKD/build/libs/${f%.dll}/$f" ]] || { echo "missing $VKD/build/libs/${f%.dll}/$f: run ninja -C build in $VKD" >&2; exit 1; }
done
if strings "$EXE" | grep -qi "/home/\|kai"; then echo "victory.exe holds a home path or a personal name: rebuild it with paths remapped" >&2; exit 1; fi

rm -rf "${OUT:?}/$N" "$OUT/$N.tar.gz" "$OUT/$N.tar.gz.sha256"
mkdir -p "$D/dlls" "$D/linux/wine" "$D/source"
cp "$EXE" "$D/victory.exe"
cp "$REPO/start.sh" "$D/start.sh"
cp "$REPO/linux/start.sh" "$REPO/linux/play.sh" "$REPO/linux/build-wineserver.sh" "$D/linux/"
cp "$REPO"/linux/wine/*.patch "$D/linux/wine/"
cp "$REPO/linux/TESTER-README.txt" "$D/README.txt"
cp "$REPO/LICENSE" "$D/LICENSE"
chmod +x "$D/start.sh" "$D/linux/"*.sh

cp "$VKD/build/libs/d3d12/d3d12.dll" "$VKD/build/libs/d3d12core/d3d12core.dll" "$D/dlls/"
cp "$VKD/LICENSE" "$D/dlls/LICENSE-vkd3d-proton"
git -C "$VKD" diff -- libs > "$D/dlls/vkd3d-proton-local.patch"
cat > "$D/dlls/SOURCES.txt" <<EOF
d3d12.dll and d3d12core.dll: vkd3d-proton 3.2.0, upstream commit 71cae09, with the
local patch vkd3d-proton-local.patch (applied to that commit). Licence: LGPL-2.1
(LICENSE-vkd3d-proton). The patched source is in source/ and the patch is here.
dxgi.dll is not included: DXVK's dxgi.dll (x64) goes here, or Steam's Proton
Experimental is used (see README.txt).
EOF

# The source of this tree (GPL-3.0-or-later), without the working notes, caches, and
# the old launchers and readmes (they name a title and hold a personal name).
tar -C "$REPO/.." -czf "$D/source/victory-linux-nvidia-source.tar.gz" \
  --exclude='victory-linux-nvidia/target' --exclude='victory-linux-nvidia/.git' \
  --exclude='victory-linux-nvidia/docs' --exclude='victory-linux-nvidia/logs' \
  --exclude='*.data' --exclude='victory-linux-nvidia/crates/*/target' \
  --exclude='victory-linux-nvidia/Play-VIctory.cmd' --exclude='victory-linux-nvidia/Play-VIctory-4GB.cmd' \
  --exclude='victory-linux-nvidia/README.md' --exclude='victory-linux-nvidia/linux/RELEASE-README.txt' \
  "$(basename "$REPO")"
cp "$D/dlls/vkd3d-proton-local.patch" "$D/source/"

# Checks before the archive: no home folder, no personal name, no game-name in the text
# the tester sees.
if grep -rIil "/home/\|\bkai\b\|reshun" "$D" --exclude-dir=source >/dev/null; then
  echo "a file in the package holds a home path or a personal name:" >&2
  grep -rIil "/home/\|\bkai\b\|reshun" "$D" --exclude-dir=source >&2; exit 1
fi
if strings "$D/victory.exe" | grep -qi "/home/\|\bkai\b"; then echo "victory.exe has a personal path" >&2; exit 1; fi
(cd "$OUT" && tar -czf "$N.tar.gz" "$N" && sha256sum "$N.tar.gz" > "$N.tar.gz.sha256")
echo "$OUT/$N.tar.gz"
