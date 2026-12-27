#!/usr/bin/env bash
# Prints `batches=<JSON>`: the commits after $1 up to $2 along first parents in batches of $3
# merges, each as the commit it is seeded with (`from`) and its last one (`to`).
set -euo pipefail
from=$(git rev-parse --verify "$1^{commit}")
to=$(git rev-parse --verify "$2^{commit}")
size=$3
[[ $size =~ ^[1-9][0-9]*$ ]] || { echo "plan: the batch size is a positive number" >&2; exit 2; }
commits=("$from")
mapfile -t -O 1 commits < <(git rev-list --first-parent --reverse "$from..$to")
last=$((${#commits[@]} - 1))
# The range must start on the first-parent line, or the first batch would be seeded beside it.
if [ "$last" -lt 1 ] || [ "$(git rev-parse "${commits[1]}^")" != "$from" ]; then
  echo "plan: $1 is not before $2 on its first-parent line" >&2
  exit 2
fi
for ((at = 0, number = 0; at < last; at += size, number++)); do
  end=$((at + size < last ? at + size : last))
  printf '{"number":%d,"from":"%s","to":"%s"}\n' "$number" "${commits[at]}" "${commits[end]}"
done | jq -cs . | sed 's/^/batches=/'
