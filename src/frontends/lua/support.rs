use super::expr::{build_lua_unpack_get_expr, lua_ir_call};
use super::{LuaLoweredExpr, fresh_lua_direct_temp};
use vm::{BuiltinFunction, Expr, LocalIrBuilder, Stmt};

pub(super) fn lua_return_arity(exprs: Option<&[LuaLoweredExpr]>) -> usize {
    let Some(values) = exprs else {
        return 1;
    };
    let Some((last, head)) = values.split_last() else {
        return 1;
    };
    head.len() + last.unpack_arity.max(1)
}

fn build_lua_packed_array_expr(values: Vec<Expr>) -> Expr {
    values.into_iter().fold(
        lua_ir_call(BuiltinFunction::ArrayNew.call_index(), Vec::new()),
        |array, value| lua_ir_call(BuiltinFunction::ArrayPush.call_index(), vec![array, value]),
    )
}

pub(super) fn build_lua_return_expr(
    exprs: Option<Vec<LuaLoweredExpr>>,
    target_arity: usize,
    builder: &mut LocalIrBuilder,
    line: u32,
) -> LuaLoweredExpr {
    let mut exprs = exprs.unwrap_or_default();
    if target_arity <= 1 {
        let expr = exprs
            .drain(..)
            .next()
            .map(|expr| expr.scalarized().expr)
            .unwrap_or(Expr::Null);
        return LuaLoweredExpr::scalar(expr);
    }

    let Some(last) = exprs.pop() else {
        return LuaLoweredExpr {
            expr: build_lua_packed_array_expr(vec![Expr::Null; target_arity]),
            unpack_arity: target_arity,
            callable_return_arity: None,
        };
    };

    let mut prefix_values = exprs
        .into_iter()
        .map(|expr| expr.scalarized().expr)
        .collect::<Vec<_>>();

    if last.unpack_arity <= 1 {
        prefix_values.push(last.scalarized().expr);
        while prefix_values.len() < target_arity {
            prefix_values.push(Expr::Null);
        }
        return LuaLoweredExpr {
            expr: build_lua_packed_array_expr(
                prefix_values.into_iter().take(target_arity).collect(),
            ),
            unpack_arity: target_arity,
            callable_return_arity: None,
        };
    }

    let packed_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("return_pack"))
        .expect("lua direct lowering temp allocation should not fail");
    let remaining_tail = target_arity.saturating_sub(prefix_values.len());
    let mut values = prefix_values;
    for index in 0..remaining_tail {
        values.push(build_lua_unpack_get_expr(
            Expr::Var(packed_slot),
            index as i64,
        ));
    }
    while values.len() < target_arity {
        values.push(Expr::Null);
    }

    LuaLoweredExpr {
        expr: Expr::Block {
            stmts: vec![Stmt::Let {
                index: packed_slot,
                declared_schema: None,
                expr: last.expr,
                line,
            }],
            expr: Box::new(build_lua_packed_array_expr(
                values.into_iter().take(target_arity).collect(),
            )),
        },
        unpack_arity: target_arity,
        callable_return_arity: None,
    }
}
