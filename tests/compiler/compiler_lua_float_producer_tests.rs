use vm::compiler::ir::FunctionImpl;
use vm::{
    BuiltinFunction, CompileSourceFileOptions, Expr, FrontendIr, LocalIrBuilder, OpCode,
    ParseError, Program, SourcePlugin, Stmt, TypeSchema, Value, ValueType, Vm, VmStatus,
    compile_source_with_flavor_and_options,
};

struct Probe;
static PROBE: Probe = Probe;

fn builtin(op: BuiltinFunction, args: Vec<Expr>) -> Expr {
    Expr::Call(op.call_index(), Vec::new(), args, None, None)
}

impl SourcePlugin for Probe {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: pd_vm_compat_frontends::LUA_FRONTEND_ID,
            extensions: &["lua"],
            typing_policy: vm::FrontendTypingPolicy::Dynamic,
            supports_ownership_checking: false,
        }
    }

    fn parse_source(
        &self,
        route: &str,
        _context: &vm::SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let mut builder = LocalIrBuilder::new();
        builder.declare_function("producer", Some(2))?;
        let index = builder.function_index("producer").unwrap();
        let state = builder.alloc_local_named("state")?;
        let phase = builder.alloc_local_named("phase")?;
        let mut stmts = Vec::new();
        let function_ref = Expr::FunctionRef(index, vec![]);
        let args = vec![Expr::Float(7.0), Expr::Float(3.0)];
        let invoke = match route {
            "unbound" | "hidden" | "past-end" => {
                stmts.push(Stmt::Expr {
                    expr: function_ref,
                    line: 1,
                });
                let slot = if route == "unbound" {
                    builder.alloc_local_named("unbound")?
                } else {
                    phase + if route == "hidden" { 1 } else { 2 }
                };
                Expr::LocalCall(slot, vec![], args, None)
            }
            "direct" | "materialized" => {
                if route == "materialized" {
                    stmts.push(Stmt::Expr {
                        expr: function_ref,
                        line: 1,
                    });
                }
                Expr::Call(index, vec![], args, None, None)
            }
            _ => panic!("unknown probe route {route}"),
        };
        stmts.push(Stmt::Expr {
            expr: builtin(BuiltinFunction::Get, vec![invoke, Expr::Int(0)]),
            line: 1,
        });
        let mut ir = builder.finish(stmts);
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(TypeSchema::Float); 2];
        decl.return_type = ValueType::Array;
        decl.return_schema = Some(TypeSchema::ArrayTuple(vec![TypeSchema::Float]));
        ir.function_impls.insert(
            index,
            FunctionImpl {
                param_slots: vec![state, phase],
                capture_copies: vec![],
                body_stmts: vec![],
                body_expr: builtin(
                    BuiltinFunction::ArrayPush,
                    vec![
                        builtin(BuiltinFunction::ArrayNew, vec![]),
                        Expr::Sub(Box::new(Expr::Var(state)), Box::new(Expr::Var(phase))),
                    ],
                ),
                body_expr_line: 1,
            },
        );
        Ok(ir)
    }
}

fn decode(program: &Program) -> Vec<(usize, OpCode, &[u8])> {
    let mut decoded = Vec::new();
    let mut ip = 0;
    while ip < program.code.len() {
        let op = OpCode::try_from(program.code[ip]).unwrap();
        let next = ip + 1 + op.operand_len();
        decoded.push((ip, op, &program.code[ip + 1..next]));
        ip = next;
    }
    decoded
}

#[test]
fn pinned_core_distinguishes_forbidden_callable_routes() {
    let compile = |route| {
        compile_source_with_flavor_and_options(
            route,
            pd_vm_compat_frontends::LUA_FLAVOR,
            CompileSourceFileOptions::new().with_source_plugin(&PROBE),
        )
    };
    for (route, expected_call) in [
        ("direct", OpCode::CallScript),
        ("materialized", OpCode::CallValue),
    ] {
        let program = compile(route).unwrap().program;
        vm::validate_program(&program, 0).unwrap();
        let code = decode(&program);
        let [(i, (_, op, args))] = code
            .iter()
            .enumerate()
            .filter(|(_, (_, op, _))| matches!(op, OpCode::CallValue | OpCode::CallScript))
            .collect::<Vec<_>>()[..]
        else {
            panic!("one call")
        };
        assert_eq!(*op, expected_call);
        assert_eq!(args.last(), Some(&2));
        if route == "direct" {
            assert!(program.root_callable_bindings.is_empty());
        } else {
            let [root] = program.root_callable_bindings.as_slice() else {
                panic!("one root binding")
            };
            assert!(
                matches!(code[i - 3], (_, OpCode::Ldloc, [slot]) if u16::from(*slot) == root.local_slot)
            );
        }
        let mut vm = Vm::new(program);
        assert_eq!(vm.run().unwrap(), VmStatus::Halted);
        if route == "direct" {
            assert_eq!(vm.stack(), &[Value::Float(4.0)]);
        } else {
            let [Value::Callable(leaked), Value::Float(4.0)] = vm.stack() else {
                panic!("materialized route leaks the hidden callable")
            };
            let h = vm.program().root_callable_bindings[0].local_slot as usize;
            let Value::Callable(hidden) = &vm.locals()[h] else {
                panic!("hidden root")
            };
            assert!(std::sync::Arc::ptr_eq(leaked, hidden));
        }
        println!("{route}: {expected_call:?}, Halt {:?}", vm.stack());
    }
    for (route, code) in [
        ("unbound", "E_LOCAL_UNAVAILABLE"),
        ("hidden", "E_LOCAL_BOUNDS"),
        ("past-end", "E_LOCAL_BOUNDS"),
    ] {
        let Err(error) = compile(route) else {
            panic!("{route} unexpectedly compiled")
        };
        match &error {
            vm::SourcePathError::Source(vm::SourceError::Parse(parse))
            | vm::SourcePathError::SourceWithMap {
                error: vm::SourceError::Parse(parse),
                ..
            } => {
                assert_eq!(parse.code.as_deref(), Some(code), "{route}: {error:?}");
            }
            _ => panic!("{route}: {error:?}"),
        }
        println!("{route}: {error:?}");
    }
}
