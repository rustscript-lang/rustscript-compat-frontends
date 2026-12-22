//! Unit tests for the demand-gated ES5 timer CLI/library plumbing.
//!
//! These cover the catalog and services composition (no guest compile):
//! the extended catalog is exactly the shared one plus the two `compat_timer`
//! signatures, the compile options carry it, the registry factory installs
//! both the shared descriptors and the timer module from it, and the timer
//! catalog is a distinct fingerprint the ordinary default services refuse.

use std::sync::Arc;

use super::{
    es5_timer_cli_effective_catalog, es5_timer_cli_host_services, es5_timer_compile_options,
    reference_array_cli_effective_catalog, reference_array_host_registry,
    typescript_cli_host_services,
};
use crate::runtime::timer::Es5TimerBackend;

#[test]
fn timer_catalog_is_the_shared_catalog_plus_two_exact_signatures() {
    let base = reference_array_cli_effective_catalog();
    let timer = es5_timer_cli_effective_catalog();
    assert_eq!(
        timer.functions().len(),
        base.functions().len() + 2,
        "the timer catalog must add exactly the two timer signatures"
    );
    for function in base.functions() {
        assert!(
            timer.functions().contains(function),
            "base function {} was dropped from the timer catalog",
            function.name
        );
    }
    for name in ["compat_timer::set_timeout", "compat_timer::clear_timeout"] {
        assert_eq!(
            timer.functions_named(name).len(),
            1,
            "{name} must be declared exactly once"
        );
    }
    // The extended catalog is a distinct fingerprint: this is why the
    // unmentioned source keeps the untouched default options.
    assert_ne!(timer.as_ref(), base.as_ref());
}

#[test]
fn timer_compile_options_carry_the_timer_catalog() {
    let options = es5_timer_compile_options();
    let catalog = options
        .host_api_catalog()
        .expect("timer options set an explicit catalog");
    assert_eq!(catalog.as_ref(), es5_timer_cli_effective_catalog().as_ref());
    assert_eq!(
        options.host_api_catalog().unwrap().functions().len(),
        reference_array_cli_effective_catalog().functions().len() + 2
    );
}

#[test]
fn timer_services_accept_only_the_timer_catalog() {
    let backend = Arc::new(Es5TimerBackend::new());
    let services = es5_timer_cli_host_services(Arc::clone(&backend));
    services
        .compile_options(es5_timer_compile_options())
        .expect("the timer services and the timer compile options share one catalog");
    let conflict = services
        .compile_options(super::reference_array_cli_compile_options())
        .expect_err("explicit reference-array options must not be silently widened");
    assert_eq!(
        conflict.to_string(),
        "CLI compiler catalog conflicts with host services"
    );
    // The ordinary default services do not install the timer catalog: a
    // source that mentions a timer must go through the timer route.
    let ordinary = typescript_cli_host_services();
    let refused = ordinary
        .compile_options(es5_timer_compile_options())
        .expect_err("the default route never widens to the timer catalog");
    assert_eq!(
        refused.to_string(),
        "CLI compiler catalog conflicts with host services"
    );
}

#[test]
fn timer_registry_factory_installs_every_descriptor() {
    let timer_catalog = es5_timer_cli_effective_catalog();
    let mut registry = reference_array_host_registry(&timer_catalog)
        .expect("shared descriptors install from the timer catalog");
    crate::runtime::timer::timer_host_module()
        .install_from_catalog(&mut registry, &timer_catalog)
        .expect("timer descriptors install from the timer catalog");
    // Both catalogs remain independently usable: the base one has no timer
    // signature, so the timer module install from it must fail.
    let base = reference_array_cli_effective_catalog();
    let mut base_registry =
        reference_array_host_registry(&base).expect("shared descriptors install from the base");
    assert!(
        crate::runtime::timer::timer_host_module()
            .install_from_catalog(&mut base_registry, &base)
            .is_err(),
        "the timer module must not install from the untouched base catalog"
    );
}
