//! Runtime owner acceptance using real Core bytecode, without the future planner.

use super::heap::{GuestClass, LuaHeap};
use super::host_owner::{Collection, Owner, snapshot, table_identity};
use vm::bytecode::HostImport;
use vm::{
    BuiltinFunction, HostApiBuilder, HostApiCatalog, HostFunctionRegistry, HostFunctionSchema,
    HostImportSchema, HostParamSchema, HostTypeSchema, OpCode, Program, Value, ValueType, Vm,
    VmError,
};

const NAMES: [&str; 6] = [
    "lua_internal::new_table",
    "lua_internal::set_edge",
    "lua_internal::set_metatable",
    "lua_internal::collect",
    "lua_internal::raw_len",
    "lua_internal::return_scalar",
];
const NEW_TABLE: u16 = 0;
const EDGE: u16 = 1;
const METATABLE: u16 = 2;
const COLLECT: u16 = 3;
const LEN: u16 = 4;
const RETURN: u16 = 5;
const ARITIES: [u8; 6] = [0, 3, 2, 1, 1, 1];

fn manifest() -> HostApiCatalog {
    use HostTypeSchema::{Float, Unknown};
    let mut builder = HostApiBuilder::new();
    builder.resource(vm::ResourceTypeSchema::new(
        vm::ResourceTypeKey::new("lua.table").unwrap(),
        "Lua table",
    ));
    for (i, (params, result)) in [
        (&[][..], Unknown),
        (&["from", "key", "to"][..], Unknown),
        (&["owner", "metatable"][..], Unknown),
        (&["roots"][..], Float),
        (&["value"][..], Float),
        (&["value"][..], Unknown),
    ]
    .into_iter()
    .enumerate()
    {
        builder.function(HostFunctionSchema::with_return(
            NAMES[i],
            params
                .iter()
                .map(|name| HostParamSchema::value(*name, Unknown))
                .collect(),
            result,
        ));
    }
    builder.build().unwrap()
}

#[derive(Default, Clone)]
struct Code {
    bytes: Vec<u8>,
    constants: Vec<Value>,
}

impl Code {
    fn constant(&mut self, value: Value) {
        self.bytes.push(OpCode::Ldc as u8);
        self.bytes
            .extend(u32::try_from(self.constants.len()).unwrap().to_le_bytes());
        self.constants.push(value);
    }

    fn op(&mut self, op: OpCode, index: u8) {
        self.bytes.extend([op as u8, index]);
    }

    fn load(&mut self, local: u8) {
        self.op(OpCode::Ldloc, local);
    }

    fn call(&mut self, index: u16, arity: u8) {
        self.bytes.push(OpCode::Call as u8);
        self.bytes.extend(index.to_le_bytes());
        self.bytes.push(arity);
    }

    fn host(&mut self, index: u16) {
        self.call(index, ARITIES[usize::from(index)]);
    }

    fn table(&mut self, local: u8) {
        self.host(NEW_TABLE);
        self.op(OpCode::Stloc, local);
    }

    fn ignore(&mut self) {
        self.bytes.push(OpCode::Pop as u8);
    }

    fn roots(&mut self, locals: &[u8]) {
        self.call(BuiltinFunction::ArrayNew.call_index(), 0);
        for local in locals {
            self.load(*local);
            self.call(BuiltinFunction::ArrayPush.call_index(), 2);
        }
    }

    fn table_edge(&mut self, owner: u8, key: Value, target: u8) {
        self.load(owner);
        self.constant(key);
        self.load(target);
        self.host(EDGE);
        self.ignore();
    }

