//! Test catalog oracles and metadata-only decoys. No host adapters live here.

use std::sync::Arc;

use vm::{HostApiBuilder, HostApiCatalog, HostFunctionSchema, HostParamSchema, HostTypeSchema};

use pd_vm_compat_frontends::strict_lua_compile_options;

pub const NEW_TABLE: &str = "lua_internal::new_table";
pub const SET_EDGE: &str = "lua_internal::set_edge";
pub const SET_METATABLE: &str = "lua_internal::set_metatable";
pub const COLLECT: &str = "lua_internal::collect";
pub const RAW_LEN: &str = "lua_internal::raw_len";
pub const RAW_LEN_ALT: &str = "lua_internal::raw_len_alt";
pub const RETURN_SCALAR: &str = "lua_internal::return_scalar";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogVariant {
    AlternateRawLen,
    MissingRawLen,
    RawLenWrongArity,
    RawLenWrongReturn,
    DuplicateRawLen,
}

pub fn exact_catalog() -> Arc<HostApiCatalog> {
    strict_lua_compile_options()
        .expect("strict options")
        .host_api_catalog()
        .expect("canonical Lua catalog")
        .clone()
}

/// Metadata-only failure and replacement controls. No decoy can bind in a VM.
pub fn build_catalog(variant: CatalogVariant) -> Result<HostApiCatalog, String> {
    let mut builder = HostApiBuilder::new();
    let catalog = exact_catalog();
    for resource in catalog.resources() {
        builder.resource(resource.clone());
    }
    for name in [
        NEW_TABLE,
        SET_EDGE,
        SET_METATABLE,
        COLLECT,
        RAW_LEN,
        RETURN_SCALAR,
    ] {
        let function = catalog.function(name).expect("canonical function");
        if variant == CatalogVariant::MissingRawLen && name == RAW_LEN {
            continue;
        }
        if name == RAW_LEN {
            match variant {
                CatalogVariant::RawLenWrongArity => {
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![
                            HostParamSchema::value("value", HostTypeSchema::Unknown),
                            HostParamSchema::value("decoy", HostTypeSchema::Unknown),
                        ],
                        HostTypeSchema::Float,
                    ));
                    continue;
                }
                CatalogVariant::RawLenWrongReturn => {
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::Unknown)],
                        HostTypeSchema::Bool,
                    ));
                    continue;
                }
                CatalogVariant::DuplicateRawLen => {
                    // Two legal overloads under one name: catalog lookup is
                    // ambiguous, so the planner must refuse rather than pick
                    // the first candidate by name and arity.
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::Unknown)],
                        HostTypeSchema::Float,
                    ));
                    builder.function(HostFunctionSchema::with_return(
                        RAW_LEN,
                        vec![HostParamSchema::value("value", HostTypeSchema::String)],
                        HostTypeSchema::Float,
                    ));
                    continue;
                }
                _ => {}
            }
        }
        builder.function(function.clone());
        if name == RAW_LEN && variant == CatalogVariant::AlternateRawLen {
            let mut alternate = function.clone();
            alternate.name = RAW_LEN_ALT.to_owned();
            builder.function(alternate);
        }
    }
    builder.build().map_err(|error| error.to_string())
}
