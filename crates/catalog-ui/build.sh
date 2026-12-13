#!/usr/bin/env bash
# Builds the UI into crates/catalog-ui/dist, which `catalog-server --features ui`
# embeds:
#
#   dist/index.html
#   dist/assets/{boot,catalog_ui,catalog_ui_bg,style}.<hash>.{js,wasm,css}
#
# Asset names carry a hash of their content, so the server can cache them for a
# year and index.html (never cached) picks up new ones.
#
# Needs the wasm32-unknown-unknown target and wasm-bindgen-cli at exactly the
# version of the wasm-bindgen crate in Cargo.lock. wasm-opt (binaryen) is used
# when installed.
set -euo pipefail

ui=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$ui/../.." && pwd)
cd "$root"

want=$(awk '/^name = "wasm-bindgen"$/ {getline; gsub(/version = |"/, ""); print; exit}' Cargo.lock)
have=$(wasm-bindgen --version | awk '{print $2}')
[ "$want" = "$have" ] || { echo "wasm-bindgen-cli $have, but Cargo.lock has $want: cargo install wasm-bindgen-cli --version $want --locked" >&2; exit 1; }

cargo build --release --locked -p catalog-ui --target wasm32-unknown-unknown

out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
# --weak-refs: event handlers are freed with their elements.
wasm-bindgen --target web --weak-refs --no-typescript --out-dir "$out" \
  target/wasm32-unknown-unknown/release/catalog_ui.wasm
if command -v wasm-opt >/dev/null; then
  wasm-opt -Oz --all-features -o "$out/catalog_ui_bg.wasm" "$out/catalog_ui_bg.wasm"
fi

dist="$ui/dist"
rm -rf "$dist"
mkdir -p "$dist/assets"
hash() { sha256sum "$1" | cut -c1-12; }
put() { local f="$1" base="$2" ext="$3" name; name="$base.$(hash "$f").$ext"; cp "$f" "$dist/assets/$name"; echo "$name"; }

wasm=$(put "$out/catalog_ui_bg.wasm" catalog_ui_bg wasm)
js=$(put "$out/catalog_ui.js" catalog_ui js)
css=$(put "$ui/static/style.css" style css)
sed -e "s/@JS@/$js/" -e "s/@WASM@/$wasm/" "$ui/static/boot.js" > "$out/boot.js"
boot=$(put "$out/boot.js" boot js)
sed -e "s/@BOOT@/$boot/" -e "s/@CSS@/$css/" "$ui/static/index.html" > "$dist/index.html"

echo "UI built: $(du -sh "$dist" | cut -f1) in $dist ($(gzip -c "$dist/assets/$wasm" | wc -c) bytes of compressed wasm)"
