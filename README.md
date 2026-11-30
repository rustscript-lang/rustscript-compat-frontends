# pd-vm Compatibility Frontends

[![pd-vm-compat-frontends on crates.io](https://img.shields.io/crates/v/pd-vm-compat-frontends.svg)](https://crates.io/crates/pd-vm-compat-frontends)

JavaScript and Lua compatibility frontends for `pd-vm`.

This crate owns the compatibility-language pieces that are intentionally outside the core `rustscript` repository:

- JavaScript parser dialect, span-preserving parser compatibility fold for file-module `alias.member()` calls, and IR lowering onto qualified `alias::member` names
- two Lua frontends: a compatibility lowering and a sealed strict planner/emitter
- JavaScript and Lua module-import projection for source-file loading; the strict Lua planner publishes no edges at all
- compatibility frontend tests and fixtures

## Usage

```toml
pd-vm = "0.1.0"
pd-vm-compat-frontends = "0.1.0"
```

```rust
use vm::compile_source_file_with_options;

// `compile_options()` serves a legacy compatibility dialect — Lua extended with
// `?.`, `??`, `?:`, `pub fn`, and bare expression statements. It is neither
// Lua 5.2 nor what `pd-vm-compat-run` accepts.
let options = pd_vm_compat_frontends::compile_options();
let compatible = compile_source_file_with_options("examples/example.js", options)?;

// `strict_lua_compile_options()` matches the CLI: it validates the strict catalog
// before reading source and selects the sealed strict Lua plugin.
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

The Lua CLI accepts a narrow strict subset, including the weak-table example above.
`examples/example.lua` and `examples/example_complex.lua` use constructs outside the
subset today — arithmetic, local reassignment, index reads, non-empty constructors,
`else`, `while`, `repeat`, `for`, `goto`, method calls and `require` — and the strict
CLI refuses them. Strict Lua VMBC emission is qualified:
`pd-vm-compat-run --emit-vmbc <out> <source.lua>` writes a v13 artifact that keeps its
import schemas and source metadata, and the binary's `--help` lists the flag. Replay is
qualified only as a refusal: nothing on this binary executes a `.vmbc`, and
`--disasm-vmbc` only decodes one.

`newproxy` is a Lua 5.1/LuaJIT extension, not Lua 5.2; the strict planner admits only
its literal `false` form, as a local initializer shape (`local p = newproxy(false)`).
A non-string `__mode` is accepted and inert, which is Lua's behaviour, so a program
that relies on it silently gets strong semantics.

Per-shape boundaries are recorded in
`evidence/lua52-production/strict-lua-support-matrix-907ac3e.md`; this README does not
restate them.

## Supported extensions

- `.js` -> JavaScript compatibility frontend
- `.lua` -> two plugins: `LuaPlugin` (compatibility lowering, selected by `compile_options()`) and `StrictLuaPlugin` (sealed strict planner/emitter); `strict_lua_compile_options()` is the entry that matches the CLI

Core RustScript (`.rss`) remains in the `pd-vm` crate.

## Development

```bash
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
```
