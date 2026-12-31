#!/usr/bin/env bash
set -euo pipefail
cargo about generate --workspace --locked --offline scripts/ci/licenses.hbs -o "$1"
printf '\nMedia sources (build, archive, URL with revision, SHA-256)\n' >> "$1"
cat scripts/ci/media-sources.tsv >> "$1"
for license in assets/fonts/{Lucide-LICENSE,OFL-Geist.txt,OFL-GeistMono.txt} vendor/iced_{graphics,wgpu}/LICENSE; do
    printf '\n%s\n\n' "$license" >> "$1"
    cat "$license" >> "$1"
done
ffmpeg_prefix="${FFMPEG8_PREFIX:-}"
if [[ -d "$ffmpeg_prefix/licenses" ]]; then
    for license in "$ffmpeg_prefix"/licenses/*.txt; do
        [[ -f "$license" ]] || continue
        printf '\n%s\n\n' "${license##*/}" >> "$1"
        cat "$license" >> "$1"
    done
fi
sed 's/[[:space:]]*$//' "$1" > "$1.tmp"
mv "$1.tmp" "$1"
