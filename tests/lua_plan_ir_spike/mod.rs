//! Test-only sealed plan-to-IR spike for the S1a weak-table fixture.
//!
//! This module is compiled only into the `compiler_tests` integration target.
//! It includes the pinned Lua syntax modules through the established `#[path]`
//! pattern and the pinned private heap through the `compiler_tests` root
//! `heap` module. Nothing here is production-wired.

#![allow(dead_code)]

#[path = "../../src/frontends/lua/ast.rs"]
mod ast;
#[path = "../../src/frontends/lua/lexer.rs"]
mod lexer;
#[path = "../../src/frontends/lua/parser.rs"]
mod parser;
#[path = "../../src/frontends/lua/resolve.rs"]
mod resolve;

use crate::heap;

mod emit;
mod hosts;
mod plan;

include!("tests.rs");
