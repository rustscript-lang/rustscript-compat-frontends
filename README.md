# pd-vm Compatibility Frontends

[![pd-vm-compat-frontends on crates.io](https://img.shields.io/crates/v/pd-vm-compat-frontends.svg)](https://crates.io/crates/pd-vm-compat-frontends)

JavaScript and Lua compatibility frontends for `pd-vm`.

This crate owns the compatibility-language pieces that are intentionally outside the core `rustscript` repository:

- JavaScript parser dialect, span-preserving parser compatibility fold for file-module `alias.member()` calls, and IR lowering onto qualified `alias::member` names
- Lua parser/lowering helpers
- JavaScript and Lua import scanning / import stripping for source-file loading
- compatibility frontend tests and fixtures

## Usage

```toml
pd-vm = "0.1.0"
pd-vm-compat-frontends = "0.1.0"
```

```rust
use vm::compile_source_file_with_options;

let options = pd_vm_compat_frontends::compile_options();
let compiled = compile_source_file_with_options("examples/example.js", options)?;
```

The crate also ships `pd-vm-compat-run`, a file runner for RustScript, JavaScript, and strict Lua. Source execution requires an explicit path; this binary has no REPL.

```bash
cargo run --bin pd-vm-compat-run -- examples/example.js
cargo run --bin pd-vm-compat-run -- tests/fixtures/luajit/file-entry-weak-self-cycle.lua
pd-vm-compat-run fmt --check examples/example.js
```

The Lua CLI currently supports a narrow strict subset, including the weak-table
example above. The legacy Lua examples use constructs outside this subset and
are intended for the library's compatibility `compile_options()` API. Strict
Lua VMBC emission and replay have not been qualified.

## Supported extensions

- `.js` -> JavaScript compatibility frontend
- `.lua` -> strict Lua subset in the CLI; compatibility frontend via the library API

Core RustScript (`.rss`) remains in the `pd-vm` crate.

## Development

```bash
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
```
