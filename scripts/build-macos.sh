#!/usr/bin/env bash
# build-macos.sh — Build and ad-hoc sign dist/Lyra.app for local macOS Apple Silicon testing.
#
# Does NOT require a paid Apple Developer membership or full Xcode.app (only
# Xcode Command Line Tools and Rust). Note: ad-hoc signed builds cannot enable
# restricted Apple Developer entitlements (e.g. MusicKit App Service for developer
# tokens) or pass Gatekeeper notarization for public distribution.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
APP="$REPO/dist/Lyra.app"
CARGO="${CARGO:-$HOME/.cargo/bin/cargo}"
PROFILE="${LYRA_PROFILE:-release}"
CARGO_ARGS=(--bin lyra -p lyra-app)
BIN_DIR="$REPO/target/debug"

if [ "$PROFILE" = "release" ]; then
    CARGO_ARGS+=(--release)
    BIN_DIR="$REPO/target/release"
fi

echo "==> Building lyra ($PROFILE) for macOS ARM64..."
"$CARGO" build --manifest-path "$REPO/Cargo.toml" "${CARGO_ARGS[@]}"

echo "==> Assembling $APP..."
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/lyra" "$APP/Contents/MacOS/lyra"
if ! otool -l "$APP/Contents/MacOS/lyra" | grep -q "/usr/lib/swift"; then
    install_name_tool -add_rpath /usr/lib/swift "$APP/Contents/MacOS/lyra"
fi
cp "$REPO/packaging/macos/Info.plist" "$APP/Contents/Info.plist"

echo "==> Ad-hoc signing $APP..."
codesign --force --sign - "$APP"
codesign -dv --verbose=2 "$APP" 2>&1 || true

echo "==> Done: $APP"
echo "    Launch mock mode: \"$APP/Contents/MacOS/lyra\" --mock"
echo "    Launch MusicKit:  open \"$APP\""
