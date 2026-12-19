//! Wall-clock host for demand-gated `Date.now`.
//!
//! Pinned MicroQuickJS returns `gettimeofday` milliseconds since the Unix
//! epoch, truncated toward zero. This module is not part of the shared
//! runtime catalog: a program that never mentions `Date.now` does not import
//! it, and callers that compile `Date.now` must compose
//! [`date_now_host_module`] into the catalog they already pass the frontend.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use pd_host_function::pd_host_function;
use vm::{HostFunctionDescriptor, HostModuleDescriptor, HostResourceTypeMeta, Value, VmResult};

fn now_ms_schema() -> vm::HostFunctionSchema {
    vm::HostFunctionSchema::with_return(
        "compat_date::now_ms",
        Vec::new(),
        vm::HostTypeSchema::Number,
    )
}

/// Milliseconds since the Unix epoch, truncated toward zero, as a JS number.
///
/// Values before the epoch are negative. Current timestamps are exactly
/// representable in binary64.
fn unix_epoch_millis() -> f64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as f64,
        Err(error) => -(error.duration().as_millis() as f64),
    }
}

mod generated {
    use super::*;

    #[allow(unused_imports)]
    pub use vm::{arg, borrow_arg, take_arg};

    pub mod compat_date_host {
        use super::*;

        /// Milliseconds since the Unix epoch, truncated toward zero.
        #[pd_host_function(name = "compat_date::now_ms", contract = super::super::now_ms_schema)]
        fn now_ms() -> VmResult<Value> {
            Ok(Value::Float(super::unix_epoch_millis()))
        }
    }
}

/// `compat_date::now_ms() -> Number`. Compose into an existing catalog; do not
/// append it to a shared catalog that other languages fingerprint.
pub fn date_now_host_module() -> HostModuleDescriptor {
    const FUNCTIONS: &[fn() -> HostFunctionDescriptor] =
        &[generated::compat_date_host::now_ms_descriptor];
    const RESOURCES: &[fn() -> HostResourceTypeMeta] = &[];
    HostModuleDescriptor {
        name: "compat_date",
        functions: FUNCTIONS,
        resources: RESOURCES,
    }
}

/// Copy `base` and add the clock signature. The two catalogs differ only by
/// that one function, so a source that never installs the host keeps the
/// caller's original catalog fingerprint.
pub fn extend_catalog(base: &vm::HostApiCatalog) -> Arc<vm::HostApiCatalog> {
    let schema = (date_now_host_module().functions[0])().schema;
    let mut builder = vm::HostApiCatalog::builder();
    for resource in base.resources() {
        builder.resource(resource.clone());
    }
    for schema in base.structs() {
        builder.named_struct(schema.clone());
    }
    for function in base.functions() {
        builder.function(function.clone());
    }
    builder.function(schema);
    Arc::new(builder.build().expect("date clock extends a valid catalog"))
}
