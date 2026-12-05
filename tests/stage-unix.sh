#!/bin/sh
set -eu
target=$1
out=$2
asset=freeze-thaw-$target
mkdir -p "$out"
cp "target/$target/release/freeze-thaw" "$out/$asset"
case $target in
  *-apple-darwin)
    codesign --force --identifier com.meowsigma.freeze-thaw --sign - "$out/$asset"
    codesign --verify --strict "$out/$asset"
    codesign -d --verbose=2 "$out/$asset" 2>&1 |
      grep -Fx 'Identifier=com.meowsigma.freeze-thaw'
    ;;
  x86_64-unknown-linux-musl) cp examples/systemd/freeze-thaw-* "$out/" ;;
esac
cd "$out"
for file in "$asset" freeze-thaw-*.service freeze-thaw-*.timer; do
  [ -f "$file" ] || continue
  shasum -a 256 "$file" > "$file.sha256"
done