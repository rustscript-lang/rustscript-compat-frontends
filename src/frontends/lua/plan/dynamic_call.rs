//! The admitted dynamic call shapes through the same strict entry.
//!
//! The extra-argument shape, in this order and with no other top-level
//! statement, is:
//!
//! ```lua
//! local observed = {}
//! local function callee(value)
//!   return value
//! end
//! local function side_effect()
//!   observed[1] = <literal>
//!   return <literal>
//! end
//! local kept = callee(<literal>, side_effect())
//! return kept                          -- or: return kept + observed[1]
//! ```
//!
//! Every `<literal>` is one finite decimal number literal. The callee has
//! exactly one parameter and its body is exactly `return value`; the
//! side-effect function has no parameters, exactly one numeric-index write to
//! the captured table, and one literal return; the call has exactly two
//! arguments, whose first is a literal and whose second is the zero-argument
//! side-effect call. The terminal is either the kept local alone or the sum of
//! that local and the written table entry.
//!
//! Lua semantics this seal preserves: every argument expression is evaluated,
//! including the extra one the callee never reads; a callee with one parameter
//! reads only that parameter; and the table write reaches the same table the
//! caller holds. The seal therefore emits the extra argument as its own
//! evaluation before an exact one-argument `CallValue`, because the pinned
//! Core frame entry requires the runtime argument count to equal the
//! prototype's parameter count. That lowering is exact for this grammar
//! because the extra argument's value has no callee-visible effect: the
//! callee body reads only its parameter.
//!
//! The missing-argument shape, in this order and with no other top-level
//! statement, is:
//!
//! ```lua
//! local observed = {}
//! local function callee(value, second)
//!   return second
//! end
//! local kept = callee(<literal>)
//! return kept
//! ```
//!
//! The callee has exactly two parameters, its body is exactly `return second`,
//! and the call supplies exactly one literal argument. Lua binds the missing
//! parameter to nil, so the callee returns nil and the chunk result is nil.
//! The same pinned Core frame entry requires argc == the prototype's parameter
//! count, so the seal passes the missing parameter as the IR nil value: that
//! is exactly the binding Lua would perform, and the callee returns it
//! unchanged. `observed` stays in the grammar only so both shapes pin the same
//! leading table statement; it has no uses in this shape.
//!
//! The parenthesized-call shape, in this order and with no other top-level
//! statement, is:
//!
//! ```lua
//! local observed = {}
//! local function pair()
//!   return <literal>, <literal>
//! end
//! local first, second = (pair())
//! return first
//! ```
//!
//! The callee has no parameters and its body is exactly a two-value `return`
//! of finite decimal literals. Parentheses around a call force a multi-value
//! expression to exactly one value, so `first` binds the first result and
//! `second` binds nil. The frontend's representation of a Lua multi-value
//! result is a packed array with a matching `callable_return_arity` (see
//! `support::build_lua_return_expr` and `expr::build_lua_unpack_get_expr`),
//! so the emitter builds the callee body as a two-element
//! `ArrayNew`/`ArrayPush` chain and the parenthesized call site reads only
//! index 0. `second` is bound to the IR nil directly, which is exactly the
//! one-value adjustment plus nil filling Lua performs. The second result stays
//! present at index 1 of the packed array, so the seal never fakes a
//! single-value callee. `observed` is unused, as in the missing-argument
//! shape.
//!
//! The tail-forwarding shape, in this order and with no other top-level
//! statement, is:
//!
//! ```lua
//! local observed = {}
//! local function pair()
//!   return <literal>, <literal>
//! end
//! local function tail()
//!   return pair()
//! end
//! local first, second = tail()
//! return first + second
//! ```
//!
//! `pair` has no parameters and its body is exactly a two-value `return` of
//! finite decimal literals. `tail` has no parameters and its body is exactly a
//! tail-position zero-argument call of `pair`. Lua forwards every result of a
//! call in tail position, so `tail()` yields both of `pair`'s values and the
//! two-name assignment binds both of them. The frontend's representation of a
//! multi-value result is the same packed array the parenthesized shape uses:
//! `pair` builds the two-element `ArrayNew`/`ArrayPush` chain and `tail`'s
//! body is one local call of the captured `pair` slot, so the array crosses
//! the second frame unchanged and the call site reads index 0 for `first` and
//! index 1 for `second`. No unpacking instruction is invented, and the
//! terminal adds the two destinations, so 11 + 22 = 33 proves both values
//! arrived. `observed` is unused, as in the other shapes.

use super::*;
use ast::{Args, AssignTarget, BinOp, BinStep, Expr, Stmt, Suffix};
use resolve::BindingKind;

