#!/usr/bin/env bash
#
# Copy every secrets_template/*_template.txt into secrets/<name>.txt.
# Existing files in secrets/ are NOT overwritten — adjust them by hand.

set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

source_dir="$HERE/secrets_template"
target_dir="$HERE/secrets"

mkdir -p "$target_dir"

if [ ! -d "$source_dir" ]; then
    echo "Error: $source_dir does not exist." >&2
    exit 1
fi

shopt -s nullglob
templates=("$source_dir"/*_template.txt)

if [ ${#templates[@]} -eq 0 ]; then
    echo "Warning: no *_template.txt files found in $source_dir."
    exit 0
fi

for file in "${templates[@]}"; do
    file_name="$(basename "$file")"
    new_name="${file_name//_template/}"
    target="$target_dir/$new_name"

    if [ -f "$target" ]; then
        echo "Skip: $target already exists."
        continue
    fi

    cp "$file" "$target"
    echo "Created: $target"
done

echo "Done."
