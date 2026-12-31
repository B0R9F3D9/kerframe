#!/usr/bin/env bash
# Install a pinned GPL-shared FFmpeg 8.x build for Kerframe (rsmpeg 0.18 /
# rusty_ffmpeg 0.16.7) on Linux x86_64 without touching a system FFmpeg 9+.
set -euo pipefail

# Pinned BtbN/FFmpeg-Builds Linux x64 GPL-shared archive (FFmpeg 8.0 line).
# Keep in sync with the BtbN archive used by CI and by the Windows setup script.
ARCHIVE_TAG="autobuild-2026-02-28-12-59"
ARCHIVE_NAME="ffmpeg-n8.0.1-66-g27b8d1a017-linux64-gpl-shared-8.0.tar.xz"
ARCHIVE_URL="https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/${ARCHIVE_TAG}/${ARCHIVE_NAME}"
ARCHIVE_SHA256="38f5363bef58d74547e5055846d76d8b20bb2872a87b0aab71611b010b437a6f"

REQUIRED_LIBRARIES=(avcodec avdevice avfilter avformat avutil swresample swscale)

die() {
    echo "error: $*" >&2
    exit 1
}

if [ "$(uname -s)" != "Linux" ]; then
    die "this script only supports Linux x86_64; on macOS use 'bash scripts/ci/macos-ffmpeg.sh'"
fi
case "$(uname -m)" in
    x86_64 | amd64) ;;
    *)
        die "prebuilt archive is for Linux x86_64 ($(uname -m) detected); build FFmpeg 8.x from source into ${FFMPEG8_PREFIX:-$HOME/.local/share/kerframe/ffmpeg8}"
        ;;
esac

for tool in curl tar xz sha256sum pkg-config; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        die "required tool '$tool' is missing (install curl, xz-utils, coreutils and pkg-config)"
    fi
done

