//! Exact, bounded 32-bit Number operations using typed Float primitives.
//! Shared primitive conversion precedes unchanged bounded Float algorithms.
use super::super::prelude::object::{
    add, and, assign, branch, call, choose, eq, lt, mul, not, or, sub, var,
};
use super::primitive_number::{Operator, Role};
use super::*;

#[derive(Clone, Copy)]
pub(in super::super) enum Operation {
    And,
    Or,
    Xor,
    Left,
    Right,
    UnsignedRight,
}
impl Operation {
    pub(in super::super) fn from_op(op: ast::BinaryOp) -> Option<Self> {
        Some(match op {
            ast::BinaryOp::BitAnd => Self::And,
            ast::BinaryOp::BitOr => Self::Or,
            ast::BinaryOp::BitXor => Self::Xor,
            ast::BinaryOp::LShift => Self::Left,
            ast::BinaryOp::RShift => Self::Right,
            ast::BinaryOp::ZeroFillRShift => Self::UnsignedRight,
            _ => return None,
        })
    }
}
const MODULUS: f64 = 4294967296.0;
fn f(x: f64) -> Expr {
    Expr::Float(x)
}
fn modulo(a: Expr, b: Expr) -> Expr {
    Expr::Mod(Box::new(a), Box::new(b))
}
fn div(a: Expr, b: Expr) -> Expr {
    Expr::Div(Box::new(a), Box::new(b))
}
fn math(b: BuiltinFunction, x: Expr) -> Expr {
    call(b.call_index(), vec![x])
}
fn needs_to_primitive(kind: Kind) -> bool {
    matches!(kind, Kind::Array | Kind::Object)
}

/// The timer argument conversion also has to supply an observable `valueOf`
/// for a value whose source kind is not proven: `ToInt32` of a Dynamic value
/// that turns out to be an object must reach its `valueOf`, and treating the
/// whole Dynamic domain as NaN would silently convert such a handle to `0`
/// (which `clearTimeout` would then apply to slot 0). The shared numeric
/// DefaultValue helper already passes non-object tags through unchanged, so
/// admitting it for Dynamic is exactly the ES5 ToNumber step.
fn timer_needs_to_primitive(kind: Kind) -> bool {
    needs_to_primitive(kind) || matches!(kind, Kind::Dynamic)
}
fn positive_zero(x: Expr) -> Expr {
    choose(eq(x.clone(), f(0.0)), f(0.0), x)
}
fn signed(x: Expr) -> Expr {
    choose(lt(x.clone(), f(2147483648.0)), x.clone(), sub(x, f(MODULUS)))
}

