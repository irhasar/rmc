#!/bin/sh

set -e
# vendor/ is kept at pristine upstream; every modification lives in patches/.
sh "$(dirname "$0")/patches/apply-vendor.sh"
echo "[BUILD] build system" 1>&2
exec cargo run --manifest-path build_system/Cargo.toml -- "$@"
