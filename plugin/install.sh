#!/bin/sh
# Builds the plugin and copies it into OpenDeck's plugin folder.
set -e
cd "$(dirname "$0")/.."
cargo build --release
DEST="${XDG_CONFIG_HOME:-$HOME/.config}/opendeck/plugins/io.github.koconnorgit.scene-switcher.sdPlugin"
mkdir -p "$DEST"
cp plugin/manifest.json plugin/pi-scene.html plugin/pi-scene-clear.html plugin/pi-scene-collapse.html "$DEST/"
cp -r plugin/img "$DEST/"
# Replace the binary by rename so a running copy is not overwritten in place.
cp target/release/scene-switcher-plugin "$DEST/.plugin.new"
mv "$DEST/.plugin.new" "$DEST/scene-switcher-plugin-x86_64-unknown-linux-gnu"
echo "Installed to $DEST"
echo "Load it with: ~/.local/bin/OpenDeck.AppImage --reload-plugin io.github.koconnorgit.scene-switcher.sdPlugin (or restart OpenDeck)"
