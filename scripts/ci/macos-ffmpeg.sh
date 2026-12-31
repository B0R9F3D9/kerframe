#!/usr/bin/env bash
set -euo pipefail

prefix="$HOME/ffmpeg8-lgpl"
work="$(mktemp -d "${TMPDIR:-/tmp}/kerframe-ffmpeg8.XXXXXX")"
deps="$work/deps"
jobs="$(sysctl -n hw.ncpu)"
export HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_INSTALL_CLEANUP=1 HOMEBREW_NO_ENV_HINTS=1
trap 'rm -rf -- "$work"' EXIT

missing=()
for tool in pkg-config cmake meson ninja; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        missing+=("$tool")
    fi
done
if ((${#missing[@]} > 0)); then
    brew install "${missing[@]}"
fi

rm -rf -- "$prefix"
mkdir -p "$deps" "$prefix/licenses"

fetch() {
    local name="$1" url="$2" sha="$3"
    curl --fail --location --retry 3 "$url" -o "$work/$name"
    printf '%s  %s\n' "$sha" "$work/$name" | shasum -a 256 -c -
}

pids=()
fetch ffmpeg.tar.xz https://ffmpeg.org/releases/ffmpeg-8.0.1.tar.xz \
    05ee0b03119b45c0bdb4df654b96802e909e0a752f72e4fe3794f487229e5a41 &
pids+=("$!")
fetch openh264.tar.gz https://github.com/cisco/openh264/archive/refs/tags/v2.6.0.tar.gz \
    558544ad358283a7ab2930d69a9ceddf913f4a51ee9bf1bfb9e377322af81a69 &
pids+=("$!")
fetch libvpx.tar.gz https://github.com/webmproject/libvpx/archive/refs/tags/v1.15.2.tar.gz \
    26fcd3db88045dee380e581862a6ef106f49b74b6396ee95c2993a260b4636aa &
pids+=("$!")
fetch opus.tar.gz https://downloads.xiph.org/releases/opus/opus-1.5.2.tar.gz \
    65c1d2f78b9f2fb20082c38cbe47c951ad5839345876e46941612ee87f9a7ce1 &
pids+=("$!")
fetch dav1d.tar.gz https://github.com/videolan/dav1d/archive/refs/tags/1.4.3.tar.gz \
    88a023e58d955e0886faf49c72940e0e90914a948a8e60c1326ce3e09e7a6099 &
pids+=("$!")
fetch svtav1.tar.gz https://github.com/AOMediaCodec/SVT-AV1/archive/refs/tags/v2.3.0.tar.gz \
    cb5332146a5b407b79c254279053ebbe21c0cabe2141c469e45da1a9f0e6d924 &
pids+=("$!")
download_failed=0
for pid in "${pids[@]}"; do
    wait "$pid" || download_failed=1
done
if ((download_failed != 0)); then
    echo "FFmpeg dependency download failed" >&2
    exit 1
fi

echo "Building OpenH264..."
tar xzf "$work/openh264.tar.gz" -C "$work"
make -C "$work/openh264-2.6.0" -j "$jobs" \
    BUILDTYPE=Release USE_ASM=No STATIC_LDFLAGS=-lc++ PREFIX="$deps" install-static
cp "$work/openh264-2.6.0/LICENSE" "$prefix/licenses/openh264-LICENSE.txt"

echo "Building libvpx..."
tar xzf "$work/libvpx.tar.gz" -C "$work"
(
    cd "$work/libvpx-1.15.2"
    ./configure --prefix="$deps" --disable-shared --enable-static \
        --disable-examples --disable-tools --disable-docs --enable-vp9-highbitdepth
    make -j "$jobs"
    make install
    cp LICENSE "$prefix/licenses/libvpx-LICENSE.txt"
    cp PATENTS "$prefix/licenses/libvpx-PATENTS.txt"
)

echo "Building Opus..."
tar xzf "$work/opus.tar.gz" -C "$work"
(
    cd "$work/opus-1.5.2"
    ./configure --prefix="$deps" --disable-shared --enable-static --disable-doc --disable-extra-programs
    make -j "$jobs"
    make install
    cp COPYING "$prefix/licenses/opus-LICENSE.txt"
)

echo "Building dav1d..."
tar xzf "$work/dav1d.tar.gz" -C "$work"
(
    cd "$work/dav1d-1.4.3"
    meson setup build --prefix="$deps" --buildtype=release --default-library=static \
        -Denable_asm=false -Denable_tools=false -Denable_tests=false -Denable_docs=false
    ninja -C build install
    cp COPYING "$prefix/licenses/dav1d-LICENSE.txt"
)

echo "Building SVT-AV1..."
tar xzf "$work/svtav1.tar.gz" -C "$work"
cmake -S "$work/SVT-AV1-2.3.0" -B "$work/svtav1-build" \
    -DCMAKE_INSTALL_PREFIX="$deps" -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_INSTALL_INCLUDEDIR=include \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF -DBUILD_APPS=OFF \
    -DSVT_AV1_LTO=OFF
cmake --build "$work/svtav1-build" --parallel "$jobs"
cmake --install "$work/svtav1-build"
cp "$work/SVT-AV1-2.3.0/LICENSE.md" "$prefix/licenses/svt-av1-LICENSE.txt"
cp "$work/SVT-AV1-2.3.0/LICENSE-BSD2.md" "$prefix/licenses/svt-av1-LICENSE-BSD2.txt"

echo "Building FFmpeg..."
tar xzf "$work/ffmpeg.tar.xz" -C "$work"
cd "$work/ffmpeg-8.0.1"
PKG_CONFIG_LIBDIR="$deps/lib/pkgconfig" PKG_CONFIG_PATH="" \
./configure --prefix="$prefix" --enable-shared --disable-static --disable-doc \
    --disable-autodetect --pkg-config-flags="--static" \
    --extra-cflags="-I$deps/include" --extra-ldflags="-L$deps/lib" \
    --enable-zlib --enable-bzlib --enable-iconv \
    --enable-libopenh264 --enable-libvpx --enable-libopus --enable-libdav1d --enable-libsvtav1 \
    --extra-libs="-liconv -lc++" \
    --enable-videotoolbox --enable-audiotoolbox --disable-debug
make -j "$jobs"
make install
cp COPYING.LGPLv2.1 "$prefix/LICENSE.txt"

echo "Verifying FFmpeg codecs..."
"$prefix/bin/ffmpeg" -v error -y -f lavfi -i color=size=32x32 -frames:v 1 "$work/test.png"
"$prefix/bin/ffmpeg" -v error -i "$work/test.png" -f null -
"$prefix/bin/ffmpeg" -v error -y -f lavfi -i color=size=64x64 -frames:v 1 \
    -c:v libopenh264 "$work/test-libopenh264.mp4"
"$prefix/bin/ffmpeg" -hide_banner -decoders | grep -F libdav1d >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -decoders | grep -F libvpx-vp9 >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F libsvtav1 >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F libopus >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F h264_videotoolbox >/dev/null
