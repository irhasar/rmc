#!/bin/sh
# Apply the vendor patches (this tree keeps vendor/ at pristine upstream and
# carries every modification as a patch here).
#
# Idempotent: a patch that is already applied is skipped, and `patch --dry-run`
# decides that before anything is touched.
set -e
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")

apply() {
    p=$1
    d=$2
    if patch -d "$root/$d" -p1 --dry-run --forward --silent < "$p" >/dev/null 2>&1; then
        patch -d "$root/$d" -p1 --forward --silent < "$p"
        echo "[patches] applied $(basename "$p") -> $d"
    elif patch -d "$root/$d" -p1 -R --dry-run --forward --silent < "$p" >/dev/null 2>&1; then
        echo "[patches] already applied $(basename "$p") -> $d"
    else
        echo "[patches] ERROR: cannot apply $(basename "$p") to $d" >&2
        exit 1
    fi
}

apply "$here/vendor-0001-codegen-modifications.patch" vendor/rakit-codegen
apply "$here/vendor-0002-object-modifications.patch" vendor/rakit-object
