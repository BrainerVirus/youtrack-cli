#!/usr/bin/env bash
# Packs the binaries of build.yml as installed ytracks expect a release to look:
#   package.sh <version> <folder with ytrack_<os>_<arch>/ and completions/> <output folder>
# The names, the layout and the checksums file are a contract with every ytrack
# already installed (docs/design/rust-port.md); do not change them.
set -euo pipefail

version=$1 in=$(cd "$2" && pwd)
mkdir -p "$3"
out=$(cd "$3" && pwd)
root=$(cd "$(dirname "$0")/../.." && pwd)
date=$(git -C "$root" log -1 --format=%ct)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

for shell in ytrack.bash _ytrack ytrack.fish; do
  test -s "$in/completions/$shell" || { echo "completions/$shell is missing or empty" >&2; exit 1; }
done
for platform in linux_amd64 linux_arm64 darwin_amd64 darwin_arm64 windows_amd64 windows_arm64; do
  exe=ytrack
  case $platform in windows_*) exe=ytrack.exe ;; esac
  dir=$stage/$platform name=ytrack_${version}_$platform
  mkdir -p "$dir/completions"
  cp "$root/LICENSE" "$root/NOTICE" "$root/README.md" "$dir/"
  cp "$in"/completions/* "$dir/completions/"
  install -m 755 "$in/ytrack_$platform/$exe" "$dir/$exe"
  chmod -R u=rwX,go=rX "$dir"
  # Same order, owner and time on every run, so packing a tag again gives the same files.
  find "$dir" -exec touch -h -d "@$date" {} +
  files=(LICENSE NOTICE README.md completions/_ytrack completions/ytrack.bash completions/ytrack.fish "$exe")
  if [ "$exe" = ytrack ]; then
    tar -C "$dir" --owner=0 --group=0 --numeric-owner -cf - "${files[@]}" | gzip -n -9 >"$out/$name.tar.gz"
  else
    rm -f "$out/$name.zip"
    (cd "$dir" && TZ=UTC zip -q -X -9 "$out/$name.zip" "${files[@]}")
  fi
done
cd "$out"
sha256sum "ytrack_${version}_"*.tar.gz "ytrack_${version}_"*.zip >"ytrack_${version}_checksums.txt"
cat "ytrack_${version}_checksums.txt"
