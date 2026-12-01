# `cranelift_mod` layout

A restructured copy of the modified backend.

## 1. One crate: no `rakit-opt`

`rakit-opt/` is gone; its modules live directly in `src/` (`src/pass.rs`,
`src/passes/`, `src/analyses.rs`, `src/passtime.rs`, `src/tunables.rs`),
declared and re-exported from `src/lib.rs`. The passes' internal
`crate::tunables` / `crate::passes` paths resolve unchanged.

## 2. No `vendor/` in the repository

`vendor/` is **not checked in**. It is generated from **crates.io** by
`patches/fetch-vendor.sh` and only exists on disk after the first build:

```
vendor/cranelift-codegen   <- pristine 0.137.0 from crates.io, then patched
vendor/cranelift-object    <- pristine 0.137.0 from crates.io, then patched
vendor/regalloc2           <- pristine 0.15.3 from crates.io
```

Those three are the only crates that are patched/pinned. **Every other**
cranelift crate (frontend, module, native, jit, entity, bforest, bitset,
control, isle, codegen-shared, codegen-meta, assembler-x64,
assembler-x64-meta, srcgen) is an ordinary crates.io dependency, exactly like
upstream `cg_clif` — so there is no rename anywhere and `src/` uses
`cranelift_codegen::…`, `cranelift_object::…`.

## 3. Modifications are patches (real code, not renames)

| patch | target |
|---|---|
| `patches/vendor-0001-codegen-modifications.patch` | `cranelift-codegen` — 16 changed files + 2 new (`src/licm.rs`, `src/vectorize.rs`) |
| `patches/vendor-0002-object-modifications.patch` | `cranelift-object` — `src/backend.rs` |

The patches contain **zero `rakit` tokens**: they were produced by a line-wise
merge that keeps pristine's own text for every unchanged line, so the context
is verbatim upstream and the hunks are only the lines we really changed.

`Cargo.toml` wires them with `[patch.crates-io]`.

## 4. Build

```sh
./y.sh build --sysroot rakit
```

`y.sh` runs `patches/fetch-vendor.sh` (only if `vendor/` is missing) and then
`patches/apply-vendor.sh`, both idempotent. The first build needs a network
connection to reach crates.io; after that the tree is self-contained.

`git status` stays clean: `vendor/` is in `.gitignore`.

## 5. Verification

Starting from **no `vendor/` at all**, `./y.sh build --sysroot rakit` fetches,
patches and builds; all nine benchmark programs print **byte-identical output**
to the `rakit/` tree and `.text` is identical in size (p1_arith 794538) — the
restructure does not change codegen.
