#!/usr/bin/env bash
set -euo pipefail

prefix="$HOME/ffmpeg8-lgpl"
cd "$RUNNER_TEMP"
curl --fail --location --retry 3 https://ffmpeg.org/releases/ffmpeg-8.0.1.tar.xz -o ffmpeg.tar.xz
echo '05ee0b03119b45c0bdb4df654b96802e909e0a752f72e4fe3794f487229e5a41  ffmpeg.tar.xz' | shasum -a 256 -c -
tar xf ffmpeg.tar.xz
cd ffmpeg-8.0.1
./configure --prefix="$prefix" --enable-shared --disable-static --disable-doc \
    --disable-autodetect --enable-zlib --enable-bzlib --enable-iconv \
    --extra-libs="-liconv" \
    --enable-videotoolbox --enable-audiotoolbox --disable-debug
make -j "$(sysctl -n hw.ncpu)"
make install
cp COPYING.LGPLv2.1 "$prefix/LICENSE.txt"
