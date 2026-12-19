//! Monotonic clock host for demand-gated `performance.now`.
//!
//! Pinned MicroQuickJS returns `CLOCK_MONOTONIC` milliseconds, truncated
//! toward zero. This module is not part of the shared runtime catalog: a
//! program that never mentions `performance` does not import it, and callers
//! that compile `performance.now` must compose [`performance_now_host_module`]
//! into the catalog they already pass the frontend.

use std::sync::Arc;

use pd_host_function::pd_host_function;
use vm::{HostFunctionDescriptor, HostModuleDescriptor, HostResourceTypeMeta, Value, VmResult};

fn now_ms_schema() -> vm::HostFunctionSchema {
    vm::HostFunctionSchema::with_return(
        "compat_performance::now_ms",
        Vec::new(),
        vm::HostTypeSchema::Number,
    )
}

/// Milliseconds from `CLOCK_MONOTONIC`, truncated toward zero.
///
/// The epoch is boot, not the Unix epoch. A failed read returns zero rather
/// than a wall-clock substitute, so the value cannot jump backwards.
fn monotonic_millis() -> f64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
    }
    const CLOCK_MONOTONIC: i32 = 1;
    let mut spec = Timespec { sec: 0, nsec: 0 };
    let rc = unsafe { clock_gettime(CLOCK_MONOTONIC, &mut spec) };
    if rc != 0 || spec.sec < 0 || spec.nsec < 0 {
        return 0.0;
    }
    let millis = spec
        .sec
        .saturating_mul(1_000)
        .saturating_add(spec.nsec / 1_000_000);
    millis as f64
}

mod generated {
    use super::*;

    #[allow(unused_imports)]
    pub use vm::{arg, borrow_arg, take_arg};

    pub mod compat_performance_host {
        use super::*;

        /// `CLOCK_MONOTONIC` milliseconds, truncated toward zero.
        #[pd_host_function(
            name = "compat_performance::now_ms",
            contract = super::super::now_ms_schema
        )]
        fn now_ms() -> VmResult<Value> {
            Ok(Value::Float(super::monotonic_millis()))
        }
    }
}

/// `compat_performance::now_ms() -> Number`. Compose into an existing catalog;
/// do not append it to a shared catalog that other languages fingerprint.
pub fn performance_now_host_module() -> HostModuleDescriptor {
    const FUNCTIONS: &[fn() -> HostFunctionDescriptor] =
        &[generated::compat_performance_host::now_ms_descriptor];
    const RESOURCES: &[fn() -> HostResourceTypeMeta] = &[];
    HostModuleDescriptor {
        name: "compat_performance",
        functions: FUNCTIONS,
        resources: RESOURCES,
    }
}

/// Copy `base` and add the monotonic clock signature. The two catalogs differ
/// only by that one function, so a source that never installs the host keeps
/// the caller's original catalog fingerprint.
pub fn extend_catalog(base: &vm::HostApiCatalog) -> Arc<vm::HostApiCatalog> {
    let schema = (performance_now_host_module().functions[0])().schema;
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
    Arc::new(builder.build().expect("performance clock extends a valid catalog"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monotonic_millis_does_not_go_backwards() {
        let first = monotonic_millis();
        let second = monotonic_millis();
        assert!(first >= 0.0 && first.is_finite(), "{first}");
        assert!(second >= first, "{first} then {second}");
        assert_eq!(first % 1.0, 0.0);
    }
}
