#!/usr/bin/env bash
# Build the jcode+ release artifacts for Linux and macOS (the Windows ones come from package.ps1).
#
#   Linux (x86_64 or aarch64, matching the build machine):
#     dist/jcode-plus-<version>-linux-<arch>.tar.gz   portable: extract and run ./jcode-plus
#     dist/jcode-plus_<version>_<debarch>.deb          installer: sudo apt install ./jcode-plus_*.deb
#   macOS (universal: Apple silicon + Intel):
#     dist/jcode-plus-<version>-macos-universal.dmg    installer: drag jcode+ to Applications
#     dist/jcode-plus-<version>-macos-universal.zip    the app bundle on its own
#
# Usage: scripts/package-unix.sh <version> [--skip-build]
set -euo pipefail

VERSION="${1:?usage: scripts/package-unix.sh <version> [--skip-build]}"
VERSION="${VERSION#v}"
SKIP_BUILD="${2:-}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"
NAME="jcode-plus"
mkdir -p "$DIST"
# Baked into the binary so the auto-updater knows which release it is.
export JCODE_PLUS_VERSION="$VERSION"

copy_docs() {
    cp "$ROOT/README.md" "$ROOT/LICENSE-APACHE" "$ROOT/LICENSE-MIT" "$1/"
}

build() {
    [ "$SKIP_BUILD" = "--skip-build" ] && return
    cargo build --release --locked -p alacritty --bin "$NAME" "$@"
}

package_linux() {
    local arch debarch bin stage tarball deb
    arch="$(uname -m)"
    case "$arch" in
        x86_64) debarch=amd64; arch=x64 ;;
        aarch64 | arm64) debarch=arm64; arch=arm64 ;;
        *) debarch="$arch" ;;
    esac
    build
    bin="$ROOT/target/release/$NAME"
    strip "$bin" 2> /dev/null || true

    # Portable tarball: the marker keeps settings in .jcode-plus/ next to the binary.
    stage="$DIST/$NAME-$VERSION-linux-$arch"
    rm -rf "$stage" && mkdir -p "$stage"
    install -m 755 "$bin" "$stage/$NAME"
    install -m 644 "$ROOT/extra/linux/jcode-plus.desktop" "$stage/"
    install -m 644 "$ROOT/extra/logo/jcode-plus-256.png" "$stage/jcode-plus.png"
    copy_docs "$stage"
    cat > "$stage/portable.txt" << 'EOF'
This copy of jcode+ is portable: settings, themes and the saved workspace live in the
.jcode-plus folder next to the jcode-plus binary. Delete this file to use ~/.config/jcode+ instead.
EOF
    tarball="$DIST/$NAME-$VERSION-linux-$arch.tar.gz"
    tar -C "$DIST" -czf "$tarball" "$(basename "$stage")"
    rm -rf "$stage"
    echo "Portable tarball: $tarball"

    # Debian package: binary in /usr/bin, desktop entry and icons for the app launcher.
    stage="$DIST/deb-root"
    rm -rf "$stage"
    install -Dm 755 "$bin" "$stage/usr/bin/$NAME"
    install -Dm 644 "$ROOT/extra/linux/jcode-plus.desktop" "$stage/usr/share/applications/jcode-plus.desktop"
    for size in 256 512; do
        install -Dm 644 "$ROOT/extra/logo/jcode-plus-$size.png" \
            "$stage/usr/share/icons/hicolor/${size}x${size}/apps/jcode-plus.png"
    done
    install -Dm 644 "$ROOT/extra/logo/jcode-plus.svg" "$stage/usr/share/icons/hicolor/scalable/apps/jcode-plus.svg"
    install -Dm 644 "$ROOT/README.md" "$stage/usr/share/doc/$NAME/README.md"
    install -Dm 644 "$ROOT/LICENSE-APACHE" "$stage/usr/share/doc/$NAME/LICENSE-APACHE"
    install -Dm 644 "$ROOT/LICENSE-MIT" "$stage/usr/share/doc/$NAME/LICENSE-MIT"
    mkdir -p "$stage/DEBIAN"
    cat > "$stage/DEBIAN/control" << EOF
