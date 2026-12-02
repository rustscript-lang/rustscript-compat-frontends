use std::fmt::Write as _;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pd_vm_compat_frontends::strict_lua_compile_options;
use vm::{
    HostFunctionRegistry, HostImportSchema, HostParamPassing, HostTypeSchema, Program, Value,
    ValueType, Vm, VmError, VmStatus, compile_source_file_with_options, decode_program,
    validate_program,
};

#[path = "child_body_certification.rs"]
mod child_body_certification;
#[path = "float_producer.rs"]
mod float_producer;
#[path = "userdata_bool_callable.rs"]
mod userdata_bool_callable;
#[path = "userdata_completion.rs"]
mod userdata_completion;
#[path = "userdata_finalizer_child_metatable_write.rs"]
mod userdata_finalizer_child_metatable_write;
#[path = "userdata_finalizer_complete.rs"]
mod userdata_finalizer_complete;
#[path = "userdata_finalizer_handoff.rs"]
mod userdata_finalizer_handoff;
#[path = "userdata_finalizer_install.rs"]
mod userdata_finalizer_install;
#[path = "userdata_finalizer_invoke.rs"]
mod userdata_finalizer_invoke;
#[path = "userdata_finalizer_metatable_root.rs"]
mod userdata_finalizer_metatable_root;
#[path = "userdata_finalizer_publish.rs"]
mod userdata_finalizer_publish;
#[path = "userdata_finalizer_reclaim.rs"]
mod userdata_finalizer_reclaim;
#[path = "userdata_finalizer_retire.rs"]
mod userdata_finalizer_retire;
#[path = "userdata_finalizer_table_exclusion.rs"]
mod userdata_finalizer_table_exclusion;

const FIRST_IMPORT: &str = "lua_internal::new_table";
const PLAN_A_IMPORTS: [(&str, &[&str], ValueType, HostTypeSchema); 6] = [
    (
        FIRST_IMPORT,
        &[],
        ValueType::Unknown,
        HostTypeSchema::Unknown,
    ),
    (
        "lua_internal::set_edge",
        &["from", "key", "to"],
        ValueType::Unknown,
        HostTypeSchema::Unknown,
    ),
    (
        "lua_internal::set_metatable",
        &["owner", "metatable"],
        ValueType::Unknown,
        HostTypeSchema::Unknown,
    ),
    (
        "lua_internal::collect",
        &["roots"],
        ValueType::Float,
        HostTypeSchema::Float,
    ),
    (
        "lua_internal::raw_len",
        &["value"],
        ValueType::Float,
        HostTypeSchema::Float,
    ),
    (
        "lua_internal::return_scalar",
        &["value"],
        ValueType::Unknown,
        HostTypeSchema::Unknown,
    ),
];

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("lua-vmbc-{}-{id}", std::process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create {}: {error}", dir.display()),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn weak_cycle_file() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/luajit/file-entry-weak-self-cycle.lua")
}

#[test]
fn finalizer_bracket_preserves_frozen_strict_vmbc() {
    let scratch = Scratch::new();
    let artifact = scratch.0.join("frozen.vmbc");
    let manifest = include_str!("../fixtures/luajit/finalizer-bracket-vmbc.sha256");
    let mut seen = std::collections::BTreeSet::new();
    for line in manifest.lines().filter(|line| !line.starts_with('#')) {
        let (expected, source) = line.split_once("  ").expect("SHA-256 manifest row");
        assert!(seen.insert(source), "duplicate fixture {source}");
        let emitted = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .arg("--emit-vmbc")
            .arg(&artifact)
            .arg(source)
            .output()
            .unwrap();
        assert!(
            emitted.status.success(),
            "{source}: {}",
            String::from_utf8_lossy(&emitted.stderr)
        );
        let digest = Command::new("sha256sum").arg(&artifact).output().unwrap();
        assert!(digest.status.success(), "sha256sum: {:?}", digest.stderr);
        let stdout = std::str::from_utf8(&digest.stdout).unwrap();
        assert_eq!(
            stdout.split_whitespace().next(),
            Some(expected),
            "{source}: full VMBC digest"
        );
        fs::remove_file(&artifact).unwrap();
    }
    assert_eq!(seen.len(), 47, "the entire admitted baseline stays frozen");
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").unwrap();
    }
    text
}