impl Lowerer<'_> {
    /// Lazily bypass trunc/remainder for zero and nonfinite payloads. The
    /// remainder, unlike quotient reconstruction, retains low bits of huge x.
    fn bitwise_uint32(
        &mut self,
        x: u16,
        span: swc_common::Span,
    ) -> Result<(u16, Vec<Stmt>), ParseError> {
        let line = self.line(span);
        let (u, init) = self.bind_typed(f(0.0), TypeSchema::Float, span)?;
        let (t, trunc) = self.bind_typed(
            math(BuiltinFunction::MathTrunc, var(x)),
            TypeSchema::Float,
            span,
        )?;
        let (r, rem) = self.bind_typed(modulo(var(t), f(MODULUS)), TypeSchema::Float, span)?;
        Ok((
            u,
            vec![
                init,
                branch(
                    and(
                        math(BuiltinFunction::MathIsFinite, var(x)),
                        not(eq(var(x), f(0.0))),
                    ),
                    vec![
                        trunc,
                        rem,
                        assign(
                            u,
                            positive_zero(choose(
                                lt(var(r), f(0.0)),
                                add(var(r), f(MODULUS)),
                                var(r),
                            )),
                            line,
                        ),
                    ],
                    vec![],
                    line,
                ),
            ],
        ))
    }

    /// ES5 `ToInt32` followed by the timer clamp: every negative result
    /// becomes zero.
    ///
    /// Used by `setTimeout`, where a negative delay means "past due", which is
    /// the same thing as due now.
    pub(in crate::javascript) fn es5_to_int32_nonnegative(
        &mut self,
        value: u16,
        kind: Kind,
        span: swc_common::Span,
    ) -> Result<(u16, Vec<Stmt>), ParseError> {
        self.es5_to_int32_clamped(value, kind, span, true)
    }

    /// ES5 `ToInt32` with the exact signed 32-bit result, no clamp.
    ///
    /// Used by `clearTimeout`: the pinned reference only cancels a handle in
    /// `0..16`, so a negative conversion stays negative and is a silent no-op
    /// instead of aliasing slot 0.
    pub(in crate::javascript) fn es5_to_int32_signed(
        &mut self,
        value: u16,
        kind: Kind,
        span: swc_common::Span,
    ) -> Result<(u16, Vec<Stmt>), ParseError> {
        self.es5_to_int32_clamped(value, kind, span, false)
    }

    /// Shared ES5 `ToInt32` implementation.
    ///
    /// An ordinary object argument runs the shared primitive-number
    /// conversion, so `valueOf` is observable exactly as the ES5 contract
    /// requires. Scalar arguments use the bounded ES5 `ToNumber` this frontend
    /// already applies to call arguments (`Number`, `Null`, `Boolean` and
    /// `String` through the published StringNumericLiteral parser; an
    /// unproved dynamic value stays `NaN`). The 32-bit projection is the exact
    /// `bitwise_uint32` + `signed` pair the bitwise operators use, and the
    /// result is an `Int` slot, which is what the `compat_timer` imports
    /// declare: the host never observes a Number.
    fn es5_to_int32_clamped(
        &mut self,
        value: u16,
        kind: Kind,
        span: swc_common::Span,
        clamp_to_zero: bool,
    ) -> Result<(u16, Vec<Stmt>), ParseError> {
        let line = self.line(span);
        let mut stmts = Vec::new();
        let number = if timer_needs_to_primitive(kind) && !self.in_dead_capability() {
            let helper = self
                .objects
                .as_ref()
                .map(|objects| objects.numeric_default_value)
                .ok_or_else(|| self.error(span, "ordinary runtime missing"))?;
            let carrier = self.active_carrier(span)?;
            let primitive = self.consume_value_result(
                Self::guest_call(
                    helper,
                    vec![var(carrier), var(value), Expr::Bool(false)],
                ),
                span,
                &mut stmts,
            )?;
            let (number, initialize) = self.bind_typed(f(0.0), TypeSchema::Float, span)?;
            stmts.push(initialize);
            let project = self.assign_primitive_number(primitive, number, span)?;
            if let Some(normal) = self.pending_normal {
                stmts.push(branch(var(normal), project, vec![], line));
            } else {
                stmts.extend(project);
            }
            number
        } else {
            let carrier = self.active_carrier(span)?;
            let parser = self.published_number_parser().ok_or_else(|| {
                self.error(
                    span,
                    "timer argument conversion requires the published Number parser",
                )
            })?;
            let (number, initialize) = self.bind_typed(
                super::super::prelude::values::number_argument(parser, carrier, var(value)),
                TypeSchema::Float,
                span,
            )?;
            stmts.push(initialize);
            number
        };
        let (uint32, mut convert) = self.bitwise_uint32(number, span)?;
        stmts.append(&mut convert);
        let (signed_value, signed_init) =
            self.bind_typed(signed(var(uint32)), TypeSchema::Float, span)?;
        stmts.push(signed_init);
        // A `setTimeout` delay that converted negative is past due, which is
        // the same as due now, so it clamps to zero. A `clearTimeout` handle
        // must keep its sign: the pinned reference silently ignores anything
        // outside `0..16`, and clamping would alias it onto slot 0.
        let projected = if clamp_to_zero {
            choose(lt(var(signed_value), f(0.0)), f(0.0), var(signed_value))
        } else {
            var(signed_value)
        };
        let (projected_value, projected_init) =
            self.bind_typed(projected, TypeSchema::Float, span)?;
        stmts.push(projected_init);
        let (int, int_init) = self.bind_typed(
            Self::builtin_call(
                BuiltinFunction::CheckedIntFromNumber.call_index(),
                vec![var(projected_value)],
            ),
            TypeSchema::Int,
            span,
        )?;
        stmts.push(int_init);
        Ok((int, stmts))
    }

    pub(super) fn bitwise_compute(
        &mut self,
        op: Operation,
        a: u16,
        b: u16,
        span: swc_common::Span,
    ) -> Result<(Expr, Vec<Stmt>), ParseError> {
        let line = self.line(span);
        let (u, mut stmts) = self.bitwise_uint32(a, span)?;
        let (v, mut rhs) = self.bitwise_uint32(b, span)?;
        stmts.append(&mut rhs);
        let result = match op {
            Operation::And | Operation::Or | Operation::Xor => {
                let (out, init) = self.bind_typed(f(0.0), TypeSchema::Float, span)?;
                let (weight, wi) = self.bind_typed(f(1.0), TypeSchema::Float, span)?;
                let (count, ci) = self.bind_typed(Expr::Int(0), TypeSchema::Int, span)?;
                stmts.extend([init, wi, ci]);
                let ap = eq(modulo(var(u), f(2.0)), f(1.0));
                let bp = eq(modulo(var(v), f(2.0)), f(1.0));
                let take = match op {
                    Operation::And => and(ap, bp),
                    Operation::Or => or(ap, bp),
                    Operation::Xor => not(eq(ap, bp)),
                    _ => unreachable!(),
                };
                // Exactly 32 iterations for all inputs, constant scalar scratch.
                stmts.push(Stmt::While {
                    condition: lt(var(count), Expr::Int(32)),
                    body: vec![
                        branch(
                            take,
                            vec![assign(out, add(var(out), var(weight)), line)],
                            vec![],
                            line,
                        ),
                        assign(
                            u,
                            math(BuiltinFunction::MathFloor, div(var(u), f(2.0))),
                            line,
                        ),
                        assign(
                            v,
                            math(BuiltinFunction::MathFloor, div(var(v), f(2.0))),
                            line,
                        ),
                        assign(weight, mul(var(weight), f(2.0)), line),
                        assign(count, add(var(count), Expr::Int(1)), line),
                    ],
                    line,
                });
                signed(var(out))
            }
            Operation::Left | Operation::Right | Operation::UnsignedRight => {
                let (count, ci) =
                    self.bind_typed(modulo(var(v), f(32.0)), TypeSchema::Float, span)?;
                let (scale, si) = self.bind_typed(f(1.0), TypeSchema::Float, span)?;
                let (cursor, ii) = self.bind_typed(f(0.0), TypeSchema::Float, span)?;
                stmts.extend([ci, si, ii]);
                // Count is in [0,31]. Exact power-of-two scaling, no powf.
                stmts.push(Stmt::While {
                    condition: lt(var(cursor), var(count)),
                    body: vec![
                        assign(scale, mul(var(scale), f(2.0)), line),
                        assign(cursor, add(var(cursor), f(1.0)), line),
                    ],
                    line,
                });
                match op {
                    Operation::Left => signed(modulo(mul(var(u), var(scale)), f(MODULUS))),
                    Operation::Right => {
                        math(BuiltinFunction::MathFloor, div(signed(var(u)), var(scale)))
                    }
                    Operation::UnsignedRight => {
                        math(BuiltinFunction::MathFloor, div(var(u), var(scale)))
                    }
                    _ => unreachable!(),
                }
            }
        };
        Ok((positive_zero(result), stmts))
    }

    fn bind_bitwise_number_projection(
        &mut self,
        slot: u16,
        kind: Kind,
        span: swc_common::Span,
        op: Operator,
        role: Role,
    ) -> Result<(u16, Vec<Stmt>), ParseError> {
        if !needs_to_primitive(kind) || self.in_dead_capability() {
            let (number, projection) = self.bind_typed(
                self.primitive_number_projection(slot, kind, span, op, role)?,
                TypeSchema::Float,
                span,
            )?;
            return Ok((number, vec![projection]));
        }

        self.require_primitive_number_site(kind, span, op, role)?;
        let helper = self
            .objects
            .as_ref()
            .map(|objects| objects.numeric_default_value)
            .ok_or_else(|| self.error(span, "ordinary runtime missing"))?;
        let carrier = self.active_carrier(span)?;
        let mut statements = Vec::new();
        let primitive = self.consume_value_result(
            Self::guest_call(helper, vec![var(carrier), var(slot), Expr::Bool(false)]),
            span,
            &mut statements,
        )?;
        let (number, initialize) = self.bind_typed(f(0.0), TypeSchema::Float, span)?;
        statements.push(initialize);
        let project = self.assign_primitive_number(primitive, number, span)?;
        if let Some(normal) = self.pending_normal {
            statements.push(branch(var(normal), project, vec![], self.line(span)));
        } else {
            statements.extend(project);
        }
        Ok((number, statements))
    }

    fn assign_primitive_number(
        &self,
        primitive: u16,
        number: u16,
        span: swc_common::Span,
    ) -> Result<Vec<Stmt>, ParseError> {
        let line = self.line(span);
        let parser = self.published_number_parser().ok_or_else(|| {
            self.error(
                span,
                "Primitive numeric parser must precede the runtime index window",
            )
        })?;
        let carrier = self.active_carrier(span)?;
        let is = |tag| eq(value::field(primitive, "tag"), Expr::Int(tag));
        let set = |expr| assign(number, expr, line);
        let parsed = call(
            parser,
            vec![var(carrier), var(primitive), Expr::Int(0), f(0.0)],
        );
        let primitive_ok = or(
            or(is(value::NUMBER), is(value::BOOLEAN)),
            or(or(is(value::NULL), is(value::UNDEFINED)), is(value::STRING)),
        );
        Ok(vec![
            Stmt::Expr {
                expr: call(BuiltinFunction::Assert.call_index(), vec![primitive_ok]),
                line,
            },
            branch(
                is(value::NUMBER),
                vec![set(div(value::field(primitive, "number"), f(1.0)))],
                vec![branch(
                    is(value::BOOLEAN),
                    vec![branch(
                        value::field(primitive, "flag"),
                        vec![set(f(1.0))],
                        vec![set(f(0.0))],
                        line,
                    )],
                    vec![branch(
                        is(value::NULL),
                        vec![set(f(0.0))],
                        vec![branch(
                            is(value::UNDEFINED),
                            vec![set(f(f64::NAN))],
                            vec![set(parsed)],
                            line,
                        )],
                        line,
                    )],
                    line,
                )],
                line,
            ),
        ])
    }

    pub(in super::super) fn lower_bitwise(
        &mut self,
        binary: &ast::BinExpr,
    ) -> Result<Lowered, ParseError> {
        let span = binary.span;
        let line = self.line(span);
        let op = Operation::from_op(binary.op).expect("exact bitwise route");
        let conversion_op = Operator::binary(binary.op).expect("exact bitwise conversion");
        let left = self.expr(&binary.left)?;
        let right = self.expr(&binary.right)?;
        let mut owned = left.owned_roots;
        owned.extend(right.owned_roots);
        let (l, mut stmts) = self.bind_evaluation(left.expr, left.kind, binary.left.span())?;
        let out = if self.pending_normal.is_some() {
            let (out, init) = self.bind_temp_bare(value::number(f(0.0)), span)?;
            stmts.push(init);
            Some(out)
        } else {
            None
        };
        let (r, mut rhs) = self.bind_evaluation(right.expr, right.kind, binary.right.span())?;
        owned.extend([l, r].into_iter().filter(|slot| self.has_root(*slot)));
        let (a, pa) =
            self.bind_bitwise_number_projection(l, left.kind, span, conversion_op, Role::Left)?;
        let (b, pb) =
            self.bind_bitwise_number_projection(r, right.kind, span, conversion_op, Role::Right)?;
        let (result, mut computation) = self.bitwise_compute(op, a, b, span)?;
        let object_conversion = needs_to_primitive(left.kind) || needs_to_primitive(right.kind);
        let boxed = value::number(result);
        let mut compute = pa;
        let result = if let Some(normal) = self.pending_normal {
            let out = out.expect("pending bitwise placeholder");
            if object_conversion {
                // The result slot is bound inside the computation. The store
                // has to stay in that same branch or the slot is unread on
                // the path that skipped the binding.
                let mut guarded = pb;
                guarded.append(&mut computation);
                guarded.push(assign(out, boxed, line));
                compute.push(branch(var(normal), guarded, vec![], line));
            } else {
                compute.extend(pb);
                compute.append(&mut computation);
                compute.push(assign(out, boxed, line));
            }
            // Both original evaluations finish before either projection. A
            // throwing RHS therefore wins over an invalid actual LHS type.
            rhs.push(branch(var(normal), compute, vec![], line));
            stmts.push(branch(var(normal), rhs, vec![], line));
            var(out)
        } else {
            compute.extend(pb);
            compute.append(&mut computation);
            stmts.append(&mut rhs);
            stmts.append(&mut compute);
            boxed
        };
        Ok(Lowered {
            expr: Expr::Block {
                stmts,
                expr: Box::new(result),
            },
            kind: Kind::Number,
            array_length: None,
            owned_roots: Self::compose_owned(owned.into_iter().filter(|slot| self.has_root(*slot))),
        })
    }

    pub(in super::super) fn lower_bitwise_not(
        &mut self,
        unary: &ast::UnaryExpr,
    ) -> Result<Lowered, ParseError> {
        let span = unary.span;
        let line = self.line(span);
        let operand = self.expr(&unary.arg)?;
        let (slot, mut stmts) =
            self.bind_evaluation(operand.expr, operand.kind, unary.arg.span())?;
        let owned_roots = Self::compose_owned(
            operand
                .owned_roots
                .into_iter()
                .chain(std::iter::once(slot))
                .filter(|slot| self.has_root(*slot)),
        );
        let (x, mut projection) =
            self.bind_bitwise_number_projection(slot, operand.kind, span, Operator::Not, Role::Unary)?;
        let (u, conversion) = self.bitwise_uint32(x, span)?;
        let object_conversion = needs_to_primitive(operand.kind);
        let boxed = value::number(positive_zero(signed(sub(f(4294967295.0), var(u)))));
        let result = if let Some(normal) = self.pending_normal {
            let (out, init) = self.bind_temp_bare(value::number(f(0.0)), span)?;
            stmts.push(init);
            if object_conversion {
                let mut finish = conversion;
                finish.push(assign(out, boxed, line));
                projection.push(branch(var(normal), finish, vec![], line));
            } else {
                projection.extend(conversion);
                projection.push(assign(out, boxed, line));
            }
            stmts.push(branch(var(normal), projection, vec![], line));
            var(out)
        } else {
            projection.extend(conversion);
            stmts.append(&mut projection);
            boxed
        };
        Ok(Lowered {
            expr: Expr::Block {
                stmts,
                expr: Box::new(result),
            },
            kind: Kind::Number,
            array_length: None,
            owned_roots,
        })
    }
}
