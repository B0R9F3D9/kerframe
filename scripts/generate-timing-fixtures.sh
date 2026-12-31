#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
prefix=${FFMPEG8_PREFIX:-"$HOME/.local/share/kerframe/ffmpeg8"}
export LD_LIBRARY_PATH="$prefix/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
ffmpeg="$prefix/bin/ffmpeg"
bash "$root/scripts/check-ffmpeg.sh" "$ffmpeg"
dest=${1:-"$root/crates/kerframe-media/tests/fixtures"}
mkdir -p "$dest"
for codec in libx264 libx265; do
    params=(-x264-params b-adapt=0:scenecut=0)
    if [[ $codec == libx265 ]]; then
        params=(-x265-params b-adapt=0:scenecut=0:pools=none:frame-threads=1:log-level=error)
    fi
    for mode in edit-list negative-cts vfr; do
        timing=(-use_editlist 1)
        case "$mode" in
            negative-cts) timing=(-movflags +negative_cts_offsets -use_editlist 0) ;;
            vfr) timing=(-vf "select='lt(n,30)+gte(n,30)*not(mod(n,2))'" -fps_mode vfr) ;;
        esac
        "$ffmpeg" -v error -n -f lavfi -i testsrc2=size=128x72:rate=30:duration=2 \
            -c:v "$codec" -g 30 -bf 2 -preset veryfast -crf 24 "${params[@]}" "${timing[@]}" \
            "$dest/$codec-$mode.mp4"
    done
done
