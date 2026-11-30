#!/bin/sh
# jcode+ update helper (macOS / Linux). Started detached by jcode+ when it quits with a
# downloaded update: waits for jcode+ to exit, installs the update and optionally starts it
# again. Kind "macos" swaps the .app bundle at TARGET for the one in the zip; kind "tarball"
# copies the extracted portable folder over TARGET.
#
# Usage: apply_update.sh PID KIND ASSET TARGET EXE VERSION RELAUNCH
PID="$1"; KIND="$2"; ASSET="$3"; TARGET="$4"; EXE="$5"; VERSION="$6"; RELAUNCH="$7"
DIR="$(cd "$(dirname "$0")" && pwd)"
LOG="$DIR/update.log"
TMP="$DIR/extract"
OK=1

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*" >> "$LOG"; }
fail() { log "update to $VERSION failed: $*"; echo "$VERSION" > "$DIR/failed.txt"; OK=0; }

log "updating to $VERSION ($KIND) in $TARGET"
i=0
while kill -0 "$PID" 2> /dev/null && [ "$i" -lt 240 ]; do
    sleep 0.5
    i=$((i + 1))
done

rm -rf "$TMP" && mkdir -p "$TMP"
case "$KIND" in
    macos)
        if ditto -x -k "$ASSET" "$TMP"; then
            NEW="$(find "$TMP" -maxdepth 1 -name '*.app' | head -n 1)"
            if [ -n "$NEW" ] && rm -rf "$TARGET.old" && mv "$TARGET" "$TARGET.old"; then
                if mv "$NEW" "$TARGET"; then
                    rm -rf "$TARGET.old"
                    xattr -dr com.apple.quarantine "$TARGET" 2> /dev/null || true
                else
                    mv "$TARGET.old" "$TARGET"
                    fail "could not move the new app into place"
                fi
            else
                fail "could not replace $TARGET"
            fi
        else
            fail "could not extract $ASSET"
        fi
        ;;
    tarball)
        if tar -xzf "$ASSET" -C "$TMP"; then
            SRC="$(find "$TMP" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
            if [ -z "$SRC" ] || ! cp -Rf "$SRC"/. "$TARGET"/; then
                fail "could not copy the update into $TARGET"
            fi
        else
            fail "could not extract $ASSET"
        fi
        ;;
    *) fail "unknown update kind $KIND" ;;
esac
rm -rf "$TMP"

if [ "$OK" = 1 ]; then
    rm -f "$ASSET" "$DIR/failed.txt"
    log "updated to $VERSION"
fi

if [ "$RELAUNCH" = 1 ]; then
    if [ "$KIND" = macos ]; then
        open "$TARGET" || log "relaunch failed"
    else
        nohup "$EXE" > /dev/null 2>&1 &
    fi
fi
