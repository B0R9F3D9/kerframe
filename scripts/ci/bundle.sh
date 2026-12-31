#!/usr/bin/env bash
set -euo pipefail

[[ ${1:-} =~ ^[[:alnum:]_.-]+$ ]] || exit 2
export KERFRAME_RELEASE_BUILD=1
cargo build --locked --profile dist -p kerframe-cli --bin kerframe
stage="kerframe-$1"
if [[ "$1" == smoke ]]; then stage="${RUNNER_TEMP:?}/kerframe-smoke"; fi
rm -rf -- "$stage"
mkdir -p "$stage"
cargo fetch --locked
bash scripts/ci/notices.sh "$stage/THIRD_PARTY_LICENSES"
cp LICENSE README.md "$stage/"
cp "$FFMPEG8_PREFIX/LICENSE.txt" "$stage/FFMPEG-LICENSE.txt"
ffmpeg_bin="$FFMPEG8_PREFIX/bin/ffmpeg"
if [[ ! -x "$ffmpeg_bin" && -x "$ffmpeg_bin.exe" ]]; then
    ffmpeg_bin="$ffmpeg_bin.exe"
fi
LD_LIBRARY_PATH="$FFMPEG8_PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" "$ffmpeg_bin" -version > "$stage/FFMPEG-CONFIG.txt"
if grep -Eq -- '--enable-(gpl|nonfree|libx26[45])' "$stage/FFMPEG-CONFIG.txt"; then
    echo "Expected LGPL FFmpeg shared libraries" >&2
    exit 1
fi

case "$RUNNER_OS" in
    Linux)
        mkdir "$stage/lib"
        cp target/dist/kerframe "$stage/"
        cp -P "$FFMPEG8_PREFIX"/lib/lib{avcodec,avdevice,avfilter,avformat,avutil,swresample,swscale}.so* "$stage/lib/"
        readelf -d "$stage/kerframe" | grep -F "(RPATH)" | grep -F "\$ORIGIN/lib"
        unset LD_LIBRARY_PATH
        ldd "$stage/kerframe" > "$RUNNER_TEMP/linked.txt"
        grep -F "kerframe-$1/lib/libavcodec.so.62" "$RUNNER_TEMP/linked.txt"
        if grep -Eq 'not found|libx26[45]' "$RUNNER_TEMP/linked.txt"; then exit 1; fi
        ;;
    macOS)
        mkdir "$stage/lib"
        cp target/dist/kerframe "$stage/"
        cp -P "$FFMPEG8_PREFIX"/lib/*.dylib "$stage/lib/"
        for file in "$stage"/lib/*.dylib "$stage/kerframe"; do
            [[ -L "$file" ]] && continue
            chmod u+w "$file"
            if [[ "$file" == *.dylib ]]; then
                install_name_tool -id "@executable_path/lib/${file##*/}" "$file"
            fi
            otool -L "$file" | tail -n +2 > "$RUNNER_TEMP/linked.txt"
            while read -r dep _; do
                if [[ "$dep" == "$FFMPEG8_PREFIX"/lib/* ]]; then
                    install_name_tool -change "$dep" "@executable_path/lib/${dep##*/}" "$file"
                fi
            done < "$RUNNER_TEMP/linked.txt"
            otool -L "$file" | tail -n +2 > "$RUNNER_TEMP/linked.txt"
            if grep -E '/opt/homebrew/|/usr/local/|/Users/' "$RUNNER_TEMP/linked.txt"; then exit 1; fi
            codesign --force --sign - "$file"
        done
        ;;
    Windows)
        cp target/dist/kerframe.exe "$stage/"
        cp "$FFMPEG8_PREFIX"/bin/*.dll "$stage/"
        doctor_path="/usr/bin:/c/Windows/System32:/c/Windows"
        ;;
    *) exit 1 ;;
esac
PATH="${doctor_path:-$PATH}" "$stage/kerframe" doctor --skip-encoder-probe --output "$RUNNER_TEMP/bundle-doctor.zip"
if [[ "$1" == smoke ]]; then exit 0; fi
if [[ "$RUNNER_OS" == Windows ]]; then
    asset="$stage.zip"
    rm -f -- "$asset"
    7z a -tzip "$asset" "$stage"
else
    asset="$stage.tar.gz"
    COPYFILE_DISABLE=1 tar czf "$asset" "$stage"
fi
echo "ASSET=$asset" >> "$GITHUB_ENV"
