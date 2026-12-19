#!/bin/sh
# Route pkg-config to a local FFmpeg 8 install when the system default is FFmpeg 9+.
set -eu

real=""
for candidate in /opt/homebrew/bin/pkg-config /usr/local/bin/pkg-config /usr/bin/pkg-config /bin/pkg-config; do
    if [ -x "$candidate" ]; then
        real="$candidate"
        break
    fi
done
if [ -z "$real" ]; then
    real="$(command -v pkg-config 2>/dev/null || true)"
fi
if [ -z "$real" ]; then
    echo "error: pkg-config not found" >&2
    exit 127
fi

ffmpeg8_pc=""
if [ -n "${FFMPEG8_PREFIX-}" ] && [ -f "$FFMPEG8_PREFIX/lib/pkgconfig/libavcodec.pc" ]; then
    ffmpeg8_pc="$FFMPEG8_PREFIX/lib/pkgconfig"
else
    for directory in \
        "${HOME:-}/.local/share/kerframe/ffmpeg8/lib/pkgconfig" \
        "${HOME:-}/ffmpeg8/lib/pkgconfig" \
        /opt/ffmpeg8/lib/pkgconfig \
        /opt/homebrew/opt/ffmpeg@8/lib/pkgconfig \
        /usr/local/opt/ffmpeg@8/lib/pkgconfig
    do
        [ -n "$directory" ] || continue
        if [ -f "$directory/libavcodec.pc" ]; then
            version="$("$real" --modversion libavcodec 2>/dev/null || true)"
            case "$version" in
                62.*) ;;
                *) ffmpeg8_pc="$directory" ;;
            esac
            break
        fi
    done
fi

if [ -n "$ffmpeg8_pc" ]; then
    if [ -n "${PKG_CONFIG_PATH-}" ]; then
        PKG_CONFIG_PATH="$ffmpeg8_pc:$PKG_CONFIG_PATH"
    else
        PKG_CONFIG_PATH="$ffmpeg8_pc"
    fi
    export PKG_CONFIG_PATH
fi

exec "$real" "$@"