    fn program(self, exact: bool) -> Program {
        let manifest = manifest();
        let mut code = self.bytes;
        code.push(OpCode::Ret as u8);
        let program = Program::with_imports_and_debug(
            self.constants,
            code,
            NAMES
                .iter()
                .enumerate()
                .map(|(i, name)| HostImport {
                    name: (*name).into(),
                    arity: ARITIES[i],
                    return_type: if matches!(i, 3 | 4) {
                        ValueType::Float
                    } else {
                        ValueType::Unknown
                    },
                })
                .collect(),
            None,
        );
        if exact {
            program
                .with_host_import_schemas(
                    NAMES
                        .iter()
                        .map(|name| {
                            HostImportSchema::from_function(
                                &manifest,
                                manifest.function(name).unwrap(),
                            )
                        })
                        .collect(),
                )
                .unwrap()
        } else {
            program
        }
    }
}

fn bind(program: Program, collection: Collection) -> Vm {
    let mut vm = Vm::new(program);
    Owner::new(collection).unwrap().bind(&mut vm).unwrap();
    vm
}

fn run(code: Code) -> Vm {
    let mut vm = bind(code.program(true), Collection::Enabled);
    vm.run().unwrap();
    vm
}

fn assert_host_error(vm: &mut Vm, expected: &str) {
    let error = vm.run().expect_err("invalid host call was accepted");
    assert!(
        matches!(&error, VmError::HostError(message) if message.contains(expected)),
        "{error:?}"
    );
}

#[test]
fn catalog_inventory_is_exact_and_unique() {
    let owner = Owner::new(Collection::Enabled).unwrap();
    let expected = manifest();
    let actual = owner.catalog();
    assert_eq!(actual.functions(), expected.functions());
    assert_eq!(actual.fingerprint(), expected.fingerprint());
    for (i, name) in NAMES.iter().enumerate() {
        let functions = actual.functions_named(name);
        assert_eq!(functions.len(), 1, "{name}");
        assert_eq!(functions[0].params.len(), usize::from(ARITIES[i]));
        assert_eq!(
            HostImportSchema::from_function(actual, functions[0]),
            HostImportSchema::from_function(&expected, expected.function(name).unwrap())
        );
    }
    let mut exact = Vm::new(Code::default().program(true));
    owner
        .bind(&mut exact)
        .expect("bind all six independently declared schemas");
    let mut changed = Code::default().program(true);
    let mut schemas = changed
        .host_import_schemas()
        .iter()
        .cloned()
        .map(Option::unwrap)
        .collect::<Vec<_>>();
    schemas[usize::from(LEN)].params[0].schema = HostTypeSchema::String;
    changed = changed.with_host_import_schemas(schemas).unwrap();
    let error = Owner::new(Collection::Enabled)
        .unwrap()
        .bind(&mut Vm::new(changed))
        .unwrap_err();
    assert!(matches!(error, VmError::UnboundImport(name) if name == NAMES[usize::from(LEN)]));
    let mut legacy = Vm::new(Code::default().program(false));
    Owner::new(Collection::Enabled)
        .unwrap()
        .bind(&mut legacy)
        .expect_err("schema-less import bound");

    let mut decoy = HostFunctionRegistry::empty();
    for (name, arity) in NAMES.into_iter().zip(ARITIES) {
        decoy.register_static(name, arity, |_, _| panic!("legacy decoy ran"));
    }
    let error = decoy
        .bind_vm_cached(&mut Vm::new(Code::default().program(true)))
        .unwrap_err();
    assert!(matches!(error, VmError::UnboundImport(_)), "{error:?}");
}

fn self_cycles() -> Code {
    let mut code = Code::default();
    for local in 0..4 {
        code.table(local);
    }
    code.load(1);
    code.constant(Value::string("__mode"));
    code.constant(Value::string("v"));
    code.host(EDGE);
    code.ignore();
    code.load(0);
    code.load(1);
    code.host(METATABLE);
    code.ignore();
    code.table_edge(2, Value::string("self"), 2);
    code.table_edge(0, Value::Float(1.0), 2);
    code.table_edge(3, Value::string("self"), 3);
    code.table_edge(0, Value::Float(2.0), 3);
    code
}