/// The two admitted terminal forms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Terminal {
    /// `return kept`: proves the callee read only its parameter.
    Kept,
    /// `return kept + observed[1]`: also reads back the side-effect write.
    KeptPlusObserved,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Witness {
    /// In source order: table initializer, callee declaration, side-effect
    /// declaration, the table write, the call expression, the kept local
    /// initializer, the chunk return, and the table read of the second
    /// terminal (the chunk return span when the first terminal is used).
    pub(in super::super) lines: [ast::Span; 8],
    /// `[first argument, write key, written value, callee result]` as bits.
    pub(in super::super) values: [u64; 4],
    pub(in super::super) terminal: Terminal,
    roles: [BindingId; 5],
    budget: Budget,
}

/// The missing-argument variant of the same witness: a two-parameter callee
/// invoked with one literal argument, so the callee's second parameter binds
/// to nil exactly as Lua does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct MissingArgument {
    /// In source order: table initializer, callee declaration, call
    /// expression, kept local initializer, chunk return.
    pub(in super::super) lines: [ast::Span; 5],
    /// The single argument literal, as bits.
    pub(in super::super) argument: u64,
    roles: [BindingId; 5],
    budget: Budget,
}

/// The parenthesized-call variant: a zero-parameter callee returns two
/// literals, and parentheses around the call truncate the result to one value
/// so the second destination binds nil. Both literals are pinned, because the
/// callee must still produce both results.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct ParenthesizedSingleValue {
    /// In source order: table initializer, callee declaration, parenthesized
    /// call expression, the two-name local initializer, chunk return.
    pub(in super::super) lines: [ast::Span; 5],
    /// `[first result, second result]` as bits.
    pub(in super::super) values: [u64; 2],
    roles: [BindingId; 4],
    budget: Budget,
}

/// The tail-forwarding variant: a zero-parameter `pair` returns two literals,
/// a zero-parameter `tail` returns `pair()` in tail position, which forwards
/// both values through the second frame, and the two-name assignment at the
/// call site binds both destinations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct TailCollect {
    /// In source order: table initializer, `pair` declaration, `tail`
    /// declaration, the `tail()` call expression, the two-name local
    /// initializer, chunk return.
    pub(in super::super) lines: [ast::Span; 6],
    /// `[first result, second result]` as bits.
    pub(in super::super) values: [u64; 2],
    roles: [BindingId; 5],
    budget: Budget,
}

fn declaration(unit: &Unit<'_>, name: &ast::Name, kind: BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span
            && binding.name == name.bytes
            && binding.kind == kind
            && !binding.const_binding
    })
}

fn used_in(unit: &Unit<'_>, span: ast::Span, binding: BindingId, function: u32) -> bool {
    unit.use_at(span)
        .is_some_and(|site| site.binding == Some(binding) && site.function_id == function)
}

fn local_table<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
) -> Option<(BindingId, &'a ast::Name, &'a Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if name.const_binding {
        return None;
    }
    let binding = declaration(unit, &name.name, BindingKind::Local)?;
    Some((binding, &name.name, value))
}

fn local_function<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
) -> Option<(BindingId, &'a ast::Name, &'a ast::FuncBody)> {
    let Stmt::LocalFunction {
        name,
        const_binding: false,
        func,
        ..
    } = stmt
    else {
        return None;
    };
    let binding = declaration(unit, name, BindingKind::Function)?;
    Some((binding, name, func))
}

fn direct_call(expr: &Expr) -> Option<(&ast::Name, &[Expr])> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((name, &list.exprs))
}