Package: $NAME
Version: $VERSION
Section: devel
Priority: optional
Architecture: $debarch
Maintainer: jcode+ contributors
Installed-Size: $(du -sk "$stage/usr" | cut -f1)
Depends: libc6, libfontconfig1, libfreetype6, libxkbcommon0, libxcb1, libegl1 | libgl1
Recommends: libwayland-client0, libxkbcommon-x11-0, libxcursor1, libxi6, libxrandr2
Homepage: https://github.com/lukaisimcard/jcode-plus
Description: GPU-accelerated workspace for the jcode coding agent
 jcode+ runs jcode in tabs and splits with inline images, Mermaid diagrams,
 projects, themes and desktop notifications. Built on Alacritty.
EOF
    deb="$DIST/${NAME}_${VERSION}_${debarch}.deb"
    dpkg-deb --root-owner-group --build "$stage" "$deb"
    rm -rf "$stage"
    echo "Debian package: $deb"
}

package_macos() {
    local targets=(x86_64-apple-darwin aarch64-apple-darwin)
    local bin app stage dmg zip
    if [ "$SKIP_BUILD" != "--skip-build" ]; then
        for t in "${targets[@]}"; do
            rustup target add "$t" > /dev/null
            MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --locked -p alacritty --bin "$NAME" --target "$t"
        done
    fi
    bin="$DIST/$NAME-universal"
    lipo "$ROOT/target/x86_64-apple-darwin/release/$NAME" "$ROOT/target/aarch64-apple-darwin/release/$NAME" \
        -create -output "$bin"

    # App bundle.
    app="$DIST/jcode+.app"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    mv "$bin" "$app/Contents/MacOS/$NAME"
    sed -e "s/@VERSION@/$VERSION/g" "$ROOT/extra/osx/Info.plist.in" > "$app/Contents/Info.plist"
    make_icns "$app/Contents/Resources/jcode-plus.icns"
    cp "$ROOT/LICENSE-APACHE" "$ROOT/LICENSE-MIT" "$app/Contents/Resources/"
    # Ad-hoc signature: required for Apple silicon to launch the binary at all.
    codesign --force --deep --sign - "$app"

    zip="$DIST/$NAME-$VERSION-macos-universal.zip"
    rm -f "$zip"
    (cd "$DIST" && ditto -c -k --sequesterRsrc --keepParent "jcode+.app" "$zip")
    echo "App zip: $zip"

    # Disk image with an Applications shortcut to drag the app onto.
    stage="$DIST/dmg-root"
    rm -rf "$stage" && mkdir -p "$stage"
    cp -R "$app" "$stage/"
    ln -s /Applications "$stage/Applications"
    copy_docs "$stage"
    dmg="$DIST/$NAME-$VERSION-macos-universal.dmg"
    rm -f "$dmg"
    hdiutil create -volname "jcode+ $VERSION" -srcfolder "$stage" -ov -format UDZO "$dmg" > /dev/null
    rm -rf "$stage" "$app"
    echo "Disk image: $dmg"
}

make_icns() {
    local iconset="$DIST/jcode-plus.iconset" src="$ROOT/extra/logo/jcode-plus-1024.png"
    rm -rf "$iconset" && mkdir -p "$iconset"
    for size in 16 32 128 256 512; do
        sips -z "$size" "$size" "$src" --out "$iconset/icon_${size}x${size}.png" > /dev/null
        sips -z $((size * 2)) $((size * 2)) "$src" --out "$iconset/icon_${size}x${size}@2x.png" > /dev/null
    done
    iconutil -c icns "$iconset" -o "$1"
    rm -rf "$iconset"
}

case "$(uname -s)" in
    Linux) package_linux ;;
    Darwin) package_macos ;;
    *) echo "unsupported OS $(uname -s); use scripts/package.ps1 on Windows" >&2; exit 1 ;;
esac