#[test]
fn all_bindings_share_one_checked_heap_domain() {
    let mut code = self_cycles();
    code.load(0);
    code.load(1);
    code.load(2);
    code.load(3);
    code.load(0);
    code.host(LEN);
    let mut vm = run(code);
    let [a, b, c, d, Value::Float(2.0)] = vm.stack() else {
        panic!("{:?}", vm.stack());
    };
    let values = [a.clone(), b.clone(), c.clone(), d.clone()];
    let identities = values
        .each_ref()
        .map(|value| table_identity(&mut vm, value).unwrap());
    assert_eq!(
        identities.map(|(domain, _, _)| domain),
        [identities[0].0; 4]
    );
    assert_eq!(
        identities.map(|(_, slot, generation)| (slot, generation)),
        [(0, 1), (1, 1), (2, 1), (3, 1)]
    );
    let before = snapshot(&mut vm);
    Owner::new(Collection::Disabled)
        .unwrap()
        .bind(&mut vm)
        .expect_err("a second owner bound the same VM");
    assert_eq!(snapshot(&mut vm), before);
    assert_eq!(table_identity(&mut vm, &values[0]), Some(identities[0]));

    let Value::Array(carrier) = &values[0] else {
        panic!("expected issued array");
    };
    for invalid in [values[0].clone(), Value::array(carrier.to_vec())] {
        let mut code = self_cycles();
        code.constant(invalid);
        code.constant(Value::Float(3.0));
        code.load(2);
        code.host(EDGE);
        let mut refused = bind(code.program(true), Collection::Enabled);
        assert_host_error(&mut refused, "edge source");
        assert_eq!(snapshot(&mut refused), snapshot(&mut vm));
    }

    // A live successor occupies the same slot, but the retired carrier in
    // local 0 must not name it (and local 1 must never become its victim).
    let mut code = Code::default();
    code.table(0);
    code.roots(&[]);
    code.host(COLLECT);
    code.ignore();
    code.table(1);
    let mut control = run(code.clone());
    code.load(1);
    code.constant(Value::Float(1.0));
    code.load(0);
    code.host(EDGE);
    let mut refused = bind(code.program(true), Collection::Enabled);
    assert_host_error(&mut refused, "edge target");
    assert_eq!(snapshot(&mut refused), snapshot(&mut control));
}

#[test]
fn planned_roots_collect_once_and_disabled_mode_skips() {
    let mut code = self_cycles();
    code.roots(&[0, 1, 2]);
    code.host(COLLECT);
    code.ignore();
    code.table_edge(2, Value::string("self"), 2); // held stays usable
    code.load(0);
    code.host(LEN);
    code.host(RETURN);
    let program = code.program(true);
    for (collection, length, collections, nodes, peak_roots) in [
        (Collection::Enabled, 1.0, 1, 3, 3),
        (Collection::Disabled, 2.0, 0, 4, 0),
    ] {
        let mut vm = bind(program.clone(), collection);
        vm.run().unwrap();
        assert_eq!(vm.stack(), &[Value::Float(length)]);
        let (stats, _, resources) = snapshot(&mut vm);
        assert_eq!(
            (
                stats.collections,
                stats.live_nodes,
                stats.live_roots,
                stats.peak_roots,
                resources
            ),
            (
                collections,
                nodes,
                0,
                peak_roots,
                usize::try_from(nodes).unwrap()
            )
        );
    }
}

