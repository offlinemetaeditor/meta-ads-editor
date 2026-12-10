#!/bin/bash
# Builds "Meta Ads Offline Editor.app" for both kinds of Mac (Apple Silicon and Intel in
# one bundle) and zips it into dist/. Run it on a Mac with Xcode's command line tools
# and Rust:
#   rustup target add aarch64-apple-darwin x86_64-apple-darwin
#   bash packaging/macos/package.sh
#
# The app is signed ad hoc only. A Mac then asks once before opening it (System Settings
# → Privacy & Security → Open Anyway). To skip that, sign it with a Developer ID and
# notarize it (Apple Developer Program): set SIGN_ID to the certificate's name.
set -euo pipefail
cd "$(dirname "$0")/../.."

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP_NAME="Meta Ads Offline Editor"
APP="dist/$APP_NAME.app"

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --target "$target"
done

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
# The window program is the app; the command line (mae) sits next to it, and `mae gui`
# finds mae-gui there.
for bin in mae-gui mae; do
  lipo -create -output "$APP/Contents/MacOS/$bin" \
    "target/aarch64-apple-darwin/release/$bin" "target/x86_64-apple-darwin/release/$bin"
done
cp assets/mae.icns "$APP/Contents/Resources/mae.icns"
sed "s/@VERSION@/$VERSION/g" packaging/macos/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

if [ -n "${SIGN_ID:-}" ]; then
  # Notarization needs the hardened runtime.
  codesign --force --deep --options runtime --timestamp --sign "$SIGN_ID" "$APP"
else
  codesign --force --deep --sign - "$APP"
fi
codesign --verify --deep --strict "$APP"

ZIP="dist/meta-ads-editor-$VERSION-macos.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
echo "Built $APP and $ZIP"
