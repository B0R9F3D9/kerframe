#!/bin/sh
# Route pkg-config to keg-only Homebrew FFmpeg 8 when the shell default is FFmpeg 9+.
set -eu

real=""
for candidate in /opt/homebrew/bin/pkg-config /usr/local/bin/pkg-config /usr/bin/pkg-config /bin/pkg-config; do
    if [ -x "$candidate" ]; then
        real="$candidate"
        break
    fi
done
if [ -z "$real" ]; then
    exec pkg-config "$@"
fi

ffmpeg8_pc=""
for directory in /opt/homebrew/opt/ffmpeg@8/lib/pkgconfig /usr/local/opt/ffmpeg@8/lib/pkgconfig; do
    if [ -d "$directory" ]; then
        ffmpeg8_pc="$directory"
        break
    fi
done

if [ -n "$ffmpeg8_pc" ]; then
    version="$("$real" --modversion libavcodec 2>/dev/null || true)"
    case "$version" in
        62.*) ;;
        *)
            if [ -n "${PKG_CONFIG_PATH-}" ]; then
                PKG_CONFIG_PATH="$ffmpeg8_pc:$PKG_CONFIG_PATH"
            else
                PKG_CONFIG_PATH="$ffmpeg8_pc"
            fi
            export PKG_CONFIG_PATH
            ;;
    esac
fi

exec "$real" "$@"
