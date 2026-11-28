//! Expression lowering over the admitted Lua syntax and resolver identities.

use super::analysis::ImportRole;
use super::ast::{Args, BinOp, Expr as LuaExpr, Field, Name, NumberKind, Span, Suffix, UnOp};
use super::support::build_lua_return_expr;
use super::{DirectLowerer, LuaLoweredExpr, fresh_lua_direct_temp};
use vm::{AssignmentKind, BuiltinFunction, Expr, LocalIrBuilder, ParseError, Stmt};
use vm::{is_builtin_namespace, resolve_builtin_namespace_call};

pub(super) fn lua_ir_call(index: u16, args: Vec<Expr>) -> Expr {
    Expr::Call(index, Vec::new(), args, None, None)
}

pub(super) fn build_lua_unpack_get_expr(target: Expr, index: i64) -> Expr {
    lua_ir_call(
        BuiltinFunction::Get.call_index(),
        vec![target, Expr::Int(index)],
    )
}

impl DirectLowerer<'_> {
    pub(super) fn scalar(&mut self, expr: &LuaExpr) -> Result<Expr, ParseError> {
        Ok(self.expression(expr, false)?.expr)
    }

    pub(super) fn expression(
        &mut self,
        expr: &LuaExpr,
        multi: bool,
    ) -> Result<LuaLoweredExpr, ParseError> {
        let span = expr.span();
        let lowered = match expr {
            LuaExpr::Nil { .. } => LuaLoweredExpr::scalar(Expr::Null),
            LuaExpr::Bool { value, .. } => LuaLoweredExpr::scalar(Expr::Bool(*value)),
            LuaExpr::Number { raw, kind, .. } => {
                LuaLoweredExpr::scalar(number(raw, *kind).ok_or_else(|| self.unsupported(span))?)
            }
            LuaExpr::String { bytes, .. } => LuaLoweredExpr::scalar(self.string(bytes, span)?),
            LuaExpr::Name { name, .. } => self.read_local(name)?,
            LuaExpr::Paren { inner, .. } => self.expression(inner, false)?,
            LuaExpr::Unary { op, expr, .. } => {
                let expr = Box::new(self.scalar(expr)?);
                LuaLoweredExpr::scalar(match op {
                    UnOp::Neg => Expr::Neg(expr),
                    UnOp::Not | UnOp::Bang => Expr::Not(expr),
                    _ => return Err(self.unsupported(span)),
                })
            }
            LuaExpr::BinaryChain { base, steps, .. } => {
                let mut value = self.scalar(base)?;
                for step in steps {
                    let rhs = self.scalar(&step.expr)?;
                    value = self.binary(step.op, value, rhs, step.expr.span())?;
                }
                LuaLoweredExpr::scalar(value)
            }
            LuaExpr::SuffixChain { base, steps, .. } => self.suffix(base, steps)?,
            LuaExpr::Table { fields, .. } => LuaLoweredExpr::scalar(self.table(fields, span)?),
            LuaExpr::Function { body, .. } => self.closure(body)?,
            _ => return Err(self.unsupported(span)),
        };
        Ok(if multi { lowered } else { lowered.scalarized() })
    }

    fn string(&self, bytes: &[u8], span: Span) -> Result<Expr, ParseError> {
        String::from_utf8(bytes.to_vec())
            .map(Expr::String)
            .map_err(|_| self.unsupported(span))
    }

    fn table(&mut self, fields: &[Field], span: Span) -> Result<Expr, ParseError> {
        let array = fields
            .iter()
            .all(|field| matches!(field, Field::Item { .. }));
        let mut value = lua_ir_call(
            if array {
                BuiltinFunction::ArrayNew
            } else {
                BuiltinFunction::MapNew
            }
            .call_index(),
            vec![],
        );
        for field in fields {
            value = match field {
                Field::Item { value: item, .. } if array => lua_ir_call(
                    BuiltinFunction::ArrayPush.call_index(),
                    vec![value, self.scalar(item)?],
                ),
                Field::Name {
                    name, value: item, ..
                } => lua_ir_call(
                    BuiltinFunction::Set.call_index(),
                    vec![value, Expr::String(self.name(name)?), self.scalar(item)?],
                ),
                Field::Index {
                    key: LuaExpr::String { bytes, span },
                    value: item,
                    ..
                } => lua_ir_call(
                    BuiltinFunction::Set.call_index(),
                    vec![value, self.string(bytes, *span)?, self.scalar(item)?],
                ),
                _ => return Err(self.unsupported(span)),
            };
        }
        Ok(value)
    }

    fn suffix(&mut self, base: &LuaExpr, steps: &[Suffix]) -> Result<LuaLoweredExpr, ParseError> {
        // The spelling is an output label only. Resolve the exact use before
        // deciding whether any namespace or global dispatch is applicable.
        let (mut value, rest) = match (base, steps) {
            (
                LuaExpr::Name { name, .. },
                [
                    Suffix::Field {
                        name: member,
                        nav: false,
                        ..
                    },
                    Suffix::Call {
                        args,
                        nav: false,
                        span,
                    },
                    rest @ ..,
                ],
            ) => {
                let binding = self.unit.use_binding(name.span);
                if binding.is_none()
                    || binding.is_some_and(|id| self.unit.import_role(id).is_some())
                {
                    (self.namespace_call(name, member, args, *span)?, rest)
                } else {
                    (self.expression(base, false)?, steps)
                }
            }
            (
                LuaExpr::Name { name, .. },
                [
                    Suffix::Call {
                        args,
                        nav: false,
                        span,
                    },
                    rest @ ..,
                ],
            ) => (self.named_call(name, args, *span)?, rest),
            _ => (self.expression(base, false)?, steps),
        };
        for step in rest {
            let target = value.scalarized();
            value = match step {
                Suffix::Field { name, nav, span } => {
                    let member = self.name(name)?;
                    let expr = if *nav {
                        build_lua_optional_member_expr(target.expr, member, &mut self.builder)
                            .ok_or_else(|| self.unsupported(*span))?
                    } else {
                        lua_ir_call(
                            BuiltinFunction::Get.call_index(),
                            vec![target.expr, Expr::String(member)],
                        )
                    };
                    LuaLoweredExpr::scalar(expr)
                }
                Suffix::Index {
                    key, nav: false, ..
                } => LuaLoweredExpr::scalar(lua_ir_call(
                    BuiltinFunction::Get.call_index(),
                    vec![target.expr, self.scalar(key)?],
                )),
                Suffix::Call {
                    args,
                    nav: false,
                    span,
                } => {
                    let args = self.arguments(args)?;
                    self.call_value(target, args, *span)?
                }
                _ => return Err(self.unsupported(step.span())),
            };
        }
        Ok(value)
    }

    fn namespace_call(
        &mut self,
        root: &Name,
        member: &Name,
        args: &Args,
        span: Span,
    ) -> Result<LuaLoweredExpr, ParseError> {
        let args = self.arguments(args)?;
        let member = self.name(member)?;
        let binding = self.unit.use_binding(root.span);
        let role = binding.and_then(|id| self.unit.import_role(id));
        let qualified = match role {
            Some(ImportRole::Namespace { alias, .. }) => {
                let name = format!("{alias}::{member}");
                self.implicit_externs.insert(name.clone());
                name
            }
            Some(ImportRole::Host { spec, .. }) if is_builtin_namespace(spec.text()) => {
                let value = lower_lua_regex_or_builtin_namespace_call(spec.text(), &member, args)
                    .ok_or_else(|| self.unsupported(span))?;
                return Ok(LuaLoweredExpr::scalar(value));
            }
            Some(ImportRole::Host { spec, .. }) => format!("{}::{member}", spec.text()),
            Some(_) => return Err(self.unsupported(span)),
            None if binding.is_none() => {
                let root_text = self.name(root)?;
                if is_builtin_namespace(&root_text) {
                    let value =
                        lower_lua_regex_or_builtin_namespace_call(&root_text, &member, args)
                            .ok_or_else(|| self.unsupported(span))?;
                    return Ok(LuaLoweredExpr::scalar(value));
                }
                format!("{root_text}::{member}")
            }
            None => return Err(self.unsupported(span)),
        };
        self.external_call(&qualified, args, span)
    }

    fn named_call(
        &mut self,
        name: &Name,
        args: &Args,
        span: Span,
    ) -> Result<LuaLoweredExpr, ParseError> {
        if self.unit.use_binding(name.span).is_some() || self.raw_local_slot(name).is_some() {
            let callee = self.read_local(name)?;
            let args = self.arguments(args)?;
            return self.call_value(callee, args, span);
        }
        let text = self.name(name)?;
        match text.as_str() {
            "print" => {
                let args = self.arguments(args)?;
                self.external_call(&text, args, span)
            }
            "pcall" | "xpcall" => {
                let Args::List(list) = args else {
                    return Err(self.unsupported(span));
                };
                let skip = if text == "xpcall" { 2 } else { 1 };
                let tail = list
                    .exprs
                    .get(skip..)
                    .ok_or_else(|| self.unsupported(span))?;
                let callee = self.expression(&list.exprs[0], false)?;
                let args = tail
                    .iter()
                    .map(|arg| self.scalar(arg))
                    .collect::<Result<_, _>>()?;
                let call = self.call_value(callee, args, span)?;
                let arity = call.unpack_arity + 1;
                Ok(build_lua_return_expr(
                    Some(vec![LuaLoweredExpr::scalar(Expr::Bool(true)), call]),
                    arity,
                    &mut self.builder,
                    self.unit.physical().line_of(span.start),
                ))
            }
            _ if self.builder.has_declared_function(&text) => {
                let args = self.arguments(args)?;
                self.external_call(&text, args, span)
            }
            _ => Err(self.error(name.span, format!("unknown function '{text}'"))),
        }
    }

    fn external_call(
        &mut self,
        name: &str,
        args: Vec<Expr>,
        span: Span,
    ) -> Result<LuaLoweredExpr, ParseError> {
        let arity = u8::try_from(args.len()).map_err(|_| self.unsupported(span))?;
        self.builder.declare_function(name, Some(arity))?;
        self.builder
            .resolve_call_expr(name, args)
            .map(LuaLoweredExpr::scalar)
            .ok_or_else(|| self.unsupported(span))
    }

    fn call_value(
        &self,
        callee: LuaLoweredExpr,
        args: Vec<Expr>,
        span: Span,
    ) -> Result<LuaLoweredExpr, ParseError> {
        let expr = match callee.expr {
            Expr::Var(slot) => Expr::LocalCall(slot, Vec::new(), args, None),
            Expr::Closure(closure) => Expr::ClosureCall(closure, args),
            _ => return Err(self.unsupported(span)),
        };
        Ok(LuaLoweredExpr {
            expr,
            unpack_arity: callee.callable_return_arity.unwrap_or(1),
            callable_return_arity: None,
        })
    }

    fn arguments(&mut self, args: &Args) -> Result<Vec<Expr>, ParseError> {
        match args {
            Args::List(list) => list.exprs.iter().map(|arg| self.scalar(arg)).collect(),
            Args::String { span, bytes } => Ok(vec![self.string(bytes, *span)?]),
            Args::Table { span, fields } => Ok(vec![self.table(fields, *span)?]),
        }
    }

    fn binary(&mut self, op: BinOp, lhs: Expr, rhs: Expr, span: Span) -> Result<Expr, ParseError> {
        let build = match op {
            BinOp::Add => Expr::Add,
            BinOp::Sub => Expr::Sub,
            BinOp::Mul => Expr::Mul,
            BinOp::Div => Expr::Div,
            BinOp::Mod => Expr::Mod,
            BinOp::Eq => Expr::Eq,
            BinOp::Ne => return Ok(Expr::Not(Box::new(Expr::Eq(Box::new(lhs), Box::new(rhs))))),
            BinOp::Lt => Expr::Lt,
            BinOp::Gt => Expr::Gt,
            BinOp::Le | BinOp::Ge => {
                let builder = &mut self.builder;
                let lhs_slot = builder.alloc_local_named(&fresh_lua_direct_temp("cmp_lhs"))?;
                let rhs_slot = builder.alloc_local_named(&fresh_lua_direct_temp("cmp_rhs"))?;
                let line = self.unit.physical().line_of(span.start);
                let a = Expr::Var(lhs_slot);
                let b = Expr::Var(rhs_slot);
                let strict = if op == BinOp::Le { Expr::Lt } else { Expr::Gt };
                return Ok(Expr::Block {
                    stmts: vec![
                        super::let_value(lhs_slot, lhs, line),
                        super::let_value(rhs_slot, rhs, line),
                    ],
                    expr: Box::new(Expr::Or(
                        Box::new(strict(Box::new(a.clone()), Box::new(b.clone()))),
                        Box::new(Expr::Eq(Box::new(a), Box::new(b))),
                    )),
                });
            }
            BinOp::And => Expr::And,
            BinOp::Or => Expr::Or,
            _ => return Err(self.unsupported(span)),
        };
        Ok(build(Box::new(lhs), Box::new(rhs)))
    }
}

