#!/usr/bin/env zsh
set -e

APP_NAME="MacIsland"
VERSION="1.0"
APP_DIR="dist/${APP_NAME}.app"
STAGING_DIR="dist/dmg_staging"
DMG_PATH="dist/${APP_NAME}-${VERSION}.dmg"

echo "Building ${APP_NAME} (release)..."
cargo build --release

echo "Creating ${APP_NAME}.app bundle..."
rm -rf "$APP_DIR" "$STAGING_DIR" "$DMG_PATH"
mkdir -p "${APP_DIR}/Contents/MacOS"
mkdir -p "${APP_DIR}/Contents/Resources"

cp target/release/macisland "${APP_DIR}/Contents/MacOS/macisland"
cp Info.plist "${APP_DIR}/Contents/Info.plist"
chmod +x "${APP_DIR}/Contents/MacOS/macisland"

echo "Packaging ${DMG_PATH}..."
mkdir -p "$STAGING_DIR"
cp -R "$APP_DIR" "$STAGING_DIR/"
ln -s /Applications "${STAGING_DIR}/Applications"

hdiutil create \
  -volname "${APP_NAME}" \
  -srcfolder "$STAGING_DIR" \
  -ov \
  -format UDZO \
  "$DMG_PATH"

rm -rf "$STAGING_DIR"

echo ""
echo "Done! Built:"
ls -lh "$DMG_PATH"
echo "Open folder: open dist"