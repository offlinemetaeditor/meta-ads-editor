#!/bin/bash
# Builds the Linux release and dist/meta-ads-editor-<version>-linux-<arch>.tar.gz: the two
# programs, the apps-menu entry, the icon and install.sh. Build it on the oldest Linux
# you want to support: the programs need that glibc version or newer (Ubuntu 22.04's
# glibc 2.35 covers the current Ubuntu, Debian, Fedora and Mint).
set -euo pipefail
cd "$(dirname "$0")/../.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
cargo build --release

NAME="meta-ads-editor-$VERSION-linux-$(uname -m)"
STAGE="dist/$NAME"
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp target/release/mae target/release/mae-gui "$STAGE/"
cp packaging/linux/meta-ads-editor.desktop "$STAGE/"
install -m 755 packaging/linux/install.sh "$STAGE/install.sh"
cp assets/logo-256.png "$STAGE/meta-ads-editor.png"
cp assets/logo.svg "$STAGE/meta-ads-editor.svg"
tar -C dist -czf "dist/$NAME.tar.gz" "$NAME"
echo "Built dist/$NAME.tar.gz"
