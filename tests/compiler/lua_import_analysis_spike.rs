//! Declarative-prefix analyzer parity selectors.
//!
//! These are the accepted 58 exact analyzer receipts. They now consume the
//! production module `src/frontends/lua/analysis.rs` through the established
//! `#[path]` pattern; the former test-only analyzer copy is deleted. The module
//! path (`lua_import_analysis_spike`) is kept so every accepted selector string
//! still names the same test.
//!
//! The selectors exercise analysis data only. They do not lower, emit IR,
//! execute Lua or qualify Core linking.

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

#[allow(dead_code)]
#[path = "../../src/frontends/lua/analysis.rs"]
pub(crate) mod analysis;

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
