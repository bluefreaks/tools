#!/usr/bin/env bash
# Print a JSON object that maps each command to a hash of everything its binary is built from.
# Equal hashes mean the published binary can be reused.
set -euo pipefail
cd "$(dirname "$0")/.."

shared=$(git ls-tree HEAD -- Cargo.toml rust-toolchain.toml .github/workflows/ci.yml)
export shared
cargo fetch --locked --quiet

fingerprint() {
  set -euo pipefail
  local name=$1 closure members hash
  closure=$(cargo tree --locked --offline -p "$name" -e normal,build --target all --prefix none --format '{p} {f}' \
    | sed "s|($PWD/|(|; s| (\\*)\$||" | LC_ALL=C sort -u)
  members=$(sed -n 's|^[^ ]* v[^ ]* (\(crates/[^)]*\)).*|\1|p' <<<"$closure")
  hash=$({
    printf '%s\n' "$shared"
    printf '%s\n' "$closure"
    # shellcheck disable=SC2086 # One workspace path per word.
    git ls-tree -r HEAD -- $members | grep -vE $'\t[^/]*/[^/]*/(README\\.md$|tests/)'
  } | git hash-object --stdin)
  jq -cn --arg name "$name" --arg hash "$hash" '{($name): $hash}'
}
export -f fingerprint

cargo metadata --locked --offline --no-deps --format-version 1 \
  | jq -r '.packages[].targets[] | select(.kind == ["bin"]) | .name' \
  | xargs -P 4 -I{} bash -c 'fingerprint "$1"' _ {} \
  | jq -sS add
