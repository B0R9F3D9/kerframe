#!/usr/bin/env bash
set -euo pipefail
cargo about generate --workspace --locked --offline scripts/ci/licenses.hbs -o "$1"
for license in assets/fonts/{Lucide-LICENSE,OFL-Geist.txt,OFL-GeistMono.txt} vendor/iced_{graphics,wgpu}/LICENSE; do
    printf '\n%s\n\n' "$license" >> "$1"
    cat "$license" >> "$1"
done
sed 's/[[:space:]]*$//' "$1" > "$1.tmp"
mv "$1.tmp" "$1"
