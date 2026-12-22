//! Throwaway de-risk spike for the ES5 timer adapter closure (report §4).

use std::sync::Arc;

use vm::compiler::ir::ClosureExpr;
use vm::{Expr as E, FrontendIr, ParseError, SourcePlugin, Stmt as S, TypeSchema as T};

struct Spike;

impl SourcePlugin for Spike {
    fn descriptor(&self) -> vm::SourceFrontendDescriptor {
        vm::SourceFrontendDescriptor {
            id: vm::FrontendId::new("es5-timer-adapter-spike"),
            extensions: &["timerspike"],
            typing_policy: vm::FrontendTypingPolicy::Strict,
            supports_ownership_checking: true,
        }
    }

    fn parse_source(
        &self,
        _: &str,
        context: &vm::SourceFrontendContext<'_>,
    ) -> Result<FrontendIr, ParseError> {
        let mut ir = FrontendIr {
            stmts: vec![],
            locals: 5,
            local_bindings: vec![],
            struct_schemas: Default::default(),
            unknown_type_spans: vec![],
            functions: vec![],
            function_impls: Default::default(),
            stmt_sources: vec![],
            function_sources: Default::default(),
            use_declarations: vec![],
            implicit_extern_names: vec![],
            host_api_metadata: None,
            semantic_index: None,
            parsed_semantic_index: None,
            catalog_visibility: None,
            lexer_tokens: vec![],
        };
        let set_timeout = context.install_host_function(&mut ir, "compat_timer::set_timeout", 2)?;
        let zero_args = T::Callable {
            params: vec![],
            result: Box::new(T::Unknown),
        };
        let bool_arg = T::Callable {
            params: vec![T::Bool],
            result: Box::new(T::Unknown),
        };
        ir.stmts.push(S::Let {
            index: 0,
            declared_schema: Some(zero_args),
            expr: E::Closure(ClosureExpr {
                param_slots: vec![],
                capture_copies: vec![],
                body: Box::new(E::Int(7)),
            }),
            line: 1,
        });
        ir.stmts.push(S::Let {
            index: 1,
            declared_schema: Some(bool_arg),
            expr: E::Closure(ClosureExpr {
                param_slots: vec![3],
                capture_copies: vec![(0, 4)],
                body: Box::new(E::LocalCall(4, vec![], vec![], None)),
            }),
            line: 1,
        });
        ir.stmts.push(S::Let {
            index: 2,
            declared_schema: Some(T::Int),
            expr: E::Call(
                set_timeout,
                vec![],
                vec![E::Int(0), E::Var(1)],
                None,
                None,
            ),
            line: 1,
        });
        ir.stmts.push(S::Expr {
            expr: E::Var(2),
            line: 1,
        });
        Ok(ir)
    }
}

#[test]
fn adapter_closure_compiles() {
    let base = vm::HostApiCatalog::builder()
        .build()
        .expect("empty catalog");
    let catalog = crate::runtime::timer::extend_catalog(&base);
    let compiled = vm::compile_source_with_flavor_and_options(
        "es5 timer adapter spike",
        vm::SourceFlavor::Plugin(vm::FrontendId::new("es5-timer-adapter-spike")),
        vm::CompileSourceFileOptions::new()
            .with_source_plugin(&Spike)
            .with_host_api_catalog(Arc::clone(&catalog)),
    )
    .unwrap_or_else(|error| panic!("adapter closure rejected: {error:?}"));
    println!("SPIKE OK code_len={}", compiled.program.code.len());
}
