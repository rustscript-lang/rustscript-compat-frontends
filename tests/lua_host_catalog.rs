use vm::{
    HostApiBuilder, HostFunctionSchema, HostParamSchema, HostTypeSchema, ParsePhase,
    SourceFrontendContext, SourcePlugin,
};

#[test]
fn strict_lua_plugin_attaches_caller_host_catalog_metadata_to_emitted_imports() {
    let mut builder = HostApiBuilder::new();
    let expected_schema = HostFunctionSchema::with_return(
        "lua_call::guest_collect",
        vec![HostParamSchema::value("arg0", HostTypeSchema::Unknown)],
        HostTypeSchema::Float,
    );
    builder.function(expected_schema.clone());
    let catalog = builder.build().expect("build caller host catalog");

    let context = SourceFrontendContext {
        source_id: 0,
        original_path: None,
        phase: ParsePhase::Standalone,
        host_api_catalog: Some(&catalog),
        imports: &[],
    };

    let ir = pd_vm_compat_frontends::STRICT_LUA_PLUGIN
        .parse_source(r#"return collectgarbage("collect")"#, &context)
        .expect("STRICT_LUA_PLUGIN should parse collectgarbage with caller catalog");

    let import = ir
        .functions
        .iter()
        .find(|function| function.name == "lua_call::guest_collect")
        .expect("emitted IR should declare lua_call::guest_collect import");
    assert_eq!(import.arity, 1);

    let metadata = ir
        .host_api_metadata
        .as_ref()
        .expect("emitted IR must retain caller host_api_metadata");
    assert_eq!(metadata.fingerprint(), catalog.fingerprint());
    assert_eq!(
        metadata.candidates(import.index),
        Some(std::slice::from_ref(&expected_schema))
    );
}