fn index_read(expr: &Expr) -> Option<(&ast::Name, &Expr)> {
    let Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let Expr::Name { name, .. } = base.as_ref() else {
        return None;
    };
    let [
        Suffix::Index {
            key, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((name, key))
}

fn derive(unit: &Unit<'_>, profile: &Profile) -> Option<Witness> {
    let [observed_stmt, callee_stmt, side_stmt, kept_stmt, ret_stmt] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };

    // `local observed = {}`.
    let (observed, observed_name, table) = local_table(unit, observed_stmt)?;
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }

    // `local function callee(value) return value end`.
    let (callee, callee_name, callee_body) = local_function(unit, callee_stmt)?;
    let [value_name] = callee_body.params.as_slice() else {
        return None;
    };
    if callee_body.vararg || callee_body.self_param {
        return None;
    }
    let [
        Stmt::Return {
            values: callee_values,
            ..
        },
    ] = callee_body.body.stmts.as_slice()
    else {
        return None;
    };
    let [
        Expr::Name {
            span: value_use_span,
            ..
        },
    ] = callee_values.exprs.as_slice()
    else {
        return None;
    };
    let value = declaration(unit, value_name, BindingKind::Param)?;
    let callee_child = unit.use_at(*value_use_span)?.function_id;

    // `local function side_effect() observed[1] = <literal> return <literal> end`.
    let (side_effect, side_name, side_body) = local_function(unit, side_stmt)?;
    if !side_body.params.is_empty() || side_body.vararg || side_body.self_param {
        return None;
    }
    let [
        write_stmt,
        Stmt::Return {
            values: side_values,
            ..
        },
    ] = side_body.body.stmts.as_slice()
    else {
        return None;
    };
    let Stmt::Assign {
        targets,
        values: write_values,
        ..
    } = write_stmt
    else {
        return None;
    };
    let (
        [
            AssignTarget::Index {
                table: write_table,
                key: write_key,
                nav: false,
                ..
            },
        ],
        [write_value],
    ) = (targets.as_slice(), write_values.exprs.as_slice())
    else {
        return None;
    };
    let Expr::Name { .. } = write_table.as_ref() else {
        return None;
    };
    let write_key = number_read::decimal_key(write_key)?;
    let written = number_read::decimal_key(write_value)?;
    let [side_return] = side_values.exprs.as_slice() else {
        return None;
    };
    let side_result = number_read::decimal_key(side_return)?;
    let side_child = unit.use_at(write_table.span())?.function_id;

    // `local kept = callee(<literal>, side_effect())`.
    let (kept, kept_name, keep_value) = local_table(unit, kept_stmt)?;
    let (callee_use, arguments) = direct_call(keep_value)?;
    let [first_argument, extra] = arguments else {
        return None;
    };
    let first = number_read::decimal_key(first_argument)?;
    let (side_use, extra_arguments) = direct_call(extra)?;
    if !extra_arguments.is_empty() {
        return None;
    }

    // The terminal form.
    let Stmt::Return {
        values: ret_values, ..
    } = ret_stmt
    else {
        return None;
    };
    let [ret_value] = ret_values.exprs.as_slice() else {
        return None;
    };
    let (terminal, kept_use, read_use, read_key_span) = match ret_value {
        Expr::Name { span, .. } => (Terminal::Kept, *span, *span, None),
        Expr::BinaryChain { base, steps, .. } => {
            let [
                BinStep {
                    op: BinOp::Add,
                    expr: read,
                },
            ] = steps.as_slice()
            else {
                return None;
            };
            let Expr::Name { span, .. } = base.as_ref() else {
                return None;
            };
            let (observed_use, key) = index_read(read)?;
            if number_read::decimal_key(key)? != write_key {
                return None;
            }
            (
                Terminal::KeptPlusObserved,
                *span,
                observed_use.span,
                Some(key.span()),
            )
        }
        _ => return None,
    };

    // Every declared name is a plain non-builtin spelling.
    for name in [observed_name, callee_name, side_name, kept_name, value_name] {
        let spelling = std::str::from_utf8(&name.bytes).ok()?;
        if profile.is_builtin_spelling(spelling) {
            return None;
        }
    }

    // Binding inventory and resolver evidence. Nothing beyond these five
    // declarations can select this seal.
    let roles = [observed, callee, value, side_effect, kept];
    if unit.resolution().bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(index, binding)| roles[..index].contains(binding))
    {
        return None;
    }
    let root = unit.resolution().bindings[observed].function_id;
    if root != 0
        || callee_child == root
        || side_child == root
        || unit.resolution().bindings[value].function_id != callee_child
        || [callee, side_effect, kept]
            .into_iter()
            .any(|binding| unit.resolution().bindings[binding].function_id != root)
        || !used_in(unit, *value_use_span, value, callee_child)
        || !used_in(unit, write_table.span(), observed, side_child)
        || !used_in(unit, callee_use.span, callee, root)
        || !used_in(unit, side_use.span, side_effect, root)
        || !used_in(unit, kept_use, kept, root)
        || (terminal == Terminal::KeptPlusObserved && !used_in(unit, read_use, observed, root))
    {
        return None;
    }
    let expected_uses = 5 + usize::from(terminal == Terminal::KeptPlusObserved);
    if unit.resolution().uses.len() != expected_uses {
        return None;
    }

    let mut ast_shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let ast_nodes = u32::try_from(counted_nodes(&ast_shape)).unwrap_or(u32::MAX);
    let host_calls = 2 + u32::from(terminal == Terminal::KeptPlusObserved);
    Some(Witness {
        lines: [
            table.span(),
            stmt_span(callee_stmt),
            stmt_span(side_stmt),
            stmt_span(write_stmt),
            keep_value.span(),
            stmt_span(kept_stmt),
            stmt_span(ret_stmt),
            read_key_span.unwrap_or_else(|| stmt_span(ret_stmt)),
        ],
        values: [
            first.to_bits(),
            write_key.to_bits(),
            written.to_bits(),
            side_result.to_bits(),
        ],
        terminal,
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            blocks: 3,
            bindings: 5,
            call_sites: 2,
            host_calls,
            ast_nodes,
            // The plan form is the sealed grammar itself; it has one node per
            // counted source node, so both counters stay equal.
            plan_nodes: ast_nodes,
            // One static plan entry per emitted IR statement: seven root
            // statements plus the one side-effect body write.
            instructions: 8,
            // Six root locals, one callee parameter, one capture and one
            // side-effect discard slot.
            locals: 9,
        },
    })
}

