#!/bin/zsh
# Builds claudmagi in release mode, wraps it in a macOS .app bundle with an
# icon, ad-hoc signs it, and installs it into /Applications (falling back to
# ~/Applications). usage: tools/bundle.sh [--no-install]
set -euo pipefail
cd "$(dirname "$0")/.."

NAME=claudmagi
DISPLAY_NAME=Claudmagi
BUNDLE_ID=io.github.justive.claudmagi
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
APP=target/bundle/$NAME.app

cargo build --release
BIN=target/release/$NAME

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$NAME"

# Icon: the circuit board as SVG (kept in assets since the circuit view went,
# #183), rasterised and packed into an .icns.
ICONSET=target/bundle/$NAME.iconset
rm -rf "$ICONSET"; mkdir -p "$ICONSET"
cp assets/icon.svg target/bundle/icon.svg
swift tools/svg2png.swift target/bundle/icon.svg target/bundle/icon-1024.png 1 >/dev/null
# Round the corners the way macOS expects (icons are not masked automatically).
swift tools/round_icon.swift target/bundle/icon-1024.png target/bundle/icon-rounded.png
for size in 16 32 128 256 512; do
  sips -z $size $size target/bundle/icon-rounded.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z $double $double target/bundle/icon-rounded.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/$NAME.icns"

# The embedded D-DIN face is under the SIL OFL 1.1, which asks that every
# copy carry the notice; ship it beside the icon. (#55)
cp assets/fonts/OFL.txt "$APP/Contents/Resources/OFL.txt"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>$DISPLAY_NAME</string>
  <key>CFBundleExecutable</key><string>$NAME</string>
  <key>CFBundleIconFile</key><string>$NAME</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$DISPLAY_NAME</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>NSHighResolutionCapable</key><true/>
  <!-- Asking Chrome which tabs it has open, so a page already open is gone
       to rather than opened again (#273). Without this key macOS denies the
       Apple event instead of offering the prompt. -->
  <key>NSAppleEventsUsageDescription</key><string>Go to a page you already have open instead of opening it again.</string>
  <key>NSHumanReadableCopyright</key><string>MIT</string>
</dict>
</plist>
PLIST

# Signing identity. TCC keys a Full Disk Access grant to the code requirement
# it recorded when you granted it, and for an ad-hoc signature that requirement
# is the binary's own cdhash — so every rebuild silently voided the grant and
# the tab grouping died with it, and toggling the switch off and on did not
# help because the toggle keeps the stored requirement (#69). A certificate
# gives a requirement that outlives rebuilds. Set CLAUDMAGI_SIGN_ID to pick
# one; otherwise the first Developer ID, else the first Apple Development
# certificate in the keychain. Ad-hoc stays the fallback.
find_identity() {
  security find-identity -v -p codesigning 2>/dev/null | awk -v want="$1" '
    index($0, "\"" want) { print $2; exit }'
}
SIGN_ID=${CLAUDMAGI_SIGN_ID:-$(find_identity "Developer ID Application")}
: ${SIGN_ID:=$(find_identity "Apple Development")}
if [[ -n "$SIGN_ID" ]] && codesign --force --deep --sign "$SIGN_ID" "$APP" >/dev/null 2>&1; then
  echo "signed with $SIGN_ID"
else
  if [[ -n "$SIGN_ID" ]]; then
    echo "warning: signing with $SIGN_ID failed, falling back to ad-hoc"
  fi
  codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || echo "warning: ad-hoc codesign failed"
  echo "warning: ad-hoc signature, so Full Disk Access must be re-added after every rebuild"
fi

if [[ "${1:-}" == "--no-install" ]]; then
  echo "built $APP"
  exit 0
fi

DEST=/Applications/$NAME.app
if ! rm -rf "$DEST" 2>/dev/null || ! cp -R "$APP" "$DEST" 2>/dev/null; then
  DEST=$HOME/Applications/$NAME.app
  mkdir -p "$HOME/Applications"
  rm -rf "$DEST"
  cp -R "$APP" "$DEST"
fi
# Nudge LaunchServices so Spotlight/Launchpad pick it up right away.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST" >/dev/null 2>&1 || true
echo "installed $DEST"
