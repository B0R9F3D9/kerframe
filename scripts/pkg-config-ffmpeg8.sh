#!/bin/sh
# Keep Make and Cargo on the same FFmpeg installation.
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

has_ffmpeg8() {
    # Exclude system directories when probing an explicit search path.
    [ -n "$1" ] && PKG_CONFIG_PATH="$1" PKG_CONFIG_LIBDIR="" "$real" \
        --exists 'libavcodec >= 62' 'libavcodec < 63'
}

ffmpeg8_pc=""
if [ -n "${FFMPEG8_PREFIX-}" ]; then
    ffmpeg8_pc="$FFMPEG8_PREFIX/lib/pkgconfig"
    if ! has_ffmpeg8 "$ffmpeg8_pc"; then
        echo "Expected libavcodec 62.x in $ffmpeg8_pc" >&2
        exit 1
    fi
elif has_ffmpeg8 "${PKG_CONFIG_PATH-}"; then
    ffmpeg8_pc=$PKG_CONFIG_PATH
else
    for directory in \
        "${HOME:-}/.local/share/kerframe/ffmpeg8/lib/pkgconfig" \
        "${HOME:-}/ffmpeg8-gpl/lib/pkgconfig" \
        "${HOME:-}/ffmpeg8/lib/pkgconfig" \
        /opt/ffmpeg8/lib/pkgconfig \
        /opt/homebrew/opt/ffmpeg@8/lib/pkgconfig \
        /usr/local/opt/ffmpeg@8/lib/pkgconfig
    do
        if [ -f "$directory/libavcodec.pc" ] && has_ffmpeg8 "$directory"; then
            ffmpeg8_pc="$directory"
            break
        fi
    done
fi

if [ "${1-}" = --kerframe-prefix ]; then
    [ -n "$ffmpeg8_pc" ] || exit 0
    PKG_CONFIG_PATH="$ffmpeg8_pc" exec "$real" --variable=prefix libavcodec
fi

if [ -n "$ffmpeg8_pc" ] && [ "$ffmpeg8_pc" != "${PKG_CONFIG_PATH-}" ]; then
    if [ -n "${PKG_CONFIG_PATH-}" ]; then
        PKG_CONFIG_PATH="$ffmpeg8_pc:$PKG_CONFIG_PATH"
    else
        PKG_CONFIG_PATH="$ffmpeg8_pc"
    fi
    export PKG_CONFIG_PATH
fi

exec "$real" "$@"