/// The missing-argument grammar. The callee has exactly two parameters and
/// its body is exactly `return second`; the call supplies exactly one finite
/// decimal literal; the chunk returns the kept local alone.
fn derive_missing(unit: &Unit<'_>, profile: &Profile) -> Option<MissingArgument> {
    let [observed_stmt, callee_stmt, kept_stmt, ret_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };

    // `local observed = {}`.
    let (observed, observed_name, table) = local_table(unit, observed_stmt)?;
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }

    // `local function callee(value, second) return second end`.
    let (callee, callee_name, callee_body) = local_function(unit, callee_stmt)?;
    let [value_name, second_name] = callee_body.params.as_slice() else {
        return None;
    };
    if callee_body.vararg || callee_body.self_param {
        return None;
    }
    let [
        Stmt::Return {
            values: callee_values,
            ..
        },
    ] = callee_body.body.stmts.as_slice()
    else {
        return None;
    };
    let [
        Expr::Name {
            span: second_use_span,
            ..
        },
    ] = callee_values.exprs.as_slice()
    else {
        return None;
    };
    let value = declaration(unit, value_name, BindingKind::Param)?;
    let second = declaration(unit, second_name, BindingKind::Param)?;
    let callee_child = unit.use_at(*second_use_span)?.function_id;

    // `local kept = callee(<literal>)`: exactly one literal argument.
    let (kept, kept_name, keep_value) = local_table(unit, kept_stmt)?;
    let (callee_use, arguments) = direct_call(keep_value)?;
    let [argument] = arguments else {
        return None;
    };
    let argument = number_read::decimal_key(argument)?;

    // `return kept`.
    let Stmt::Return {
        values: ret_values, ..
    } = ret_stmt
    else {
        return None;
    };
    let [Expr::Name { span: kept_use, .. }] = ret_values.exprs.as_slice() else {
        return None;
    };

    // Every declared name is a plain non-builtin spelling.
    for name in [
        observed_name,
        callee_name,
        kept_name,
        value_name,
        second_name,
    ] {
        let spelling = std::str::from_utf8(&name.bytes).ok()?;
        if profile.is_builtin_spelling(spelling) {
            return None;
        }
    }

    // Binding inventory and resolver evidence. Nothing beyond these five
    // declarations can select this seal; `observed` and `value` must have no
    // uses, which the total use count enforces.
    let roles = [observed, callee, value, second, kept];
    if unit.resolution().bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(index, binding)| roles[..index].contains(binding))
    {
        return None;
    }
    let root = unit.resolution().bindings[observed].function_id;
    if root != 0
        || callee_child == root
        || unit.resolution().bindings[value].function_id != callee_child
        || unit.resolution().bindings[second].function_id != callee_child
        || [callee, kept]
            .into_iter()
            .any(|binding| unit.resolution().bindings[binding].function_id != root)
        || !used_in(unit, *second_use_span, second, callee_child)
        || !used_in(unit, callee_use.span, callee, root)
        || !used_in(unit, *kept_use, kept, root)
    {
        return None;
    }
    // Exactly the callee read in the call, the second parameter read in the
    // body, and the kept local read in the terminal.
    if unit.resolution().uses.len() != 3 {
        return None;
    }

    let mut ast_shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let ast_nodes = u32::try_from(counted_nodes(&ast_shape)).unwrap_or(u32::MAX);
    Some(MissingArgument {
        lines: [
            table.span(),
            stmt_span(callee_stmt),
            keep_value.span(),
            stmt_span(kept_stmt),
            stmt_span(ret_stmt),
        ],
        argument: argument.to_bits(),
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root block plus the callee frame.
            blocks: 2,
            bindings: 5,
            // One Lua call site: the callee call.
            call_sites: 1,
            // One host call: the leading empty table.
            host_calls: 1,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One static plan entry per emitted IR statement: the empty table,
            // the callee closure, the argument literal, the kept call and the
            // terminal return.
            instructions: 5,
            // Six locals: the five declarations plus the parameter the caller
            // never passes, which receives the nil argument.
            locals: 6,
        },
    })
}

/// One `local <first>, <second> = <value>` statement: exactly two
/// non-const bindings and one initializer.
fn two_local<'a>(
    unit: &Unit<'_>,
    stmt: &'a Stmt,
) -> Option<(BindingId, &'a ast::Name, BindingId, &'a ast::Name, &'a Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([first, second], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    if first.const_binding || second.const_binding {
        return None;
    }
    let first_id = declaration(unit, &first.name, BindingKind::Local)?;
    let second_id = declaration(unit, &second.name, BindingKind::Local)?;
    Some((first_id, &first.name, second_id, &second.name, value))
}

