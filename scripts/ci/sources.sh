#!/usr/bin/env bash
set -euo pipefail

dest=${1:?destination}
target=${2:-all}
mkdir -p "$dest"
fetch() {
    local file=$1 url=$2 sha=$3
    curl -fsSL --retry 3 "$url" -o "$dest/$file"
    printf '%s  %s\n' "$sha" "$dest/$file" | shasum -a 256 -c -
}
pids=()
while IFS=$'\t' read -r platform name source digest; do
    if [[ $target == all || $platform == all || $platform == "$target" ]]; then
        fetch "$name" "$source" "$digest" &
        pids+=("$!")
    fi
done < "$(dirname "$0")/media-sources.tsv"
failed=0
for pid in "${pids[@]}"; do
    wait "$pid" || failed=1
done
exit "$failed"
