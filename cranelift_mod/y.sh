#!/bin/sh

set -e
# vendor/ is generated from crates.io and is not checked in; the modifications
# live in patches/. Both steps are idempotent.
if [ ! -d "$(dirname "$0")/vendor/cranelift-codegen" ]; then
    sh "$(dirname "$0")/patches/fetch-vendor.sh"
fi
sh "$(dirname "$0")/patches/apply-vendor.sh"
echo "[BUILD] build system" 1>&2
exec cargo run --manifest-path build_system/Cargo.toml -- "$@"