/// The parenthesized-call grammar. The callee has no parameters and returns
/// exactly two finite decimal literals; the call is wrapped in one `Paren` and
/// supplies no arguments; the local statement declares exactly two bindings,
/// and the chunk returns the first one alone.
fn derive_parenthesized(unit: &Unit<'_>, profile: &Profile) -> Option<ParenthesizedSingleValue> {
    let [observed_stmt, callee_stmt, kept_stmt, ret_stmt] = unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };

    // `local observed = {}`.
    let (observed, observed_name, table) = local_table(unit, observed_stmt)?;
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }

    // `local function pair() return <literal>, <literal> end`.
    let (callee, callee_name, callee_body) = local_function(unit, callee_stmt)?;
    if !callee_body.params.is_empty() || callee_body.vararg || callee_body.self_param {
        return None;
    }
    let [
        Stmt::Return {
            values: callee_values,
            ..
        },
    ] = callee_body.body.stmts.as_slice()
    else {
        return None;
    };
    let [first_result, second_result] = callee_values.exprs.as_slice() else {
        return None;
    };
    let first_value = number_read::decimal_key(first_result)?;
    let second_value = number_read::decimal_key(second_result)?;

    // `local first, second = (pair())`: one parenthesized zero-argument call.
    let (first, first_name, second, second_name, keep_value) = two_local(unit, kept_stmt)?;
    let Expr::Paren { inner, .. } = keep_value else {
        return None;
    };
    let (callee_use, arguments) = direct_call(inner)?;
    if !arguments.is_empty() {
        return None;
    }

    // `return first`.
    let Stmt::Return {
        values: ret_values, ..
    } = ret_stmt
    else {
        return None;
    };
    let [
        Expr::Name {
            span: first_use, ..
        },
    ] = ret_values.exprs.as_slice()
    else {
        return None;
    };

    // Every declared name is a plain non-builtin spelling.
    for name in [observed_name, callee_name, first_name, second_name] {
        let spelling = std::str::from_utf8(&name.bytes).ok()?;
        if profile.is_builtin_spelling(spelling) {
            return None;
        }
    }

    // Binding inventory and resolver evidence. Nothing beyond these four
    // declarations can select this seal; `observed` and `second` must have no
    // uses, which the total use count enforces.
    let roles = [observed, callee, first, second];
    if unit.resolution().bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(index, binding)| roles[..index].contains(binding))
    {
        return None;
    }
    let root = unit.resolution().bindings[observed].function_id;
    if root != 0
        || [callee, first, second]
            .into_iter()
            .any(|binding| unit.resolution().bindings[binding].function_id != root)
        || !used_in(unit, callee_use.span, callee, root)
        || !used_in(unit, *first_use, first, root)
    {
        return None;
    }
    // Exactly the callee read in the call and the first binding read in the
    // terminal.
    if unit.resolution().uses.len() != 2 {
        return None;
    }

    let mut ast_shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let ast_nodes = u32::try_from(counted_nodes(&ast_shape)).unwrap_or(u32::MAX);
    Some(ParenthesizedSingleValue {
        lines: [
            table.span(),
            stmt_span(callee_stmt),
            keep_value.span(),
            stmt_span(kept_stmt),
            stmt_span(ret_stmt),
        ],
        values: [first_value.to_bits(), second_value.to_bits()],
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root block plus the callee frame.
            blocks: 2,
            bindings: 4,
            // One Lua call site: the parenthesized callee call.
            call_sites: 1,
            // One host call: the leading empty table.
            host_calls: 1,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One static plan entry per emitted IR statement: the empty table,
            // the callee closure, the packed call result, the first-value read,
            // the nil second binding and the terminal return.
            instructions: 6,
            // Five locals: the four declarations plus the packed call result.
            locals: 5,
        },
    })
}

