# pd-vm Compatibility Frontends

[![pd-vm-compat-frontends on crates.io](https://img.shields.io/crates/v/pd-vm-compat-frontends.svg)](https://crates.io/crates/pd-vm-compat-frontends)

JavaScript and Lua compatibility frontends for `pd-vm`.

This crate owns the compatibility-language pieces that are intentionally outside the core `rustscript` repository:

- JavaScript parser dialect, span-preserving parser compatibility fold for file-module `alias.member()` calls, and IR lowering onto qualified `alias::member` names
- a production strict Lua 5.2 frontend (`StrictLuaPlugin` / `strict_lua_compile_options()`) backed by general AST lowering onto the product VM and `LuaHeap`
- JavaScript module-import projection for source-file loading; `StrictLuaPlugin` discovers local `.lua` modules through its production `require` catalog rather than Core static-link edges
- compatibility frontend tests and fixtures

## Usage

```toml
pd-vm = "0.1.0"
pd-vm-compat-frontends = "0.1.0"
```

```rust
use vm::compile_source_file_with_options;

// `compile_options()` selects JavaScript only, so a `.lua` path is rejected by
// the loader with `MissingFrontendPlugin(Lua)` before any frontend runs.
let options = pd_vm_compat_frontends::compile_options();
let compatible = compile_source_file_with_options("examples/example.js", options)?;

// `strict_lua_compile_options()` matches the CLI: it validates the Lua host
// catalog before reading source and selects `StrictLuaPlugin`.
let strict = pd_vm_compat_frontends::strict_lua_compile_options()?;
let strict_compiled = compile_source_file_with_options(
    "tests/fixtures/luajit/file-entry-weak-self-cycle.lua",
    strict,
)?;
```

The crate also ships `pd-vm-compat-run`, a file runner for RustScript, JavaScript, and strict Lua. Source execution requires an explicit path; this binary has no REPL.

```bash
cargo run --bin pd-vm-compat-run -- examples/example.js
cargo run --bin pd-vm-compat-run -- tests/fixtures/luajit/file-entry-weak-self-cycle.lua
pd-vm-compat-run fmt --check examples/example.js  # fmt is JavaScript/RustScript only; StrictLuaPlugin has no formatter flavour
```

`pd-vm-compat-run` executes general Lua 5.2 chunks (expressions, control flow, tables and metatables, closures/varargs/multi-return, `pcall`/`xpcall`, GC/weak tables, standard libraries, and entry-directory `require`) through `StrictLuaPlugin`. The retired legacy permissive `LuaPlugin` dialect has been removed; `examples/example.lua` and `examples/example_complex.lua` are historical permissive-dialect fixtures that the strict CLI refuses. Strict Lua VMBC emission is qualified: `pd-vm-compat-run --emit-vmbc <out> <source.lua>` writes a v13 artifact that keeps its import schemas and source metadata, and the binary's `--help` lists the flag. Replay is qualified only as a refusal: nothing on this binary executes a `.vmbc`, and `--disasm-vmbc` only decodes one.

See the [Strict Lua capability matrix](docs/strict-lua-capabilities.md) for
current production capabilities, unsupported library/host boundaries, and runnable fixtures.

## Supported extensions

- `.js` -> JavaScript compatibility frontend
- `.lua` -> `StrictLuaPlugin` (production Lua 5.2 frontend); `strict_lua_compile_options()` is the entry that matches the CLI

Core RustScript (`.rss`) remains in the `pd-vm` crate.

## Development

```bash
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
```

### LuaJIT syntax differential

Build LuaJIT at `96f7b297326e9fd454b7186c6858b2773f94a0dc` with
`make XCFLAGS=-DLUAJIT_ENABLE_LUA52COMPAT`, then run the required syntax check:

```bash
LUAJIT_ORACLE_REQUIRED=1 LUAJIT_ORACLE=/absolute/path/to/luajit \
  cargo test --locked --test compiler_tests \
  compiler_luajit_oracle_tests::differential_matches_locked_luajit -- --exact --nocapture
```

With `LUAJIT_ORACLE_REQUIRED=1`, an unset or empty `LUAJIT_ORACLE` fails the
check. A supplied executable that cannot start or fails the dialect checks
also fails the test; there is no fallback to a system LuaJIT. With neither
variable set, ordinary Cargo tests do not spawn LuaJIT and the syntax
differential makes zero comparisons. Setting only `LUAJIT_ORACLE` still opts
in to the comparison.

The differential compares syntax acceptance against text-mode `load` with JIT
disabled; it does not execute the loaded chunks. The dialect checks validate
runtime behavior, and `jit.version` alone does not identify the source revision.
