#!/usr/bin/env bash
# Times RustyZip against 7-Zip on the same corpus and settings.
# Usage: scripts/bench.sh <corpus-dir> [work-dir]
set -euo pipefail

corpus=$1
work=${2:-$(mktemp -d)}
rz=${RZ:-target/release/rz}
seven_zip=${SEVEN_ZIP:-7z}
threads=${THREADS:-$(nproc)}

for program in "$rz" "$seven_zip"; do
    command -v "$program" >/dev/null || { echo "$program not found: set RZ or SEVEN_ZIP to where it is" >&2; exit 1; }
done

seconds() {
    local start end
    start=$(date +%s.%N)
    "$@" >/dev/null
    end=$(date +%s.%N)
    awk "BEGIN { print $end - $start }"
}

size_of() {
    du -cb "$@" | tail -1 | cut -f1
}

row() {
    printf '%-34s %8.2fs %12s bytes\n' "$1" "$2" "$3"
}

compare_create() {
    local label=$1 name=$2 rz_args=$3 seven_zip_args=$4
    rm -f "$work/rz-$name"* "$work/7z-$name"*
    # shellcheck disable=SC2086
    row "rz  $label" "$(seconds "$rz" a "$work/rz-$name" "$corpus" --threads "$threads" $rz_args -y)" "$(size_of "$work/rz-$name"*)"
    # shellcheck disable=SC2086
    row "7z  $label" "$(seconds "$seven_zip" a "$work/7z-$name" "$corpus" -mmt"$threads" $seven_zip_args)" "$(size_of "$work/7z-$name"*)"
}

compare_extract() {
    local label=$1 archive=$2
    rm -rf "$work/out-rz" "$work/out-7z"
    row "rz  extract $label" "$(seconds "$rz" x "$archive" -o "$work/out-rz" --threads "$threads")" "-"
    row "7z  extract $label" "$(seconds "$seven_zip" x "$archive" -o"$work/out-7z" -mmt"$threads")" "-"
}

echo "corpus: $corpus ($(size_of "$corpus") bytes), threads: $threads"
compare_create "7z normal (LZMA2 x5)" "n.7z" "-x 5" "-mx5"
compare_create "7z fastest (LZMA2 x1)" "f.7z" "-x 1" "-mx1"
compare_create "7z ultra (LZMA2 x9)" "u.7z" "-x 9" "-mx9"
compare_create "zip normal (Deflate x5)" "n.zip" "-x 5" "-tzip -mx5"
compare_create "zip fastest (Deflate x1)" "f.zip" "-x 1" "-tzip -mx1"
compare_extract "7z normal" "$work/7z-n.7z"
compare_extract "zip normal" "$work/7z-n.zip"
row "rz  tar.zst normal" "$(seconds "$rz" a "$work/rz-n.tar.zst" "$corpus" --threads "$threads" -y)" "$(size_of "$work/rz-n.tar.zst")"
