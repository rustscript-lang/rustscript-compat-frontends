//! Test-only declarative-prefix analyzer spike.
//!
//! The analyzer is analyzer-only evidence under the existing `compiler_tests`
//! Cargo target. It reuses the pinned syntax modules through the established
//! `#[path]` pattern and does not touch production `LuaPlugin` or lowering.

#[allow(dead_code)]
#[path = "../../src/frontends/lua/ast.rs"]
pub(crate) mod ast;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/lexer.rs"]
pub(crate) mod lexer;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/parser.rs"]
pub(crate) mod parser;
#[allow(dead_code)]
#[path = "../../src/frontends/lua/resolve.rs"]
pub(crate) mod resolve;

#[path = "../lua_import_analysis_spike/analyzer.rs"]
pub(crate) mod analyzer;

#[path = "../lua_import_analysis_spike/prefix.rs"]
mod prefix;

#[path = "../lua_import_analysis_spike/binding.rs"]
mod binding;

#[path = "../lua_import_analysis_spike/locations.rs"]
mod locations;

#[path = "../lua_import_analysis_spike/parser_endpoints.rs"]
mod parser_endpoints;

#[path = "../lua_import_analysis_spike/traversal.rs"]
mod traversal;