/// The tail-forwarding grammar. `pair` has no parameters and returns exactly
/// two finite decimal literals; `tail` has no parameters and its body is
/// exactly a zero-argument tail-position call of `pair`; the local statement
/// declares exactly two bindings initialized by a zero-argument call of
/// `tail`; the chunk returns the sum of the two bindings.
fn derive_tail_collect(unit: &Unit<'_>, profile: &Profile) -> Option<TailCollect> {
    let [observed_stmt, pair_stmt, tail_stmt, kept_stmt, ret_stmt] =
        unit.chunk().body.stmts.as_slice()
    else {
        return None;
    };

    // `local observed = {}`.
    let (observed, observed_name, table) = local_table(unit, observed_stmt)?;
    let Expr::Table { fields, .. } = table else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }

    // `local function pair() return <literal>, <literal> end`.
    let (pair, pair_name, pair_body) = local_function(unit, pair_stmt)?;
    if !pair_body.params.is_empty() || pair_body.vararg || pair_body.self_param {
        return None;
    }
    let [
        Stmt::Return {
            values: pair_values,
            ..
        },
    ] = pair_body.body.stmts.as_slice()
    else {
        return None;
    };
    let [pair_first, pair_second] = pair_values.exprs.as_slice() else {
        return None;
    };
    let first_value = number_read::decimal_key(pair_first)?;
    let second_value = number_read::decimal_key(pair_second)?;

    // `local function tail() return pair() end`: exactly a zero-argument
    // tail-position call of the sibling function.
    let (tail, tail_name, tail_body) = local_function(unit, tail_stmt)?;
    if !tail_body.params.is_empty() || tail_body.vararg || tail_body.self_param {
        return None;
    }
    let [
        Stmt::Return {
            values: tail_values,
            ..
        },
    ] = tail_body.body.stmts.as_slice()
    else {
        return None;
    };
    let [tail_value] = tail_values.exprs.as_slice() else {
        return None;
    };
    let (pair_use, pair_arguments) = direct_call(tail_value)?;
    if !pair_arguments.is_empty() {
        return None;
    }

    // `local first, second = tail()`: one plain zero-argument call.
    let (first, first_name, second, second_name, keep_value) = two_local(unit, kept_stmt)?;
    let (tail_use, arguments) = direct_call(keep_value)?;
    if !arguments.is_empty() {
        return None;
    }

    // `return first + second`: both destinations feed the terminal.
    let Stmt::Return {
        values: ret_values, ..
    } = ret_stmt
    else {
        return None;
    };
    let [ret_value] = ret_values.exprs.as_slice() else {
        return None;
    };
    let Expr::BinaryChain { base, steps, .. } = ret_value else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::Add,
            expr: second_read,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let Expr::Name {
        span: first_use, ..
    } = base.as_ref()
    else {
        return None;
    };
    let Expr::Name {
        span: second_use, ..
    } = second_read
    else {
        return None;
    };

    // Every declared name is a plain non-builtin spelling.
    for name in [observed_name, pair_name, tail_name, first_name, second_name] {
        let spelling = std::str::from_utf8(&name.bytes).ok()?;
        if profile.is_builtin_spelling(spelling) {
            return None;
        }
    }

    // Binding inventory and resolver evidence. Nothing beyond these five
    // declarations can select this seal; `observed` must have no uses, which
    // the total use count enforces.
    let roles = [observed, pair, tail, first, second];
    if unit.resolution().bindings.len() != roles.len()
        || roles
            .iter()
            .enumerate()
            .any(|(index, binding)| roles[..index].contains(binding))
    {
        return None;
    }
    let root = unit.resolution().bindings[observed].function_id;
    let tail_child = unit.use_at(pair_use.span)?.function_id;
    if root != 0
        || tail_child == root
        || [pair, tail, first, second]
            .into_iter()
            .any(|binding| unit.resolution().bindings[binding].function_id != root)
        || !used_in(unit, pair_use.span, pair, tail_child)
        || !used_in(unit, tail_use.span, tail, root)
        || !used_in(unit, *first_use, first, root)
        || !used_in(unit, *second_use, second, root)
    {
        return None;
    }
    // Exactly the `pair` read inside `tail`, the `tail` read in the local
    // initializer, and the two destination reads in the terminal.
    if unit.resolution().uses.len() != 4 {
        return None;
    }

    let mut ast_shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let ast_nodes = u32::try_from(counted_nodes(&ast_shape)).unwrap_or(u32::MAX);
    Some(TailCollect {
        lines: [
            table.span(),
            stmt_span(pair_stmt),
            stmt_span(tail_stmt),
            keep_value.span(),
            stmt_span(kept_stmt),
            stmt_span(ret_stmt),
        ],
        values: [first_value.to_bits(), second_value.to_bits()],
        roles,
        budget: Budget {
            source_bytes: unit.source_len(),
            // The root block plus the `pair` and `tail` frames.
            blocks: 3,
            bindings: 5,
            // Two Lua call sites: the captured `pair` call in `tail` and the
            // `tail` call at the assignment.
            call_sites: 2,
            // One host call: the leading empty table.
            host_calls: 1,
            ast_nodes,
            plan_nodes: ast_nodes,
            // One static plan entry per emitted IR statement: the empty table,
            // the two closures, the packed call result, the two destination
            // reads and the terminal sum.
            instructions: 7,
            // Six root locals: the five declarations plus the packed call
            // result, and one capture slot in the `tail` frame.
            locals: 7,
        },
    })
}

