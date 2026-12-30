#!/usr/bin/env bash
# Builds "Modometer.vst3" and "Modometer.lv2" in target/bundle. With --install, also copies them to
# ~/.vst3 and ~/.lv2.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release --lib
name="Modometer"
vst3="target/bundle/$name.vst3"
lv2="target/bundle/$name.lv2"
rm -rf target/bundle
mkdir -p "$vst3/Contents/x86_64-linux" "$lv2"
# Both formats are in the same library. Inside the VST3 it must have the bundle's name.
cp target/release/libmodometer.so "$vst3/Contents/x86_64-linux/$name.so"
cp target/release/libmodometer.so "$lv2/$name.so"
# LV2 versions are "minor.micro", and hosts prefer the higher: 1.2.3 becomes 102.3.
IFS=. read -r major minor patch < <(sed -n 's/^version = "\([0-9.]*\).*"/\1/p' Cargo.toml | head -1)
cp resources/lv2/manifest.ttl "$lv2/"
sed "/^#/d; s/@MINOR@/$((major * 100 + minor))/; s/@MICRO@/$patch/" resources/lv2/modometer.ttl > "$lv2/modometer.ttl"
echo "Built $vst3 and $lv2"
if [[ "${1:-}" == "--install" ]]; then
    mkdir -p ~/.vst3 ~/.lv2
    # Also remove the bundle under its old names (MIDI Counter), so hosts don't find the plugin twice.
    rm -rf ~/.vst3/"$name.vst3" ~/.vst3/"MIDI-Counter.vst3" ~/.vst3/"MIDI Counter.vst3" ~/.lv2/"$name.lv2"
    cp -r "$vst3" ~/.vst3/
    cp -r "$lv2" ~/.lv2/
    echo "Installed to ~/.vst3/$name.vst3 and ~/.lv2/$name.lv2"
fi
