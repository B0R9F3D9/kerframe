#!/usr/bin/env bash
set -euo pipefail

ffmpeg=${1:-ffmpeg}
build=$("$ffmpeg" -version)
if ! grep -Eq '^ffmpeg version n?8\.' <<<"$build" || grep -Eq -- '--enable-(nonfree|libfdk-aac)' <<<"$build"; then
    echo "Expected redistributable FFmpeg 8.x" >&2
    exit 1
fi
for feature in shared gpl version3 libx264 libx265 libsvtav1 libvidstab librubberband; do
    if ! grep -Eq -- "--enable-$feature([[:space:]]|$)" <<<"$build"; then
        echo "Missing FFmpeg flag --enable-$feature" >&2
        exit 1
    fi
done
for encoder in libx264 libx265 libsvtav1; do
    formats=$("$ffmpeg" -hide_banner -h "encoder=$encoder" | grep 'Supported pixel formats:')
    for format in yuv420p yuv420p10le yuv422p10le; do
        if [[ "$encoder" == libsvtav1 && "$format" == yuv422p10le ]]; then continue; fi
        if ! grep -qw "$format" <<<"$formats"; then
            echo "Missing $encoder format $format" >&2
            exit 1
        fi
    done
done
filters=$("$ffmpeg" -hide_banner -filters)
for filter in rubberband vidstabdetect vidstabtransform; do
    grep -qw "$filter" <<<"$filters" || { echo "Missing filter $filter" >&2; exit 1; }
done
