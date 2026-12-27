//! Test harness compiling `src/frontends/lua/execute.rs` under `#[cfg(test)]`
//! so private stage and lowering-budget proofs (`admit_unit`,
//! `Lowerer::probe_module_cost`, `Lowerer::finish`, `MODULE_LOCAL_BUDGET`,
//! `Lowerer.local_total`) run directly against the production implementation.
#![allow(clippy::duplicate_mod)]

#[allow(dead_code, unused_imports)]
#[path = "compiler/heap_file_entry/link/pad1/pad2/heap.rs"]
mod heap;

#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/host_owner.rs"]
mod host_owner;

mod runtime {
    pub(super) use super::host_owner;
}

#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/analysis.rs"]
mod analysis;
#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/ast.rs"]
mod ast;
#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/execute.rs"]
mod execute;
#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/lexer.rs"]
mod lexer;
#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/parser.rs"]
mod parser;
#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/resolve.rs"]
mod resolve;
#[path = "../src/frontends/lua/scalar.rs"]
mod scalar;