pub(super) fn has_shape(unit: &Unit<'_>, profile: &Profile) -> bool {
    derive(unit, profile).is_some()
}

pub(super) fn has_parenthesized_shape(unit: &Unit<'_>, profile: &Profile) -> bool {
    derive_parenthesized(unit, profile).is_some()
}

pub(super) fn has_tail_collect_shape(unit: &Unit<'_>, profile: &Profile) -> bool {
    derive_tail_collect(unit, profile).is_some()
}

pub(super) fn has_missing_shape(unit: &Unit<'_>, profile: &Profile) -> bool {
    derive_missing(unit, profile).is_some()
}

fn refusal(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "one dynamic call with an evaluated extra argument".into(),
            plan_shape: "different statement, binding or exact call".into(),
        },
    )
}

fn refusal_missing(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "one two-parameter callee called with one literal argument".into(),
            plan_shape: "different statement, binding or exact call".into(),
        },
    )
}

fn refusal_parenthesized(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "one parenthesized zero-argument call of a two-result callee".into(),
            plan_shape: "different statement, binding or exact call".into(),
        },
    )
}

fn refusal_tail_collect(unit: &Unit<'_>, phase: Phase) -> PlanError {
    error(
        unit,
        phase,
        unit.chunk().body.span,
        PlanErrorKind::ShapeMismatch {
            ast_shape: "one tail call forwarding a two-result callee to a two-name assignment"
                .into(),
            plan_shape: "different statement, binding or exact call".into(),
        },
    )
}

fn planned_calls(
    unit: &Unit<'_>,
    planned: Vec<(CompilerOp, ast::Span)>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned
        .into_iter()
        .enumerate()
        .map(|(id, (op, span))| {
            let spec = profile.compiler_op(op).ok_or_else(|| {
                error(
                    unit,
                    phase,
                    span,
                    PlanErrorKind::MissingCatalogEntry {
                        name: op.name().into(),
                    },
                )
            })?;
            let position = diagnostic_position(unit, span);
            let target = match_target_spec(catalog, spec, spec.name, span, position, phase)?;
            Ok(HostCallPlan {
                id: id as HostCallId,
                span,
                line: position.line,
                column: position.column,
                origin: HostOrigin::Compiler(op),
                target,
            })
        })
        .collect()
}

fn calls(
    unit: &Unit<'_>,
    witness: &Witness,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    let mut planned = vec![
        (CompilerOp::NewTable, witness.lines[0]),
        (CompilerOp::SetEdge, witness.lines[3]),
    ];
    if witness.terminal == Terminal::KeptPlusObserved {
        planned.push((CompilerOp::ReadNumber, witness.lines[7]));
    }
    planned_calls(unit, planned, catalog, profile, phase)
}

fn calls_missing(
    unit: &Unit<'_>,
    witness: &MissingArgument,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned_calls(
        unit,
        vec![(CompilerOp::NewTable, witness.lines[0])],
        catalog,
        profile,
        phase,
    )
}

fn calls_parenthesized(
    unit: &Unit<'_>,
    witness: &ParenthesizedSingleValue,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned_calls(
        unit,
        vec![(CompilerOp::NewTable, witness.lines[0])],
        catalog,
        profile,
        phase,
    )
}

fn calls_tail_collect(
    unit: &Unit<'_>,
    witness: &TailCollect,
    catalog: &HostApiCatalog,
    profile: &Profile,
    phase: Phase,
) -> Result<Vec<HostCallPlan>, PlanError> {
    planned_calls(
        unit,
        vec![(CompilerOp::NewTable, witness.lines[0])],
        catalog,
        profile,
        phase,
    )
}

impl Witness {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let expected = derive(unit, profile).ok_or_else(|| refusal(unit, Phase::Validate))?;
        let expected_calls = calls(unit, &expected, catalog, profile, Phase::Validate)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal(unit, Phase::Validate));
        }
        for call in expected_calls {
            let op = match call.origin {
                HostOrigin::Compiler(op) => op,
                _ => return Err(refusal(unit, Phase::Validate)),
            };
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &[])
    }
}

impl MissingArgument {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let expected =
            derive_missing(unit, profile).ok_or_else(|| refusal_missing(unit, Phase::Validate))?;
        let expected_calls = calls_missing(unit, &expected, catalog, profile, Phase::Validate)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal_missing(unit, Phase::Validate));
        }
        for call in expected_calls {
            let op = match call.origin {
                HostOrigin::Compiler(op) => op,
                _ => return Err(refusal_missing(unit, Phase::Validate)),
            };
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &[])
    }
}

