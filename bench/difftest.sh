#!/bin/bash
# Fast differential harness: compile each difftests/*.rs with Rakit and LLVM,
# run both, and require byte-identical stdout+exit. Catches miscompiles from
# backend/frontend changes (e.g. &mut local promotion) in seconds.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd)
export RUSTUP_HOME=${RUSTUP_HOME:-/workspace/.rustup}
export CARGO_HOME=${CARGO_HOME:-/workspace/.cargo}
export PATH="$CARGO_HOME/bin:$PATH"
RAKIT="$ROOT/rakit/dist/bin/rustc-rakit"
LLVM="rustc +nightly-2026-11-17"
TGT="--target x86_64-unknown-linux-gnu -C opt-level=3 --edition 2021"
OUT=$(mktemp -d)
trap 'rm -rf "$OUT"' EXIT
fail=0; n=0
for src in "$ROOT"/bench/difftests/*.rs; do
  [ -e "$src" ] || continue
  name=$(basename "$src" .rs); n=$((n+1))
  $LLVM  $TGT "$src" -o "$OUT/$name.L" 2>"$OUT/$name.L.err" || { echo "COMPILE-FAIL L $name"; fail=1; continue; }
  $RAKIT $TGT "$src" -o "$OUT/$name.M" 2>"$OUT/$name.M.err" || { echo "COMPILE-FAIL M $name"; sed -n '1,6p' "$OUT/$name.M.err"; fail=1; continue; }
  lo=$("$OUT/$name.L" 2>&1); lc=$?
  mo=$("$OUT/$name.M" 2>&1); mc=$?
  if [ "$lo" != "$mo" ] || [ "$lc" != "$mc" ]; then
    echo "MISMATCH $name (L exit=$lc, M exit=$mc)"
    echo "  L: $(echo "$lo" | head -3 | tr '\n' '|')"
    echo "  M: $(echo "$mo" | head -3 | tr '\n' '|')"
    fail=1
  fi
done
if [ "$fail" = 0 ]; then echo "[difftest] $n programs OK"; else echo "[difftest] FAILURES"; fi
exit $fail
