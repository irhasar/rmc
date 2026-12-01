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
  "$OUT/$name.L" >"$OUT/$name.L.out" 2>"$OUT/$name.L.rterr"; lc=$?
  "$OUT/$name.M" >"$OUT/$name.M.out" 2>"$OUT/$name.M.rterr"; mc=$?
  # Compare stdout and stderr byte-for-byte (no shell stripping of trailing
  # newlines) and the exit code. Merging stderr into stdout or using `$(...)`
  # would hide a stdout difference behind identical stderr or a dropped newline.
  if ! cmp -s "$OUT/$name.L.out" "$OUT/$name.M.out" \
     || ! cmp -s "$OUT/$name.L.rterr" "$OUT/$name.M.rterr" \
     || [ "$lc" != "$mc" ]; then
    echo "MISMATCH $name (L exit=$lc, M exit=$mc)"
    echo "  stdout diff:"; diff "$OUT/$name.L.out" "$OUT/$name.M.out" | head -6
    echo "  stderr diff:"; diff "$OUT/$name.L.rterr" "$OUT/$name.M.rterr" | head -6
    fail=1
  fi
done
if [ "$fail" = 0 ]; then echo "[difftest] $n programs OK"; else echo "[difftest] FAILURES"; fi
exit $fail