impl ParenthesizedSingleValue {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let expected = derive_parenthesized(unit, profile)
            .ok_or_else(|| refusal_parenthesized(unit, Phase::Validate))?;
        let expected_calls =
            calls_parenthesized(unit, &expected, catalog, profile, Phase::Validate)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal_parenthesized(unit, Phase::Validate));
        }
        for call in expected_calls {
            let op = match call.origin {
                HostOrigin::Compiler(op) => op,
                _ => return Err(refusal_parenthesized(unit, Phase::Validate)),
            };
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &[])
    }
}

impl TailCollect {
    pub(super) fn validate(
        &self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        draft: &PlanDraft<'_>,
        next: &mut usize,
    ) -> Result<(), PlanError> {
        let expected = derive_tail_collect(unit, profile)
            .ok_or_else(|| refusal_tail_collect(unit, Phase::Validate))?;
        let expected_calls =
            calls_tail_collect(unit, &expected, catalog, profile, Phase::Validate)?;
        if *self != expected
            || draft.calls != expected_calls
            || draft.budget != expected.budget
            || !draft.chunk.stmts.is_empty()
            || !draft.bindings.is_empty()
            || !draft.sites.is_empty()
        {
            return Err(refusal_tail_collect(unit, Phase::Validate));
        }
        for call in expected_calls {
            let op = match call.origin {
                HostOrigin::Compiler(op) => op,
                _ => return Err(refusal_tail_collect(unit, Phase::Validate)),
            };
            mark_call(
                unit,
                draft,
                next,
                call.id,
                HostOrigin::Compiler(op),
                call.span,
            )?;
        }
        validate_imports_with(unit, catalog, profile, draft, &[])
    }
}

pub(super) fn seal(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let witness = derive(unit, profile).ok_or_else(|| refusal(unit, Phase::Plan))?;
    let planned_calls = calls(unit, &witness, catalog, profile, Phase::Plan)?;
    let mut planner = Planner::new(unit, catalog, profile, 0);
    planner.budget = witness.budget;
    planner.calls = planned_calls;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::DynamicCall(Box::new(witness));
    check_caps(unit, &draft)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        #[cfg(test)]
        bindings: draft.bindings,
        chunk: draft.chunk,
        sites: draft.sites,
        calls: draft.calls,
        positions: draft.positions,
        budget: draft.budget,
        callable: Some(callable),
        _seal: Seal,
    })
}

pub(super) fn seal_missing(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let witness =
        derive_missing(unit, profile).ok_or_else(|| refusal_missing(unit, Phase::Plan))?;
    let planned_calls = calls_missing(unit, &witness, catalog, profile, Phase::Plan)?;
    let mut planner = Planner::new(unit, catalog, profile, 0);
    planner.budget = witness.budget;
    planner.calls = planned_calls;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::DynamicCallMissingArgument(Box::new(witness));
    check_caps(unit, &draft)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        #[cfg(test)]
        bindings: draft.bindings,
        chunk: draft.chunk,
        sites: draft.sites,
        calls: draft.calls,
        positions: draft.positions,
        budget: draft.budget,
        callable: Some(callable),
        _seal: Seal,
    })
}

pub(super) fn seal_parenthesized(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let witness = derive_parenthesized(unit, profile)
        .ok_or_else(|| refusal_parenthesized(unit, Phase::Plan))?;
    let planned_calls = calls_parenthesized(unit, &witness, catalog, profile, Phase::Plan)?;
    let mut planner = Planner::new(unit, catalog, profile, 0);
    planner.budget = witness.budget;
    planner.calls = planned_calls;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::DynamicCallParenthesized(Box::new(witness));
    check_caps(unit, &draft)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        #[cfg(test)]
        bindings: draft.bindings,
        chunk: draft.chunk,
        sites: draft.sites,
        calls: draft.calls,
        positions: draft.positions,
        budget: draft.budget,
        callable: Some(callable),
        _seal: Seal,
    })
}

pub(super) fn seal_tail_collect(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlannedUnit, PlanError> {
    let witness = derive_tail_collect(unit, profile)
        .ok_or_else(|| refusal_tail_collect(unit, Phase::Plan))?;
    let planned_calls = calls_tail_collect(unit, &witness, catalog, profile, Phase::Plan)?;
    let mut planner = Planner::new(unit, catalog, profile, 0);
    planner.budget = witness.budget;
    planner.calls = planned_calls;
    let draft = planner.into_draft(BlockPlan {
        span: unit.chunk().body.span,
        stmts: vec![],
    });
    let callable = CallablePlan::DynamicCallTailCollect(Box::new(witness));
    check_caps(unit, &draft)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, Some(&callable))?;
    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        #[cfg(test)]
        bindings: draft.bindings,
        chunk: draft.chunk,
        sites: draft.sites,
        calls: draft.calls,
        positions: draft.positions,
        budget: draft.budget,
        callable: Some(callable),
        _seal: Seal,
    })
}
