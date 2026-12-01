# `cranelift_mod` layout

A restructured copy of the modified backend. Same compiler, different tree
shape:

## 1. One crate: no `rakit-opt`

The old `rakit-opt/` crate is **gone**. Its modules now live directly in
`src/`:

| old | now |
|---|---|
| `rakit-opt/src/pass.rs` | `src/pass.rs` |
| `rakit-opt/src/passes/` | `src/passes/` |
| `rakit-opt/src/analyses.rs` | `src/analyses.rs` |
| `rakit-opt/src/passtime.rs` | `src/passtime.rs` |
| `rakit-opt/src/tunables.rs` | `src/tunables.rs` |

`src/lib.rs` declares them (`pub mod passes;` …) and re-exports the pass types.
Because the modules sit at the crate root, their internal `crate::tunables` /
`crate::passes` paths resolve unchanged — the merge is the reverse of the
historical "extract the pipeline into `rakit-opt`" step, so **no import
rewrites were needed** beyond `rakit_opt::X` → `crate::X` at the use sites.
`Cargo.toml` no longer has the `rakit-opt` dependency.

## 2. `vendor/` is pristine; every change is a patch

`vendor/rakit-codegen` and `vendor/rakit-object` are **unmodified upstream**
(cranelift 0.137.0, renamed). All modifications are carried as patches:

| patch | target |
|---|---|
| `patches/vendor-0001-codegen-modifications.patch` | `vendor/rakit-codegen` (17 changed files + `src/licm.rs`, `src/vectorize.rs`) |
| `patches/vendor-0002-object-modifications.patch` | `vendor/rakit-object` (`src/backend.rs`, `Cargo.toml`) |

`patches/apply-vendor.sh` applies them idempotently, and `y.sh` runs it before
every build, so a fresh checkout just works:

```sh
./y.sh build --sysroot rakit
```

Consequences worth knowing:

- After a build the working tree shows `vendor/rakit-codegen` and
  `vendor/rakit-object` as modified — that is the patches being applied, not a
  hand edit. To get back to the committed state:
  `git checkout -- vendor/`.
- Regenerate a patch after editing vendor by hand:
  ```sh
  # (vendor/ currently patched)
  cp -r vendor/rakit-codegen /tmp/new
  git checkout -- vendor/rakit-codegen
  # diff pristine -> /tmp/new with a/ b/ prefixes, see patches/README below
  ```
  The patches were produced with `diff -ruN a b` where `a/` is pristine
  (renamed) and `b/` is the modified tree, then applied with
  `patch -p1 -d vendor/rakit-codegen`.

The other files in `patches/` (`0001-portable-simd-*`, `0027-*`, `0028-*`,
`rand-lock.toml`, `regex-lock.toml`) are the pre-existing **sysroot/std**
patches, unrelated to the backend; they are consumed by `build_system`.

## 3. Verification

Built with `./y.sh build --sysroot rakit`; all nine benchmark programs produce
output byte-identical to the `rakit/` tree, and `.text` is byte-for-byte the
same size (only `.debug_str` differs, because the build path is longer).
