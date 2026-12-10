//! Acceptance tests for the production sealed planner and emitter. The path
//! modules expose private draft mutation controls without a public plan API.

#![allow(dead_code)]

// The standalone planner source resolves its private read catalog through
// the same owner module already included by the compiler test crate.
use crate::host_owner;

#[path = "../../src/frontends/lua/analysis.rs"]
mod analysis;
#[path = "../../src/frontends/lua/ast.rs"]
mod ast;
#[path = "../../src/frontends/lua/emit.rs"]
mod emit;
#[path = "../../src/frontends/lua/fixed_module.rs"]
mod fixed_module;
#[path = "../../src/frontends/lua/lexer.rs"]
mod lexer;
#[path = "../../src/frontends/lua/parser.rs"]
mod parser;
#[path = "../../src/frontends/lua/plan.rs"]
mod plan;
#[path = "../../src/frontends/lua/resolve.rs"]
mod resolve;

#[path = "../../src/frontends/lua/close_permit.rs"]
mod close_permit;

mod allocation_safepoint_source;
mod catalogs;
mod closure_capture_gc;
mod mutable_number_upvalue;
mod nested_table_field_chain;
mod parallel_assignment_gc;
mod production;
mod running_call_gc;
mod shared_upvalue_gc;
mod table_field_callable;
mod weak_lookup_rooted_delete;
mod weak_value_entry;
mod weak_value_recollect;
mod weak_value_refill;
mod weak_value_refill_twice;

include!("tests.rs");