fn emit(scratch: &Scratch, source: &Path) -> Program {
    let artifact = scratch.0.join("emitted.vmbc");
    assert!(!artifact.exists(), "emission requires a fresh output path");
    let source_bytes = fs::read(source).expect("read source input bytes");
    println!(
        "source {} ({} bytes) hex: {}",
        source.display(),
        source_bytes.len(),
        hex(&source_bytes)
    );

    // Redirect to files so a child cannot block on full pipes while we wait.
    let stdout_path = scratch.0.join("stdout");
    let stderr_path = scratch.0.join("stderr");
    let mut command = Command::new(env!("CARGO_BIN_EXE_pd-vm-compat-run"));
    command
        .arg("--emit-vmbc")
        .arg(&artifact)
        .arg(source)
        .stdin(Stdio::null())
        .stdout(File::create(&stdout_path).expect("create stdout capture"))
        .stderr(File::create(&stderr_path).expect("create stderr capture"));
    println!("CLI argv: {command:?}");
    let mut child = command.spawn().expect("launch production VMBC emitter");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (status, timed_out): (ExitStatus, bool) = loop {
        if let Some(status) = child.try_wait().expect("poll emitter") {
            break (status, false);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break (child.wait().expect("reap timed-out emitter"), true);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = fs::read_to_string(stdout_path).expect("read CLI stdout");
    let stderr = fs::read_to_string(stderr_path).expect("read CLI stderr");
    println!("CLI {status}; timed_out={timed_out}; stdout={stdout:?}; stderr={stderr:?}");
    assert!(!timed_out, "VMBC emitter exceeded its deadline");
    assert_eq!(status.code(), Some(0), "VMBC emitter failed: {stderr}");
    assert!(stderr.is_empty(), "unexpected emitter stderr: {stderr:?}");
    assert_eq!(fs::read(source).expect("reread source input"), source_bytes);

    let bytes = fs::read(&artifact).expect("read production-emitted VMBC bytes");
    println!(
        "artifact {} ({} bytes) hex: {}",
        artifact.display(),
        bytes.len(),
        hex(&bytes)
    );
    // Exact stdout rules out a Halt, stack dump, or other runtime output. The
    // pinned Core's emit arm returns before VM construction and registration.
    assert_eq!(
        stdout,
        format!("wrote {} bytes to {}\n", bytes.len(), artifact.display())
    );
    assert_eq!(
        bytes.get(..8),
        Some(b"VMBC\x0d\x00\x00\x00".as_slice()),
        "VMBC v13 with zero flags"
    );
    let program = decode_program(&bytes).expect("decode actual emitted VMBC");
    validate_program(&program, 0).expect("validate bytecode against its import table");
    program
}

fn assert_exact_schemas(
    program: &Program,
    expected: &[Option<HostImportSchema>],
) -> Result<(), String> {
    let actual = program.host_import_schemas();
    if actual.len() != expected.len() {
        return Err(format!(
            "schema count: expected {}, got {}",
            expected.len(),
            actual.len()
        ));
    }
    for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        if actual != expected {
            return Err(format!(
                "schema {index}: expected {expected:?}, got {actual:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn source_emit_preserves_exact_plan_a_metadata() {
    let path = weak_cycle_file();
    let decoded = emit(&Scratch::new(), &path);
    let catalog = crate::host_owner::catalog().expect("canonical owner-local catalog");

    assert_eq!(decoded.imports.len(), PLAN_A_IMPORTS.len());
    let expected_schemas = PLAN_A_IMPORTS.map(|(name, params, _, result)| {
        let schema = HostImportSchema::from_function(&catalog, catalog.function(name).expect(name));
        assert_eq!(schema.return_type, result, "catalog result for {name}");
        assert_eq!(
            schema
                .params
                .iter()
                .map(|param| (param.name.as_str(), &param.schema, param.passing))
                .collect::<Vec<_>>(),
            params
                .iter()
                .map(|name| (*name, &HostTypeSchema::Unknown, HostParamPassing::Value))
                .collect::<Vec<_>>(),
            "catalog parameters for {name}",
        );
        Some(schema)
    });
    for (index, (import, (name, params, coarse, _))) in
        decoded.imports.iter().zip(PLAN_A_IMPORTS).enumerate()
    {
        assert_eq!(
            (
                import.name.as_str(),
                usize::from(import.arity),
                import.return_type
            ),
            (name, params.len(), coarse),
            "import {index}"
        );
    }
    for (index, (import, schema)) in decoded
        .imports
        .iter()
        .zip(decoded.host_import_schemas())
        .enumerate()
    {
        println!("import {index}: {import:?}; {schema:?}");
    }
    assert_exact_schemas(&decoded, &expected_schemas).unwrap();

    let compiled = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
        .expect("independently compile the same strict file");
    let source = compiled.program;
    assert_eq!(
        decoded.local_count, compiled.locals,
        "reconstructed local count"
    );
    assert_eq!(decoded.code, source.code, "code");
    assert_eq!(
        decoded.constants, source.constants,
        "constants including variants"
    );
    assert_eq!(decoded.imports, source.imports, "source import order");
    assert_eq!(
        decoded.host_import_schemas(),
        source.host_import_schemas(),
        "source schemas"
    );
    assert_eq!(decoded.type_map, source.type_map, "type map");
    assert_eq!(decoded.debug, source.debug, "debug info");
    assert_eq!(
        decoded.script_functions, source.script_functions,
        "script functions"
    );
    assert_eq!(
        decoded.callable_prototypes, source.callable_prototypes,
        "callable prototypes"
    );
    assert_eq!(
        decoded.function_regions, source.function_regions,
        "function regions"
    );
    assert_eq!(
        decoded.root_callable_bindings, source.root_callable_bindings,
        "root callable bindings"
    );
    assert_eq!(
        decoded.exported_callables, source.exported_callables,
        "exports"
    );
    assert_eq!(
        decoded.named_struct_decls(),
        source.named_struct_decls(),
        "named struct declarations"
    );
    println!(
        "all transported fields match the strict source program; local_count={}",
        decoded.local_count
    );

    // Leave the emitted program untouched. A schema with the same import
    // name, arity and types but a changed parameter name must still fail.
    let mut changed: Vec<_> = decoded
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect();
    changed[4].params[0].name = "different_value".into();
    let control = decoded
        .clone()
        .with_host_import_schemas(changed)
        .expect("valid same-arity metadata control");
    let refusal = assert_exact_schemas(&control, &expected_schemas)
        .expect_err("changed parameter name must fail exact comparison");
    assert!(refusal.starts_with("schema 4:"), "{refusal}");
    println!("metadata control refused: {refusal}");
}

#[test]
fn typed_userdata_vmbc_preserves_first_use_schemas() {
    use HostTypeSchema::{Bool, Float, Null, Unknown};
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-userdata");
    let new_table = (FIRST_IMPORT, &[][..], ValueType::Unknown, Unknown);
    let alloc = (
        "lua_internal::alloc_userdata_local",
        &[("id", Float)][..],
        ValueType::Null,
        Null,
    );
    let store = (
        "lua_internal::set_number_userdata",
        &[("table", Unknown), ("key", Float), ("id", Float)][..],
        ValueType::Null,
        Null,
    );
    let compare = (
        "lua_internal::userdata_rawequal_number",
        store.1,
        ValueType::Bool,
        Bool,
    );
    let finish = (
        "lua_internal::return_scalar",
        &[("value", Unknown)][..],
        ValueType::Unknown,
        Unknown,
    );
    let collect = (
        "lua_internal::collect",
        &[("roots", Unknown)][..],
        ValueType::Float,
        Float,
    );
    let rawlen = (
        "lua_internal::raw_len",
        &[("value", Unknown)][..],
        ValueType::Float,
        Float,
    );
    let set_edge = (
        "lua_internal::set_edge",
        &[("from", Unknown), ("key", Unknown), ("to", Unknown)][..],
        ValueType::Unknown,
        Unknown,
    );
    let set_meta = (
        "lua_internal::set_metatable",
        &[("owner", Unknown), ("metatable", Unknown)][..],
        ValueType::Unknown,
        Unknown,
    );
    let catalog = crate::host_owner::catalog().unwrap();
    for (file, expected) in [
        (
            "identity-same.lua",
            vec![
                new_table.clone(),
                alloc.clone(),
                store.clone(),
                compare,
                finish.clone(),
            ],
        ),
        (
            "collect-strong.lua",
            vec![
                new_table, set_edge, set_meta, alloc, store, collect, rawlen, finish,
            ],
        ),
    ] {
        let path = fixtures.join(file);
        let decoded = emit(&Scratch::new(), &path);
        assert_eq!(decoded.imports.len(), expected.len(), "{file}");
        assert_eq!(
            decoded.host_import_schemas().len(),
            expected.len(),
            "{file}"
        );
        for ((import, schema), (name, params, coarse, result)) in decoded
            .imports
            .iter()
            .zip(decoded.host_import_schemas())
            .zip(expected)
        {
            assert_eq!(
                (
                    import.name.as_str(),
                    usize::from(import.arity),
                    import.return_type
                ),
                (name, params.len(), coarse)
            );
            let schema = schema.as_ref().expect("exact VMBC import schema");
            assert_eq!(schema.name, name);
            assert_eq!(schema.fingerprint, catalog.fingerprint());
            assert_eq!(schema.return_type, result);
            assert_eq!(
                schema
                    .params
                    .iter()
                    .map(|param| (param.name.as_str(), &param.schema, param.passing))
                    .collect::<Vec<_>>(),
                params
                    .iter()
                    .map(|(name, schema)| (*name, schema, HostParamPassing::Value))
                    .collect::<Vec<_>>()
            );
            println!("{file}: import={import:?}, schema={schema:?}");
        }
    }
}

#[test]
fn weak_object_key_presence_preserves_exact_schema() {
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/luajit/strict-weak-object-key");
    let catalog = crate::host_owner::catalog().expect("canonical catalog");
    for (file, collects) in [
        ("plain-k-collect.lua", true),
        ("plain-k-omitted.lua", false),
        ("plain-strong-collect.lua", true),
        ("backref-k-collect.lua", true),
        ("backref-kv-collect.lua", true),
        ("backref-kv-omitted.lua", false),
    ] {
        let path = fixtures.join(file);
        let decoded = emit(&Scratch::new(), &path);
        let expected = PLAN_A_IMPORTS
            .into_iter()
            .filter_map(|row| match row.0 {
                "lua_internal::collect" if !collects => None,
                "lua_internal::raw_len" => Some((
                    "lua_internal::next_is_empty",
                    &["owner"][..],
                    ValueType::Bool,
                    HostTypeSchema::Bool,
                )),
                _ => Some(row),
            })
            .collect::<Vec<_>>();
        assert_eq!(decoded.imports.len(), expected.len());
        assert_eq!(decoded.host_import_schemas().len(), expected.len());
        for ((import, schema), (name, params, coarse, result)) in decoded
            .imports
            .iter()
            .zip(decoded.host_import_schemas())
            .zip(expected)
        {
            assert_eq!(
                (
                    import.name.as_str(),
                    usize::from(import.arity),
                    import.return_type
                ),
                (name, params.len(), coarse)
            );
            let schema = schema.as_ref().expect("exact schema");
            assert_eq!(schema.name, name);
            assert_eq!(schema.fingerprint, catalog.fingerprint());
            assert_eq!(schema.return_type, result);
            assert_eq!(
                schema
                    .params
                    .iter()
                    .map(|param| (param.name.as_str(), &param.schema, param.passing))
                    .collect::<Vec<_>>(),
                params
                    .iter()
                    .map(|name| (*name, &HostTypeSchema::Unknown, HostParamPassing::Value))
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                *schema,
                HostImportSchema::from_function(&catalog, catalog.function(name).unwrap())
            );
            println!("{file}: import={import:?}, schema={schema:?}");
        }
        let source = compile_source_file_with_options(&path, strict_lua_compile_options().unwrap())
            .unwrap()
            .program;
        assert_eq!(decoded.code, source.code);
        assert_eq!(decoded.imports, source.imports);
        assert_eq!(decoded.host_import_schemas(), source.host_import_schemas());
    }
}

#[test]
fn core_replay_refuses_first_lua_internal_import() {
    let decoded = emit(&Scratch::new(), &weak_cycle_file());
    assert_eq!(decoded.imports[0].name, FIRST_IMPORT);

    // This is the stock registry's plan decision, separately from Vm::run.
    let registry = HostFunctionRegistry::new();
    let legacy = registry.prepare_shared_plan(&decoded.imports);
    println!("ordinary registry plan: {:?}", legacy.as_ref().err());
    assert!(matches!(legacy, Err(VmError::UnboundImport(name)) if name == FIRST_IMPORT));
    let exact =
        registry.prepare_shared_plan_with_schemas(&decoded.imports, decoded.host_import_schemas());
    println!(
        "ordinary registry exact-schema plan: {:?}",
        exact.as_ref().err()
    );
    assert!(matches!(exact, Err(VmError::UnboundImport(name)) if name == FIRST_IMPORT));

    let mut vm = Vm::new(decoded);
    let entry_ip = vm.ip();
    let result = vm.run();
    println!(
        "ordinary VM replay of import 0 ({FIRST_IMPORT}): {result:?}; ip={}; stack={:?}",
        vm.ip(),
        vm.stack()
    );
    assert!(matches!(result, Err(VmError::InvalidCall(0))), "{result:?}");
    assert_eq!(
        vm.ip(),
        entry_ip,
        "bindings must fail before guest execution"
    );
    assert!(vm.stack().is_empty());
}

#[test]
fn core_replay_halts_for_import_free_rss() {
    let scratch = Scratch::new();
    let path = scratch.0.join("control.rss");
    fs::write(&path, "42;\n").expect("write import-free RSS control");
    let decoded = emit(&scratch, &path);
    assert!(decoded.imports.is_empty());
    assert!(decoded.host_import_schemas().is_empty());
    let mut vm = Vm::new(decoded);
    let status = vm.run().expect("ordinary Core runs import-free VMBC");
    println!(
        "ordinary VM replay of RSS: {status:?}; stack={:?}",
        vm.stack()
    );
    assert_eq!(status, VmStatus::Halted);
    assert_eq!(vm.stack(), &[Value::Int(42)]);
}