fn number(raw: &str, kind: NumberKind) -> Option<Expr> {
    match kind {
        NumberKind::Integer => raw.parse::<i64>().ok().map(Expr::Int),
        NumberKind::Float => raw.parse::<f64>().ok().map(Expr::Float),
        NumberKind::HexInteger => i64::from_str_radix(raw.get(2..)?, 16).ok().map(Expr::Int),
        _ => None,
    }
}

fn lower_lua_regex_or_builtin_namespace_call(
    namespace: &str,
    member: &str,
    mut args: Vec<Expr>,
) -> Option<Expr> {
    if namespace == "re" {
        let builtin = match member {
            "match" => BuiltinFunction::ReMatch,
            "find" => BuiltinFunction::ReFind,
            "replace" => BuiltinFunction::ReReplace,
            "split" => BuiltinFunction::ReSplit,
            "captures" => BuiltinFunction::ReCaptures,
            _ => return None,
        };
        if builtin.accepts_arity(u8::try_from(args.len()).ok()?) {
            return Some(lua_ir_call(builtin.call_index(), args));
        }
        // Preserve the previous Lua frontend behavior where regex flags are
        // accepted as a third argument and rewritten into an inline pattern.
        if args.len() == usize::from(builtin.arity()) + 1 {
            let flags = args.pop()?;
            let pattern = args.first().cloned()?;
            args[0] = apply_lua_regex_flags_to_pattern_expr(pattern, flags);
            return Some(lua_ir_call(builtin.call_index(), args));
        }
        return None;
    }

    let builtin = resolve_builtin_namespace_call(namespace, member)?;
    if !builtin.accepts_arity(u8::try_from(args.len()).ok()?) {
        return None;
    }
    Some(lua_ir_call(builtin.call_index(), args))
}

