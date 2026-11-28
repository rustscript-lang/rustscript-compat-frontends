//! Acceptance tests for the production sealed planner and emitter. The path
//! modules expose private draft mutation controls without a public plan API.

#![allow(dead_code)]

#[path = "../../src/frontends/lua/analysis.rs"]
mod analysis;
#[path = "../../src/frontends/lua/ast.rs"]
mod ast;
#[path = "../../src/frontends/lua/emit.rs"]
mod emit;
#[path = "../../src/frontends/lua/lexer.rs"]
mod lexer;
#[path = "../../src/frontends/lua/parser.rs"]
mod parser;
#[path = "../../src/frontends/lua/plan.rs"]
mod plan;
#[path = "../../src/frontends/lua/resolve.rs"]
mod resolve;

mod catalogs;
mod production;

include!("tests.rs");
