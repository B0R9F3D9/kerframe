#!/usr/bin/env bash
set -euo pipefail

prefix="$HOME/ffmpeg8-gpl"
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

bash scripts/ci/sources.sh "$work" mac

echo "Building OpenH264..."
tar xzf "$work/openh264.tar.gz" -C "$work"
make -C "$work/openh264-2.6.0" -j "$jobs" \
    BUILDTYPE=Release USE_ASM=Yes STATIC_LDFLAGS=-lc++ PREFIX="$deps" install-static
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
        -Denable_asm=true -Denable_tools=false -Denable_tests=false -Denable_docs=false
    ninja -C build install
    cp COPYING "$prefix/licenses/dav1d-LICENSE.txt"
)

echo "Building SVT-AV1..."
mkdir "$work/svtav1"
tar xf "$work/svtav1-4.0.1.tar.gz" -C "$work/svtav1" --strip-components=1
patch -d "$work/svtav1" -p1 < vendor/svt-av1/macos-reference-semaphore.patch
cmake -S "$work/svtav1" -B "$work/svtav1-build" \
    -DCMAKE_INSTALL_PREFIX="$deps" -DCMAKE_INSTALL_LIBDIR=lib -DCMAKE_INSTALL_INCLUDEDIR=include \
    -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTING=OFF -DBUILD_APPS=OFF \
    -DSVT_AV1_LTO=OFF
cmake --build "$work/svtav1-build" --parallel "$jobs"
cmake --install "$work/svtav1-build"
cp "$work/svtav1/LICENSE.md" "$prefix/licenses/svt-av1-LICENSE.txt"
cp "$work/svtav1/LICENSE-BSD2.md" "$prefix/licenses/svt-av1-LICENSE-BSD2.txt"

for lib in x264 x265 rubberband vidstab; do
    mkdir "$work/$lib"
    tar xzf "$work/$lib.tar.gz" -C "$work/$lib" --strip-components=1
done
(
    cd "$work/x264"
    ./configure --prefix="$deps" --enable-static --enable-pic --disable-cli --bit-depth=all
    make -j "$jobs"
    make install
)
cp "$work/x264/COPYING" "$prefix/licenses/x264-COPYING.txt"

# x265 dispatches through the 8-bit API. The 10-bit objects use a private namespace.
common=(-S "$work/x265/source" -DCMAKE_INSTALL_PREFIX="$deps" -DCMAKE_BUILD_TYPE=Release
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DENABLE_SHARED=OFF -DENABLE_CLI=OFF -DENABLE_PIC=ON)
cmake "${common[@]}" -B "$work/main10" -DHIGH_BIT_DEPTH=ON -DEXPORT_C_API=OFF
cmake --build "$work/main10" --parallel "$jobs"
cmake "${common[@]}" -B "$work/main" -DEXTRA_LIB="$work/main10/libx265.a" -DLINKED_10BIT=ON
cmake --build "$work/main" --parallel "$jobs"
cmake --install "$work/main"
xcrun libtool -static -o "$deps/lib/libx265.a" "$work/main/libx265.a" "$work/main10/libx265.a"
cp "$work/x265/COPYING" "$prefix/licenses/x265-COPYING.txt"

meson setup "$work/stretch" "$work/rubberband" --prefix="$deps" --libdir=lib \
    --buildtype=release --default-library=static -Dauto_features=disabled -Dfft=builtin -Dresampler=builtin
ninja -C "$work/stretch" install
cp "$work/rubberband/COPYING" "$prefix/licenses/rubberband-COPYING.txt"
cmake -S "$work/vidstab" -B "$work/stabilize" -DCMAKE_INSTALL_PREFIX="$deps" \
    -DBUILD_SHARED_LIBS=OFF -DUSE_OMP=OFF -DCMAKE_INSTALL_LIBDIR=lib
cmake --build "$work/stabilize" --parallel "$jobs"
cmake --install "$work/stabilize"
cp "$work/vidstab/LICENSE" "$prefix/licenses/vidstab-LICENSE.txt"

echo "Building FFmpeg..."
tar xf "$work/ffmpeg-27b8d1a017.tar.gz" -C "$work"
cd "$work/FFmpeg-27b8d1a017"
PKG_CONFIG_LIBDIR="$deps/lib/pkgconfig" PKG_CONFIG_PATH="" \
./configure --prefix="$prefix" --enable-shared --disable-static --disable-doc \
    --disable-autodetect --pkg-config-flags="--static" \
    --extra-cflags="-I$deps/include" --extra-ldflags="-L$deps/lib" \
    --enable-gpl --enable-version3 --enable-libx264 --enable-libx265 --enable-librubberband --enable-libvidstab \
    --enable-zlib --enable-bzlib --enable-iconv \
    --enable-libopenh264 --enable-libvpx --enable-libopus --enable-libdav1d --enable-libsvtav1 \
    --extra-libs="-liconv -lc++" \
    --enable-videotoolbox --enable-audiotoolbox --disable-debug
make -j "$jobs"
make install
cp COPYING.GPLv3 "$prefix/LICENSE.txt"

echo "Verifying FFmpeg codecs..."
for format in yuv420p yuv420p10le; do
    if [[ "$format" == yuv420p ]]; then
        rate=(-b:v 2M -svtav1-params rc=2:pred-struct=1)
    else
        rate=(-crf 30)
    fi
    for attempt in 1 2 3 4; do
        "$prefix/bin/ffmpeg" -v error -f lavfi -i color=size=576x1024:rate=30 -frames:v 3 \
            -c:v libsvtav1 -preset 8 -pix_fmt "$format" "${rate[@]}" "$work/$format-$attempt.mp4"
        "$prefix/bin/ffmpeg" -v error -xerror -c:v libdav1d -i "$work/$format-$attempt.mp4" -f null -
    done
done
for encoder in libx264 libx265; do
    "$prefix/bin/ffmpeg" -v error -f lavfi -i color=size=64x64 -frames:v 1 \
        -c:v "$encoder" -pix_fmt yuv422p10le -preset ultrafast -f null -
done
"$prefix/bin/ffmpeg" -v error -y -f lavfi -i color=size=32x32 -frames:v 1 "$work/test.png"
"$prefix/bin/ffmpeg" -v error -i "$work/test.png" -f null -
"$prefix/bin/ffmpeg" -v error -y -f lavfi -i color=size=64x64 -frames:v 1 \
    -c:v libopenh264 "$work/test-libopenh264.mp4"
"$prefix/bin/ffmpeg" -hide_banner -decoders | grep -F libdav1d >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -decoders | grep -F libvpx-vp9 >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F libsvtav1 >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F libopus >/dev/null
"$prefix/bin/ffmpeg" -hide_banner -encoders | grep -F h264_videotoolbox >/dev/null