fn apply_lua_regex_flags_to_pattern_expr(pattern: Expr, flags: Expr) -> Expr {
    let prefix = lua_ir_call(
        BuiltinFunction::Concat.call_index(),
        vec![Expr::String("(?".to_string()), flags],
    );
    let prefix = lua_ir_call(
        BuiltinFunction::Concat.call_index(),
        vec![prefix, Expr::String(")".to_string())],
    );
    lua_ir_call(BuiltinFunction::Concat.call_index(), vec![prefix, pattern])
}

fn build_lua_optional_member_expr(
    target: Expr,
    member: String,
    builder: &mut LocalIrBuilder,
) -> Option<Expr> {
    let line = 1;
    let target_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("opt_target"))
        .ok()?;
    let result_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("opt_result"))
        .ok()?;
    let keys_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("opt_keys"))
        .ok()?;
    let idx_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("opt_idx"))
        .ok()?;
    let found_slot = builder
        .alloc_local_named(&fresh_lua_direct_temp("opt_found"))
        .ok()?;

    let keys_len_expr = || {
        lua_ir_call(
            BuiltinFunction::Len.call_index(),
            vec![Expr::Var(keys_slot)],
        )
    };
    let current_key_expr = || {
        lua_ir_call(
            BuiltinFunction::Get.call_index(),
            vec![Expr::Var(keys_slot), Expr::Var(idx_slot)],
        )
    };

    Some(Expr::Block {
        stmts: vec![
            Stmt::Let {
                index: target_slot,
                declared_schema: None,
                expr: target,
                line,
            },
            Stmt::Let {
                index: result_slot,
                declared_schema: None,
                expr: Expr::Null,
                line,
            },
            Stmt::IfElse {
                condition: Expr::Not(Box::new(Expr::Eq(
                    Box::new(Expr::Var(target_slot)),
                    Box::new(Expr::Null),
                ))),
                then_branch: vec![
                    Stmt::Let {
                        index: keys_slot,
                        declared_schema: None,
                        expr: lua_ir_call(
                            BuiltinFunction::Keys.call_index(),
                            vec![Expr::Var(target_slot)],
                        ),
                        line,
                    },
                    Stmt::Let {
                        index: idx_slot,
                        declared_schema: None,
                        expr: Expr::Int(0),
                        line,
                    },
                    Stmt::Let {
                        index: found_slot,
                        declared_schema: None,
                        expr: Expr::Bool(false),
                        line,
                    },
                    Stmt::While {
                        condition: Expr::Lt(
                            Box::new(Expr::Var(idx_slot)),
                            Box::new(keys_len_expr()),
                        ),
                        body: vec![Stmt::IfElse {
                            condition: Expr::Eq(
                                Box::new(current_key_expr()),
                                Box::new(Expr::String(member.clone())),
                            ),
                            then_branch: vec![
                                Stmt::Assign {
                                    kind: AssignmentKind::Set,
                                    index: found_slot,
                                    expr: Expr::Bool(true),
                                    line,
                                },
                                Stmt::Assign {
                                    kind: AssignmentKind::Set,
                                    index: idx_slot,
                                    expr: keys_len_expr(),
                                    line,
                                },
                            ],
                            else_branch: vec![Stmt::Assign {
                                kind: AssignmentKind::Set,
                                index: idx_slot,
                                expr: Expr::Add(
                                    Box::new(Expr::Var(idx_slot)),
                                    Box::new(Expr::Int(1)),
                                ),
                                line,
                            }],
                            line,
                        }],
                        line,
                    },
                    Stmt::IfElse {
                        condition: Expr::Var(found_slot),
                        then_branch: vec![Stmt::Assign {
                            kind: AssignmentKind::Set,
                            index: result_slot,
                            expr: lua_ir_call(
                                BuiltinFunction::Get.call_index(),
                                vec![Expr::Var(target_slot), Expr::String(member)],
                            ),
                            line,
                        }],
                        else_branch: Vec::new(),
                        line,
                    },
                ],
                else_branch: Vec::new(),
                line,
            },
        ],
        expr: Box::new(Expr::Var(result_slot)),
    })
}