#[test]
fn root_validation_is_atomic() {
    let mut prefix = Code::default();
    for i in 0..17 {
        prefix.table(i);
    }
    let roots: Vec<u8> = (0..16).collect();
    let mut valid = prefix.clone();
    valid.roots(&roots);
    valid.host(COLLECT);
    let mut accepted = run(valid);
    let (stats, _, resources) = snapshot(&mut accepted);
    assert_eq!(
        (
            stats.collections,
            stats.live_nodes,
            stats.live_roots,
            stats.peak_roots,
            resources
        ),
        (1, 16, 0, 16, 16)
    );

    let mut foreign = Code::default();
    foreign.host(NEW_TABLE);
    let foreign = run(foreign).stack()[0].clone();
    let before = snapshot(&mut run(prefix.clone()));
    let mut missing = prefix.clone();
    missing.constant(Value::Null);
    missing.host(COLLECT);
    let mut missing = bind(missing.program(true), Collection::Enabled);
    assert_host_error(&mut missing, "packed root set");
    assert_eq!(snapshot(&mut missing), before);
    for (locals, tail, expected) in [
        ((0..17).collect::<Vec<_>>(), None, "root limit"),
        (vec![0, 0], None, "duplicate root"),
        (vec![0], Some(Value::Null), "live table root"),
        (vec![0], Some(foreign), "live table root"),
    ] {
        for collection in [Collection::Enabled, Collection::Disabled] {
            let mut code = prefix.clone();
            code.roots(&locals);
            if let Some(tail) = &tail {
                code.constant(tail.clone());
                code.call(BuiltinFunction::ArrayPush.call_index(), 2);
            }
            code.host(COLLECT);
            let mut vm = bind(code.program(true), collection);
            assert_host_error(&mut vm, expected);
            assert_eq!(snapshot(&mut vm), before);
        }
    }

    let mut stale = Code::default();
    stale.table(0);
    stale.roots(&[]);
    stale.host(COLLECT);
    stale.ignore();
    stale.table(1);
    let before = snapshot(&mut run(stale.clone()));
    stale.roots(&[1, 0]);
    stale.host(COLLECT);
    let mut vm = bind(stale.program(true), Collection::Enabled);
    assert_host_error(&mut vm, "live table root");
    assert_eq!(snapshot(&mut vm), before);
}

#[test]
fn edge_and_metatable_preflight_before_mutation() {
    let prefix = self_cycles();
    let mut control = run(prefix.clone());
    let before = snapshot(&mut control);
    let graph = weak_table_contents(&mut control);
    assert_eq!(
        graph.0,
        Some((1, 1)),
        "metatable established before refusal"
    );
    for (op, args, expected) in [
        (
            EDGE,
            vec![Some(Value::Null), Some(Value::Float(1.0)), None],
            "edge source",
        ),
        (
            EDGE,
            vec![None, Some(Value::Float(1.0)), Some(Value::Int(1))],
            "edge target",
        ),
        (EDGE, vec![None, Some(Value::Float(f64::NAN)), None], "NaN"),
        (EDGE, vec![None, Some(Value::Bool(false)), None], "edge key"),
        (
            METATABLE,
            vec![None, Some(Value::Int(1))],
            "metatable target",
        ),
        (METATABLE, vec![Some(Value::Null), None], "metatable owner"),
        (RETURN, vec![None], "scalar"),
    ] {
        let mut code = prefix.clone();
        for arg in args {
            match arg {
                Some(value) => code.constant(value),
                None => code.load(0),
            }
        }
        code.host(op);
        let mut vm = bind(code.program(true), Collection::Enabled);
        assert_host_error(&mut vm, expected);
        assert_eq!(snapshot(&mut vm), before);
        assert_eq!(weak_table_contents(&mut vm), graph);
    }
}

fn weak_table_contents(vm: &mut Vm) -> (Option<(u32, u32)>, [Value; 2]) {
    let weak = vm.locals()[0].clone();
    let host = vm.host_context();
    let heap = host.scope_state::<LuaHeap>().unwrap();
    let GuestClass::Table(weak) = heap.guest_class(&weak) else {
        panic!("weak table no longer live");
    };
    (
        heap.metatable(weak)
            .unwrap()
            .map(|table| (table.slot(), table.generation())),
        [
            heap.number_value(weak, 1.0).unwrap(),
            heap.number_value(weak, 2.0).unwrap(),
        ],
    )
}