INSTALL_DIR="${FFMPEG8_PREFIX:-$HOME/.local/share/kerframe/ffmpeg8}"
tilde="~"
case "$INSTALL_DIR" in
    "$tilde") INSTALL_DIR="$HOME" ;;
    "$tilde"/*) INSTALL_DIR="$HOME/${INSTALL_DIR#"$tilde"/}" ;;
esac
case "$INSTALL_DIR" in
    /*) ;;
    *) INSTALL_DIR="$(pwd)/$INSTALL_DIR" ;;
esac
while [ "$INSTALL_DIR" != "/" ] && [ "${INSTALL_DIR%/}" != "$INSTALL_DIR" ]; do
    INSTALL_DIR="${INSTALL_DIR%/}"
done
case "$INSTALL_DIR" in
    "" | / | /opt | /usr | /usr/local | /etc | /var | /tmp | /bin | /lib | /lib64 | /sbin | /boot | /dev | /proc | /sys)
        die "refusing unsafe install directory '$INSTALL_DIR'; choose a dedicated directory such as \$HOME/.local/share/kerframe/ffmpeg8"
        ;;
esac
if [ "$INSTALL_DIR" = "$HOME" ]; then
    die "refusing unsafe install directory '$INSTALL_DIR'; choose a dedicated directory such as \$HOME/.local/share/kerframe/ffmpeg8"
fi
if [ -e "$INSTALL_DIR" ] && [ ! -d "$INSTALL_DIR" ]; then
    die "install path '$INSTALL_DIR' exists but is not a directory"
fi

PARENT_DIR="$(dirname "$INSTALL_DIR")"
mkdir -p "$PARENT_DIR"

staging=""
backup=""
installed_new=0
committed=0
needs_ld_library_path=0
cleanup() {
    status=$?
    if [ -n "$staging" ] && [ -d "$staging" ]; then
        rm -rf -- "$staging"
    fi
    if [ "$status" -ne 0 ] && [ "$committed" -eq 0 ]; then
        if [ -n "$backup" ] && [ -d "$backup" ]; then
            if [ -e "$INSTALL_DIR" ]; then
                rm -rf -- "$INSTALL_DIR"
            fi
            if ! mv -- "$backup" "$INSTALL_DIR"; then
                echo "warning: could not restore previous FFmpeg from '$backup'; move it manually" >&2
            fi
        elif [ "$installed_new" -eq 1 ] && [ -d "$INSTALL_DIR" ]; then
            rm -rf -- "$INSTALL_DIR"
        fi
    elif [ -n "$backup" ] && [ -d "$backup" ]; then
        rm -rf -- "$backup"
    fi
}
trap cleanup EXIT

validate_artifacts() {
    local root="$1"
    local lib found path
    [ -x "$root/bin/ffmpeg" ] || die "$root is missing executable bin/ffmpeg"
    [ -x "$root/bin/ffprobe" ] || die "$root is missing executable bin/ffprobe"
    [ -f "$root/include/libavcodec/avcodec.h" ] || die "$root is missing include/libavcodec/avcodec.h"
    [ -f "$root/include/libavformat/avformat.h" ] || die "$root is missing include/libavformat/avformat.h"
    [ -f "$root/lib/pkgconfig/libavcodec.pc" ] || die "$root is missing lib/pkgconfig/libavcodec.pc"
    for lib in "${REQUIRED_LIBRARIES[@]}"; do
        found=0
        for path in "$root/lib/lib${lib}.so"*; do
            if [ -e "$path" ]; then
                found=1
                break
            fi
        done
        if [ "$found" -ne 1 ]; then
            die "$root is missing shared library lib/lib${lib}.so*"
        fi
    done
}

validate_runtime() {
    local root="$1"
    local expected_libdir="$2"
    local version_line pc_version pc_libdir
    version_line="$("$root/bin/ffmpeg" -version 2>/dev/null | head -n 1 || true)"
    if [ -z "$version_line" ]; then
        needs_ld_library_path=1
        version_line="$(LD_LIBRARY_PATH="$root/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$root/bin/ffmpeg" -version 2>/dev/null | head -n 1 || true)"
    fi
    case "$version_line" in
        *"ffmpeg version n8."* | *"ffmpeg version 8."*) ;;
        *) die "$root/bin/ffmpeg does not report FFmpeg 8.x: '${version_line:-no output}'" ;;
    esac
    if ! "$root/bin/ffprobe" -version >/dev/null 2>&1; then
        needs_ld_library_path=1
        if ! LD_LIBRARY_PATH="$root/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$root/bin/ffprobe" -version >/dev/null 2>&1; then
            die "$root/bin/ffprobe -version failed"
        fi
    fi
    LD_LIBRARY_PATH="$root/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
        bash "$(dirname "$0")/check-ffmpeg.sh" "$root/bin/ffmpeg"
    pc_version="$(PKG_CONFIG_PATH="$root/lib/pkgconfig" pkg-config --modversion libavcodec 2>/dev/null || true)"
    case "$pc_version" in
        62.*) ;;
        *) die "pkg-config did not resolve FFmpeg 8 libavcodec 62.x from '$root/lib/pkgconfig' (got '${pc_version:-nothing}')" ;;
    esac
    pc_libdir="$(PKG_CONFIG_PATH="$root/lib/pkgconfig" pkg-config --variable=libdir libavcodec 2>/dev/null || true)"
    if [ "$pc_libdir" != "$expected_libdir" ]; then
        die "pkg-config libdir in '$root/lib/pkgconfig/libavcodec.pc' is '$pc_libdir', expected '$expected_libdir'"
    fi
}

echo "Kerframe FFmpeg 8.x setup (Linux x86_64, GPL shared)"
echo "Pinned archive: $ARCHIVE_NAME (tag: $ARCHIVE_TAG)"
echo "Install directory: $INSTALL_DIR"

staging="$(mktemp -d "$PARENT_DIR/.kerframe-ffmpeg8-staging.XXXXXX")"
extract_dir="$staging/extract"
archive_path="$staging/ffmpeg8.tar.xz"
mkdir -p "$extract_dir"

echo "Downloading $ARCHIVE_URL ..."
curl -fL --retry 3 --retry-delay 2 "$ARCHIVE_URL" -o "$archive_path"

echo "Verifying SHA-256 ..."
printf '%s  %s\n' "$ARCHIVE_SHA256" "$archive_path" | sha256sum -c -

echo "Extracting archive ..."
tar -xJf "$archive_path" -C "$extract_dir"
rm -f "$archive_path"
archive_root="$(find "$extract_dir" -mindepth 1 -maxdepth 1 -type d | head -n 1)"
if [ -z "$archive_root" ] || [ ! -d "$archive_root" ]; then
    die "downloaded archive does not contain a top-level FFmpeg directory"
fi

validate_artifacts "$archive_root"

# BtbN .pc files contain a build-time prefix (/ffbuild/prefix); point them at
# the final installation directory so pkg-config returns real -I/-L paths.
escaped_prefix="$(printf '%s' "$INSTALL_DIR" | sed 's/[&|\\]/\\&/g')"
for pc in "$archive_root"/lib/pkgconfig/*.pc; do
    [ -f "$pc" ] || continue
    sed -i "s|^prefix=.*|prefix=$escaped_prefix|" "$pc"
done

validate_runtime "$archive_root" "$INSTALL_DIR/lib"

if [ -e "$INSTALL_DIR" ]; then
    backup="$PARENT_DIR/.kerframe-ffmpeg8-backup.$$.$RANDOM"
    if [ -e "$backup" ]; then
        die "temporary backup path '$backup' already exists"
    fi
    mv -- "$INSTALL_DIR" "$backup"
fi
mv -- "$archive_root" "$INSTALL_DIR"
installed_new=1

validate_artifacts "$INSTALL_DIR"
validate_runtime "$INSTALL_DIR" "$INSTALL_DIR/lib"

committed=1
if [ -n "$backup" ]; then
    rm -rf -- "$backup"
    backup=""
fi

echo "Installed FFmpeg 8 to: $INSTALL_DIR"
echo "  libavcodec: $(PKG_CONFIG_PATH="$INSTALL_DIR/lib/pkgconfig" pkg-config --modversion libavcodec)"
if [ "$needs_ld_library_path" -eq 1 ]; then
    echo "Note: bin/ffmpeg has no self-contained RPATH; Makefile and test helpers prepend $INSTALL_DIR/lib to LD_LIBRARY_PATH."
fi
echo
echo "Next steps:"
echo "  cargo clean -p rusty_ffmpeg -p rsmpeg   # drop cached build after switching FFmpeg"
echo "  make check-ffmpeg"
echo "  cargo test --workspace   # or: make test"
