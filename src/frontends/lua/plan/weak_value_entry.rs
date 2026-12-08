//! Source seal for weak-value table entry cleanup with a strong-owner control.
//!
//! Two terminal variants are admitted, and each one is bound to its own chunk
//! shape. The original witness:
//!
//! ```lua
//! local weak = {}
//! local mode = {}
//! local strong = {}
//! mode.__mode = "v"
//! setmetatable(weak, mode)
//! do
//!     local orphan = {}
//!     orphan.self = orphan
//!     weak[1] = orphan
//!     local held = {}
//!     held.self = held
//!     strong[1] = held
//! end
//! collectgarbage("collect")
//! return rawget(weak, 1) == nil and rawget(strong, 1) ~= nil and 1 or 0
//! ```
//!
//! and the refill witness, which appends a second `do` block that re-uses the
//! numeric key `1` cleared by the collection and then reads both keys back:
//!
//! ```lua
//! local weak = {}
//! local mode = {}
//! local strong = {}
//! mode.__mode = "v"
//! setmetatable(weak, mode)
//! do
//!     local orphan = {}
//!     orphan.self = orphan
//!     weak[1] = orphan
//!     local held = {}
//!     held.self = held
//!     strong[1] = held
//! end
//! collectgarbage("collect")
//! do
//!     local fresh = {}
//!     fresh.self = fresh
//!     weak[1] = fresh
//! end
//! return rawget(weak, 1) ~= nil and rawget(strong, 1) ~= nil and 2 or 1
//! ```
//!
//! and the recollect witness, which inserts a second `collectgarbage("collect")`
//! between the refill block and the terminal return. The refilled value is
//! collected again because `fresh` has already left its lexical scope:
//!
//! ```lua
//! local weak = {}
//! local mode = {}
//! local strong = {}
//! mode.__mode = "v"
//! setmetatable(weak, mode)
//! do
//!     local orphan = {}
//!     orphan.self = orphan
//!     weak[1] = orphan
//!     local held = {}
//!     held.self = held
//!     strong[1] = held
//! end
//! collectgarbage("collect")
//! do
//!     local fresh = {}
//!     fresh.self = fresh
//!     weak[1] = fresh
//! end
//! collectgarbage("collect")
//! return rawget(weak, 1) ~= nil and rawget(strong, 1) ~= nil and 2 or 1
//! ```
//!
//! and the refill-twice witness, which repeats the recollect shape's second
//! collection and then writes a second new carrier under the re-cleared key:
//!
//! ```lua
//! local weak = {}
//! local mode = {}
//! local strong = {}
//! mode.__mode = "v"
//! setmetatable(weak, mode)
//! do
//!     local orphan = {}
//!     orphan.self = orphan
//!     weak[1] = orphan
//!     local held = {}
//!     held.self = held
//!     strong[1] = held
//! end
//! collectgarbage("collect")
//! do
//!     local first = {}
//!     first.self = first
//!     weak[1] = first
//! end
//! collectgarbage("collect")
//! do
//!     local second = {}
//!     second.self = second
//!     weak[1] = second
//! end
//! return rawget(weak, 1) ~= nil and rawget(strong, 1) ~= nil and 3 or 1
//! ```
//!
//! The four variants are mutually exclusive: the eight-statement shape must
//! carry `Eq(weak, nil) and Ne(strong, nil) and 1 or 0`; the nine-statement
//! refill shape and the ten-statement recollect shape both carry
//! `Ne(weak, nil) and Ne(strong, nil) and 2 or 1`; the eleven-statement
//! refill-twice shape carries `Ne(weak, nil) and Ne(strong, nil) and 3 or 1`.
//! Every cross pairing (`Eq/Eq`, `Ne/Eq`) and every other literal pair is
//! refused, so a widened polarity arm never lets one shape swallow another
//! shape's true literal.
//!
//! Consistent variable renaming and equivalent quotes/whitespace are admitted;
//! alternate operator spellings (`!=`, `&&`, `||`), extra statements, extra
//! parentheses, other `__mode` strings, or different return shapes fall back to
//! the parent's ordinary refusal path.
//!
//! Both `Plan` and `Validate` independently re-derive the closed prefix and
//! re-lex the five operator gaps (`~=`, `and`, `~=`, `and`, `or`) from the
//! original `Unit`. The two read checks reuse the existing compiler-private
//! `lua_internal::read_pending_table` host operation and `pending_table_catalog`
//! without adding any host ABI item. Both refill statements plan through the
//! ordinary `SetEdge` assignment path, so the second write needs no plan
//! variant, host operation or heap branch of its own; it hits the same keyed
//! record the second collection turned into a cursor gap.

use super::pending_table_argument;
use super::*;
use ast::{Args, AssignTarget, BinOp, BinStep, Expr, LocalName, NumberKind, Span, Stmt, Suffix};
use lexer::Tok;
use resolve::BindingKind;

pub(super) const POSITION: &str = "weak-value entry check requires a terminal return";
const SHAPE_ERR: &str = "weak-value entry check witness mismatch";
/// Exact host name of the ordinary table-write leaf the refill statement uses.
const SET_EDGE_HOST: &str = "lua_internal::set_edge";

/// One staged `rawget(owner, 1) == nil` / `~= nil` read-and-compare operand.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadCheck {
    pub cmp_span: Span,
    pub call_span: Span,
    pub callee_span: Span,
    pub owner_span: Span,
    pub owner: BindingId,
    pub key_span: Span,
    pub key: f64,
    pub nil_span: Span,
    pub expect_nil: bool,
    pub call: HostCallId,
}

/// Sealed terminal check for weak-value entry cleanup and strong-owner control.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub span: Span,
    pub and_span: Span,
    pub weak: ReadCheck,
    pub strong: ReadCheck,
    pub true_span: Span,
    pub true_value: f64,
    pub false_span: Span,
    pub false_value: f64,
    /// Exact lexical spans of the five operators: `[==, and, ~=, and, or]`.
    pub operator_spans: [Span; 5],
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ReadSyntax<'a> {
    cmp_span: Span,
    call_span: Span,
    callee: &'a ast::Name,
    owner_span: Span,
    key_span: Span,
    key: f64,
    nil_span: Span,
    expect_nil: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Syntax<'a> {
    span: Span,
    and_span: Span,
    weak: ReadSyntax<'a>,
    strong: ReadSyntax<'a>,
    true_span: Span,
    true_value: f64,
    false_span: Span,
    false_value: f64,
}

#[derive(Clone, Copy, Debug)]
struct Witness<'a> {
    shape: Shape,
    weak: BindingId,
    mode: BindingId,
    strong: BindingId,
    orphan: BindingId,
    held: BindingId,
    weak_decl_stmt: Span,
    mode_decl_stmt: Span,
    strong_decl_stmt: Span,
    mode_write_stmt: Span,
    setmeta_stmt: Span,
    do_stmt: Span,
    orphan_decl_stmt: Span,
    orphan_self_stmt: Span,
    weak_write_stmt: Span,
    held_decl_stmt: Span,
    held_self_stmt: Span,
    strong_write_stmt: Span,
    collect_stmt: Span,
    /// The second real collection of the recollect and refill-twice shapes, at
    /// statement index 8.
    second_collect_stmt: Option<Span>,
    refill: Option<Refill>,
    /// The second refill block of the refill-twice shape, at statement index 9.
    second_refill: Option<Refill>,
    return_stmt: Span,
    syntax: Syntax<'a>,
    operator_spans: [Span; 5],
}

/// The admitted chunk shapes. Each one carries exactly one terminal variant,
/// and the pairing is re-derived in both phases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `8` top-level statements, `5` bindings, terminal `V0`.
    Entry,
    /// `9` top-level statements, `6` bindings, terminal `V1`: the second `do`
    /// block re-uses the collected key `1` and writes a new live carrier.
    Refill,
    /// `10` top-level statements, `6` bindings, terminal `V1`: the refill
    /// block is followed by a second real collection that clears the key again
    /// because `fresh` has left its lexical scope.
    Recollect,
    /// `11` top-level statements, `7` bindings, terminal `V2`: the second
    /// collection clears the first refill, and a second refill block re-uses
    /// the same key `1` with its own live carrier.
    RefillTwice,
}

/// The second `do` block of the refill shape: `local fresh = {}`,
/// `fresh.self = fresh`, `weak[1] = fresh`.
#[derive(Clone, Copy, Debug)]
struct Refill {
    do_stmt: Span,
    fresh_decl_stmt: Span,
    fresh_self_stmt: Span,
    fresh_write_stmt: Span,
    fresh: BindingId,
}

/// Structural AST match for the closed terminal return expression.
/// Used by both `ast_expr_shape` and `derive` so AST/plan shape ledgers stay 1:1.
pub(super) fn syntax(expr: &Expr) -> Option<Syntax<'_>> {
    let Expr::BinaryChain { span, base, steps } = expr else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::Or,
            expr: false_expr,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let Expr::BinaryChain {
        span: and_span,
        base: left_cmp,
        steps: and_steps,
    } = base.as_ref()
    else {
        return None;
    };
    let [
        BinStep {
            op: BinOp::And,
            expr: right_cmp,
        },
        BinStep {
            op: BinOp::And,
            expr: true_expr,
        },
    ] = and_steps.as_slice()
    else {
        return None;
    };
    let weak = read_cmp_syntax(left_cmp)?;
    let strong = read_cmp_syntax(right_cmp)?;
    // Each terminal variant is pinned to its own polarity pair *and* its own
    // literal pair. `Eq/Eq`, `Ne/Eq`, and any other number pair are not
    // admitted: `1 or 0` belongs to the eight-statement witness only,
    // `2 or 1` to the nine- and ten-statement ones, and `3 or 1` to the
    // eleven-statement one.
    let (true_span, true_value, false_span, false_value) =
        match (weak.expect_nil, strong.expect_nil) {
            (true, false) => {
                let (true_span, true_value) = exact_int_literal(true_expr, "1", 1.0)?;
                let (false_span, false_value) = exact_int_literal(false_expr, "0", 0.0)?;
                (true_span, true_value, false_span, false_value)
            }
            (false, false) => {
                // The shared `Ne/Ne` polarity pair is told apart by its true
                // literal. `syntax` recognises both spellings because it also
                // feeds the AST shape ledger; `derive` re-pins each literal to
                // its own statement count, so recognition here never admits a
                // pair the shape table does not carry.
                let pair = |raw_true: &str, true_expected: f64| {
                    let (true_span, true_value) =
                        exact_int_literal(true_expr, raw_true, true_expected)?;
                    let (false_span, false_value) = exact_int_literal(false_expr, "1", 1.0)?;
                    Some((true_span, true_value, false_span, false_value))
                };
                pair("2", 2.0).or_else(|| pair("3", 3.0))?
            }
            _ => return None,
        };
    Some(Syntax {
        span: *span,
        and_span: *and_span,
        weak,
        strong,
        true_span,
        true_value,
        false_span,
        false_value,
    })
}

fn read_cmp_syntax(expr: &Expr) -> Option<ReadSyntax<'_>> {
    let Expr::BinaryChain {
        span: cmp_span,
        base,
        steps,
    } = expr
    else {
        return None;
    };
    let [
        BinStep {
            op,
            expr: Expr::Nil { span: nil_span },
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let expect_nil = match op {
        BinOp::Eq => true,
        BinOp::Ne => false,
        _ => return None,
    };
    let Expr::SuffixChain {
        span: call_span,
        base: callee_expr,
        steps: call_steps,
    } = base.as_ref()
    else {
        return None;
    };
    let Expr::Name { name: callee, .. } = callee_expr.as_ref() else {
        return None;
    };
    if callee.bytes != b"rawget" {
        return None;
    }
    let [
        Suffix::Call {
            args: Args::List(list),
            nav: false,
            ..
        },
    ] = call_steps.as_slice()
    else {
        return None;
    };
    let [
        Expr::Name {
            span: owner_span, ..
        },
        key_expr,
    ] = list.exprs.as_slice()
    else {
        return None;
    };
    let (key_span, key) = exact_int_literal(key_expr, "1", 1.0)?;
    Some(ReadSyntax {
        cmp_span: *cmp_span,
        call_span: *call_span,
        callee,
        owner_span: *owner_span,
        key_span,
        key,
        nil_span: *nil_span,
        expect_nil,
    })
}

fn exact_int_literal(expr: &Expr, raw_expected: &str, value_expected: f64) -> Option<(Span, f64)> {
    let Expr::Number {
        span,
        raw,
        kind: NumberKind::Integer,
    } = expr
    else {
        return None;
    };
    if raw != raw_expected {
        return None;
    }
    let parsed = raw.parse::<f64>().ok()?;
    (parsed.to_bits() == value_expected.to_bits()).then_some((*span, parsed))
}

/// Push all 16 real AST nodes for the admitted terminal return expression.
pub(super) fn ast_ledger(syntax: &Syntax<'_>, out: &mut Vec<(NodeKind, Span)>) {
    out.push((NodeKind::ExprLogicalOr, syntax.span));
    out.push((NodeKind::ExprLogicalAnd, syntax.and_span));
    push_read_ast_ledger(&syntax.weak, out);
    push_read_ast_ledger(&syntax.strong, out);
    out.push((
        NodeKind::ExprNumber(syntax.true_value.to_bits()),
        syntax.true_span,
    ));
    out.push((
        NodeKind::ExprNumber(syntax.false_value.to_bits()),
        syntax.false_span,
    ));
}

fn push_read_ast_ledger(read: &ReadSyntax<'_>, out: &mut Vec<(NodeKind, Span)>) {
    let cmp_kind = if read.expect_nil {
        NodeKind::ExprEqualsNil
    } else {
        NodeKind::ExprNotEqualsNil
    };
    out.push((cmp_kind, read.cmp_span));
    out.push((NodeKind::ExprCall, read.call_span));
    out.push((NodeKind::ExprName, read.callee.span));
    out.push((NodeKind::ExprName, read.owner_span));
    out.push((NodeKind::ExprNumber(read.key.to_bits()), read.key_span));
    out.push((NodeKind::ExprNil, read.nil_span));
}

impl Plan {
    /// Push the 15 child nodes matching `ast_ledger` after `plan_expr_shape`
    /// pushes the root `(ExprLogicalOr, self.span)`.
    pub(super) fn ledger(&self, out: &mut Vec<(NodeKind, Span)>) {
        out.push((NodeKind::ExprLogicalAnd, self.and_span));
        push_read_plan_ledger(&self.weak, out);
        push_read_plan_ledger(&self.strong, out);
        out.push((
            NodeKind::ExprNumber(self.true_value.to_bits()),
            self.true_span,
        ));
        out.push((
            NodeKind::ExprNumber(self.false_value.to_bits()),
            self.false_span,
        ));
    }
}

fn push_read_plan_ledger(read: &ReadCheck, out: &mut Vec<(NodeKind, Span)>) {
    let cmp_kind = if read.expect_nil {
        NodeKind::ExprEqualsNil
    } else {
        NodeKind::ExprNotEqualsNil
    };
    out.push((cmp_kind, read.cmp_span));
    out.push((NodeKind::ExprCall, read.call_span));
    out.push((NodeKind::ExprName, read.callee_span));
    out.push((NodeKind::ExprName, read.owner_span));
    out.push((NodeKind::ExprNumber(read.key.to_bits()), read.key_span));
    out.push((NodeKind::ExprNil, read.nil_span));
}

/// Lex the exact source gap between adjacent operands and require a single
/// non-EOF token matching the exact Lua 5.2 operator kind and spelling.
fn exact_operator_span(
    unit: &Unit<'_>,
    left_end: u32,
    right_start: u32,
    expected: Tok,
    spelling: &str,
) -> Option<Span> {
    if left_end > right_start {
        return None;
    }
    let gap = unit.text(Span {
        start: left_end,
        end: right_start,
    });
    let bytes = gap.as_bytes();
    if bytes.starts_with(b"#") || bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return None;
    }
    let tokens = lexer::lex(bytes).ok()?.tokens;
    let [token, eof] = tokens.as_slice() else {
        return None;
    };
    if token.kind != expected || eof.kind != Tok::Eof {
        return None;
    }
    let abs = Span {
        start: left_end.checked_add(token.span.start)?,
        end: left_end.checked_add(token.span.end)?,
    };
    (unit.text(abs) == spelling).then_some(abs)
}

fn local_table_decl(unit: &Unit<'_>, stmt: &Stmt) -> Option<(Span, BindingId)> {
    let Stmt::Local {
        span,
        names,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        LocalName {
            name,
            const_binding: false,
        },
    ] = names.as_slice()
    else {
        return None;
    };
    let [Expr::Table { fields, .. }] = values.exprs.as_slice() else {
        return None;
    };
    if !fields.is_empty() {
        return None;
    }
    let binding =
        unit.resolution().bindings.iter().position(|b| {
            b.span == name.span && b.kind == BindingKind::Local && b.function_id == 0
        })?;
    Some((*span, binding))
}

fn resolved_local(unit: &Unit<'_>, expr: &Expr, expected: BindingId) -> bool {
    let Expr::Name { span, .. } = expr else {
        return false;
    };
    resolved_local_span(unit, *span, expected)
}

fn resolved_local_span(unit: &Unit<'_>, span: Span, expected: BindingId) -> bool {
    let Some(use_site) = unit.use_at(span) else {
        return false;
    };
    use_site.binding == Some(expected) && use_site.function_id == 0
}

fn unshadowed_global(unit: &Unit<'_>, expr: &Expr, expected_name: &[u8]) -> Option<Span> {
    let Expr::Name { span, name } = expr else {
        return None;
    };
    if name.bytes != expected_name {
        return None;
    }
    unshadowed_global_span(unit, *span).then_some(*span)
}

fn unshadowed_global_span(unit: &Unit<'_>, span: Span) -> bool {
    let Some(use_site) = unit.use_at(span) else {
        return false;
    };
    use_site.binding.is_none() && use_site.function_id == 0
}

/// Match one `collectgarbage("collect")` statement: an unshadowed global call
/// with exactly one `"collect"` string argument. Both collection sites of the
/// recollect shape go through this one matcher.
fn match_collect(unit: &Unit<'_>, stmt: &Stmt) -> Option<Span> {
    let Stmt::Call { span, call } = stmt else {
        return None;
    };
    let Expr::SuffixChain { base, steps, .. } = call else {
        return None;
    };
    unshadowed_global(unit, base, b"collectgarbage")?;
    let [
        Suffix::Call {
            args: Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [Expr::String { bytes, .. }] = args.exprs.as_slice() else {
        return None;
    };
    if bytes != b"collect" {
        return None;
    }
    Some(*span)
}

fn derive<'u>(unit: &'u Unit<'u>) -> Option<Witness<'u>> {
    let stmts = &unit.chunk().body.stmts;
    // Four mutually exclusive shapes: the original eight-statement witness,
    // the nine-statement refill witness that appends the second `do` block, the
    // ten-statement recollect witness that appends a second real collection
    // after that block, and the eleven-statement refill-twice witness that
    // appends a second refill block after the second collection. Any other
    // statement/binding count is not this capability.
    let shape = match (stmts.len(), unit.resolution().bindings.len()) {
        (8, 5) => Shape::Entry,
        (9, 6) => Shape::Refill,
        (10, 6) => Shape::Recollect,
        (11, 7) => Shape::RefillTwice,
        _ => return None,
    };
    let (weak_decl_stmt, weak) = local_table_decl(unit, &stmts[0])?;
    let (mode_decl_stmt, mode) = local_table_decl(unit, &stmts[1])?;
    let (strong_decl_stmt, strong) = local_table_decl(unit, &stmts[2])?;

    // Statement 3: mode.__mode = "v"
    let Stmt::Assign {
        span: mode_write_stmt,
        targets,
        values,
    } = &stmts[3]
    else {
        return None;
    };
    let [
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    if !resolved_local(unit, table, mode) || name.bytes != b"__mode" {
        return None;
    }
    let [Expr::String { bytes, .. }] = values.exprs.as_slice() else {
        return None;
    };
    if bytes != b"v" {
        return None;
    }

    // Statement 4: setmetatable(weak, mode)
    let Stmt::Call {
        span: setmeta_stmt,
        call: setmeta_call,
    } = &stmts[4]
    else {
        return None;
    };
    let Expr::SuffixChain {
        base: setmeta_base,
        steps: setmeta_steps,
        ..
    } = setmeta_call
    else {
        return None;
    };
    unshadowed_global(unit, setmeta_base, b"setmetatable")?;
    let [
        Suffix::Call {
            args: Args::List(setmeta_args),
            nav: false,
            ..
        },
    ] = setmeta_steps.as_slice()
    else {
        return None;
    };
    let [sm_weak, sm_mode] = setmeta_args.exprs.as_slice() else {
        return None;
    };
    if !resolved_local(unit, sm_weak, weak) || !resolved_local(unit, sm_mode, mode) {
        return None;
    }

    // Statement 5: do ... end
    let Stmt::Do {
        span: do_stmt,
        body: do_body,
    } = &stmts[5]
    else {
        return None;
    };
    if do_body.stmts.len() != 6 {
        return None;
    }
    let (orphan_decl_stmt, orphan) = local_table_decl(unit, &do_body.stmts[0])?;
    let orphan_self_stmt = match_self_cycle_assign(unit, &do_body.stmts[1], orphan)?;
    let weak_write_stmt = match_index_one_assign(unit, &do_body.stmts[2], weak, orphan)?;
    let (held_decl_stmt, held) = local_table_decl(unit, &do_body.stmts[3])?;
    let held_self_stmt = match_self_cycle_assign(unit, &do_body.stmts[4], held)?;
    let strong_write_stmt = match_index_one_assign(unit, &do_body.stmts[5], strong, held)?;

    // Statement 6: collectgarbage("collect")
    let collect_stmt = match_collect(unit, &stmts[6])?;

    // Statement 7 (refill family only): the second `do` block that re-uses key 1.
    let refill = if shape != Shape::Entry {
        Some(match_refill_block(unit, &stmts[7], weak)?)
    } else {
        None
    };

    // Statement 8 (recollect and refill-twice shapes only): the second real
    // collection. `first` has expired with the second `do` block, so it is not
    // a root of this call; `second` is not declared yet.
    let second_collect_stmt = if matches!(shape, Shape::Recollect | Shape::RefillTwice) {
        Some(match_collect(unit, &stmts[8])?)
    } else {
        None
    };

    // Statement 9 (refill-twice shape only): the second `do` block that re-uses
    // key 1 after the second collection cleared the first refill.
    let second_refill = if shape == Shape::RefillTwice {
        Some(match_refill_block(unit, &stmts[9], weak)?)
    } else {
        None
    };

    // Five (entry), six (refill/recollect) or seven (refill-twice)
    // pairwise-distinct bindings; root bindings stay live through the return,
    // `orphan`/`held` expire before `collectgarbage`, and every refill binding
    // is declared after the collection in front of it.
    let mut witnesses = vec![weak, mode, strong, orphan, held];
    if let Some(refill) = refill {
        witnesses.push(refill.fresh);
    }
    if let Some(second_refill) = second_refill {
        witnesses.push(second_refill.fresh);
    }
    if !pairwise_distinct(&witnesses) {
        return None;
    }

    // Statement 8 of the refill shape, statement 9 of the recollect shape,
    // statement 7 of the entry shape, statement 10 of the refill-twice shape:
    // `Ne/Ne` with `2 or 1` or `3 or 1`, or `Eq/Ne` with `1 or 0`.
    let return_index = match shape {
        Shape::Entry => 7,
        Shape::Refill => 8,
        Shape::Recollect => 9,
        Shape::RefillTwice => 10,
    };
    let Stmt::Return {
        span: return_stmt,
        values: ret_values,
    } = &stmts[return_index]
    else {
        return None;
    };
    let [ret_expr] = ret_values.exprs.as_slice() else {
        return None;
    };
    let parsed = syntax(ret_expr)?;
    // Bind each terminal variant to its own chunk shape in both directions.
    // The eight-statement witness carries `V0`; the nine- and ten-statement
    // shapes carry `V1`; the eleven-statement witness carries `V2`. The true
    // literal is part of the key because three shapes share `Ne/Ne`: a
    // widened polarity arm must never let one shape swallow another shape's
    // literal pair.
    let expected_pair = match shape {
        Shape::Entry => (1.0_f64, 0.0_f64, true, false),
        Shape::Refill | Shape::Recollect => (2.0_f64, 1.0_f64, false, false),
        Shape::RefillTwice => (3.0_f64, 1.0_f64, false, false),
    };
    if (parsed.weak.expect_nil, parsed.strong.expect_nil) != (expected_pair.2, expected_pair.3)
        || parsed.true_value.to_bits() != expected_pair.0.to_bits()
        || parsed.false_value.to_bits() != expected_pair.1.to_bits()
    {
        return None;
    }
    if !unshadowed_global_span(unit, parsed.weak.callee.span)
        || !unshadowed_global_span(unit, parsed.strong.callee.span)
        || !resolved_local_span(unit, parsed.weak.owner_span, weak)
        || !resolved_local_span(unit, parsed.strong.owner_span, strong)
    {
        return None;
    }

    // Lexical scope check: root bindings visible at collect & return; do
    // bindings declared inside `do` and expired before collect.
    let bindings = &unit.resolution().bindings;
    for root in [weak, mode, strong] {
        let b = &bindings[root];
        if !(b.visible_from <= setmeta_stmt.start
            && collect_stmt.start < b.visible_to
            && return_stmt.start < b.visible_to)
        {
            return None;
        }
    }
    for scoped in [orphan, held] {
        let b = &bindings[scoped];
        if !(do_stmt.start <= b.span.start
            && b.span.end <= do_stmt.end
            && b.visible_to <= do_stmt.end
            && b.visible_to <= collect_stmt.start)
        {
            return None;
        }
    }
    // `fresh` is declared after the collection that precedes its block: it is
    // never a root of the next collection, and it expires with its `do` block,
    // before the terminal read. The second refill block must additionally
    // start after the second collection that cleared the first carrier.
    for (refill, is_second) in [(refill, false), (second_refill, true)] {
        let Some(refill) = refill else {
            continue;
        };
        let b = &bindings[refill.fresh];
        let placement_ok = if is_second {
            match second_collect_stmt {
                Some(second) => refill.do_stmt.start >= second.end,
                None => false,
            }
        } else {
            // Explicit even though `visible_to <= refill.do_stmt.end` already
            // implies it: the first refill must expire before the second
            // collection, so it is not a root of that call.
            match second_collect_stmt {
                Some(second) => b.visible_to <= second.start,
                None => true,
            }
        };
        if !(placement_ok
            && refill.do_stmt.start <= b.span.start
            && b.span.end <= refill.do_stmt.end
            && b.visible_to <= refill.do_stmt.end
            && b.visible_to <= return_stmt.start)
        {
            return None;
        }
    }

    // Exact Lua 5.2 lexical operator admission on the five gaps. The parser
    // folds `!=` into `BinOp::Ne` and `&&`/`||` into `And`/`Or` (parser.rs
    // token merge table), so the raw bytes between adjacent operands are the
    // only place the admitted spellings can be told apart. The first gap takes
    // its spelling from the terminal variant: `==` for `V0`, `~=` for `V1`.
    let (weak_op, weak_spelling) = if parsed.weak.expect_nil {
        (Tok::Eq, "==")
    } else {
        (Tok::Ne, "~=")
    };
    let op_weak = exact_operator_span(
        unit,
        parsed.weak.call_span.end,
        parsed.weak.nil_span.start,
        weak_op,
        weak_spelling,
    )?;
    let op_and1 = exact_operator_span(
        unit,
        parsed.weak.cmp_span.end,
        parsed.strong.cmp_span.start,
        Tok::And,
        "and",
    )?;
    let op_ne2 = exact_operator_span(
        unit,
        parsed.strong.call_span.end,
        parsed.strong.nil_span.start,
        Tok::Ne,
        "~=",
    )?;
    let op_and2 = exact_operator_span(
        unit,
        parsed.strong.cmp_span.end,
        parsed.true_span.start,
        Tok::And,
        "and",
    )?;
    let op_or = exact_operator_span(
        unit,
        parsed.and_span.end,
        parsed.false_span.start,
        Tok::Or,
        "or",
    )?;

    Some(Witness {
        shape,
        weak,
        mode,
        strong,
        orphan,
        held,
        weak_decl_stmt,
        mode_decl_stmt,
        strong_decl_stmt,
        mode_write_stmt: *mode_write_stmt,
        setmeta_stmt: *setmeta_stmt,
        do_stmt: *do_stmt,
        orphan_decl_stmt,
        orphan_self_stmt,
        weak_write_stmt,
        held_decl_stmt,
        held_self_stmt,
        strong_write_stmt,
        collect_stmt,
        second_collect_stmt,
        refill,
        second_refill,
        return_stmt: *return_stmt,
        syntax: parsed,
        operator_spans: [op_weak, op_and1, op_ne2, op_and2, op_or],
    })
}

fn pairwise_distinct(bindings: &[BindingId]) -> bool {
    bindings
        .iter()
        .enumerate()
        .all(|(index, binding)| bindings[index + 1..].iter().all(|other| binding != other))
}

/// The second `do` block of the refill shape: exactly three statements, a fresh
/// empty-table local, its own self cycle, and the numeric-key `1` write that
/// re-uses the collected slot with that same fresh binding as the value.
fn match_refill_block(unit: &Unit<'_>, stmt: &Stmt, weak: BindingId) -> Option<Refill> {
    let Stmt::Do {
        span: do_stmt,
        body,
    } = stmt
    else {
        return None;
    };
    if body.stmts.len() != 3 {
        return None;
    }
    let (fresh_decl_stmt, fresh) = local_table_decl(unit, &body.stmts[0])?;
    let fresh_self_stmt = match_self_cycle_assign(unit, &body.stmts[1], fresh)?;
    let fresh_write_stmt = match_index_one_assign(unit, &body.stmts[2], weak, fresh)?;
    Some(Refill {
        do_stmt: *do_stmt,
        fresh_decl_stmt,
        fresh_self_stmt,
        fresh_write_stmt,
        fresh,
    })
}

fn match_self_cycle_assign(unit: &Unit<'_>, stmt: &Stmt, binding: BindingId) -> Option<Span> {
    let Stmt::Assign {
        span,
        targets,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        AssignTarget::Field {
            table,
            name,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    if name.bytes != b"self"
        || !resolved_local(unit, table, binding)
        || !resolved_local(unit, value, binding)
    {
        return None;
    }
    Some(*span)
}

fn match_index_one_assign(
    unit: &Unit<'_>,
    stmt: &Stmt,
    owner: BindingId,
    value_binding: BindingId,
) -> Option<Span> {
    let Stmt::Assign {
        span,
        targets,
        values,
    } = stmt
    else {
        return None;
    };
    let [
        AssignTarget::Index {
            table,
            key,
            nav: false,
            ..
        },
    ] = targets.as_slice()
    else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    exact_int_literal(key, "1", 1.0)?;
    if !resolved_local(unit, table, owner) || !resolved_local(unit, value, value_binding) {
        return None;
    }
    Some(*span)
}

/// Plan the closed terminal return expression if the chunk matches the exact
/// witness. Returns `Ok(None)` for every non-match so the caller keeps the
/// parent's exact refusal diagnostic.
pub(super) fn plan_expr(
    planner: &mut Planner<'_, '_>,
    expr: &Expr,
) -> Result<Option<ExprPlan>, PlanError> {
    let Some(witness) = derive(planner.unit) else {
        return Ok(None);
    };
    if expr.span() != witness.syntax.span {
        return Ok(None);
    }
    let syntax = witness.syntax;
    let mut nodes = Vec::with_capacity(16);
    ast_ledger(&syntax, &mut nodes);
    for (_, span) in nodes {
        planner.add_ast(span)?;
        planner.add_plan_node(span)?;
    }
    planner
        .budget
        .add_block(planner.profile.caps, syntax.span, planner.unit)?;
    planner
        .budget
        .add_call_site(planner.profile.caps, syntax.weak.call_span, planner.unit)?;
    planner
        .budget
        .add_call_site(planner.profile.caps, syntax.strong.call_span, planner.unit)?;
    let weak_target =
        pending_table_argument::read_target(planner.unit, syntax.weak.call_span, Phase::Plan)?;
    let weak_call = planner.push_call(
        syntax.weak.call_span,
        HostOrigin::WeakValueEntryRead,
        weak_target,
    )?;
    let strong_target =
        pending_table_argument::read_target(planner.unit, syntax.strong.call_span, Phase::Plan)?;
    let strong_call = planner.push_call(
        syntax.strong.call_span,
        HostOrigin::WeakValueEntryRead,
        strong_target,
    )?;
    Ok(Some(ExprPlan::WeakValueEntryCheck(Box::new(Plan {
        span: syntax.span,
        and_span: syntax.and_span,
        weak: ReadCheck {
            cmp_span: syntax.weak.cmp_span,
            call_span: syntax.weak.call_span,
            callee_span: syntax.weak.callee.span,
            owner_span: syntax.weak.owner_span,
            owner: witness.weak,
            key_span: syntax.weak.key_span,
            key: syntax.weak.key,
            nil_span: syntax.weak.nil_span,
            expect_nil: syntax.weak.expect_nil,
            call: weak_call,
        },
        strong: ReadCheck {
            cmp_span: syntax.strong.cmp_span,
            call_span: syntax.strong.call_span,
            callee_span: syntax.strong.callee.span,
            owner_span: syntax.strong.owner_span,
            owner: witness.strong,
            key_span: syntax.strong.key_span,
            key: syntax.strong.key,
            nil_span: syntax.strong.nil_span,
            expect_nil: syntax.strong.expect_nil,
            call: strong_call,
        },
        true_span: syntax.true_span,
        true_value: syntax.true_value,
        false_span: syntax.false_span,
        false_value: syntax.false_value,
        operator_spans: witness.operator_spans,
    }))))
}

/// Independent `Validate` gate: re-derives the entire witness (including the
/// five lexical operator spans) from `unit`, then checks the drafted prefix,
/// root packet, terminal expression fields, and private read calls.
pub(super) fn validate(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    return_stmt: &PlanStmt,
    plan: &Plan,
    ordinary_top_level: bool,
) -> Result<(), PlanError> {
    let refuse = |span, shape| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    if !ordinary_top_level
        || !draft
            .chunk
            .stmts
            .last()
            .is_some_and(|last| std::ptr::eq(last, return_stmt))
    {
        return Err(refuse(plan.span, POSITION));
    }
    let witness = derive(unit).ok_or_else(|| refuse(plan.span, SHAPE_ERR))?;

    // Verify the drafted top-level statements (eight for the entry shape, nine
    // for the refill shape, ten for the recollect shape, eleven for the
    // refill-twice shape) and the six statements of the first `do` block.
    let expected_stmts = match witness.shape {
        Shape::Entry => 8,
        Shape::Refill => 9,
        Shape::Recollect => 10,
        Shape::RefillTwice => 11,
    };
    if draft.chunk.stmts.len() != expected_stmts {
        return Err(refuse(plan.span, SHAPE_ERR));
    }
    check_plan_local_table(&draft.chunk.stmts[0], witness.weak_decl_stmt, witness.weak)
        .ok_or_else(|| refuse(draft.chunk.stmts[0].span(), SHAPE_ERR))?;
    check_plan_local_table(&draft.chunk.stmts[1], witness.mode_decl_stmt, witness.mode)
        .ok_or_else(|| refuse(draft.chunk.stmts[1].span(), SHAPE_ERR))?;
    check_plan_local_table(
        &draft.chunk.stmts[2],
        witness.strong_decl_stmt,
        witness.strong,
    )
    .ok_or_else(|| refuse(draft.chunk.stmts[2].span(), SHAPE_ERR))?;

    // mode.__mode = "v"
    let PlanStmt::Assign {
        span: mode_span,
        target: TargetPlan::Field { table, name, .. },
        value: ExprPlan::String { value: v, .. },
        ..
    } = &draft.chunk.stmts[3]
    else {
        return Err(refuse(draft.chunk.stmts[3].span(), SHAPE_ERR));
    };
    let ExprPlan::Local { binding: t, .. } = table.as_ref() else {
        return Err(refuse(draft.chunk.stmts[3].span(), SHAPE_ERR));
    };
    if *mode_span != witness.mode_write_stmt || *t != witness.mode || name != "__mode" || v != "v" {
        return Err(refuse(*mode_span, SHAPE_ERR));
    }

    // setmetatable(weak, mode)
    let PlanStmt::Call {
        span: sm_span,
        call: ExprPlan::Call { site: sm_site, .. },
    } = &draft.chunk.stmts[4]
    else {
        return Err(refuse(draft.chunk.stmts[4].span(), SHAPE_ERR));
    };
    if *sm_span != witness.setmeta_stmt {
        return Err(refuse(*sm_span, SHAPE_ERR));
    }
    let sm = draft
        .sites
        .get(*sm_site as usize)
        .ok_or_else(|| refuse(*sm_span, SHAPE_ERR))?;
    let [
        ExprPlan::Local {
            binding: sm_weak, ..
        },
        ExprPlan::Local {
            binding: sm_mode, ..
        },
    ] = sm.args.as_slice()
    else {
        return Err(refuse(*sm_span, SHAPE_ERR));
    };
    if sm.decision != SiteDecision::Admit(BuiltinOp::SetMetatable)
        || *sm_weak != witness.weak
        || *sm_mode != witness.mode
    {
        return Err(refuse(*sm_span, SHAPE_ERR));
    }

    // do ... end
    let PlanStmt::Do {
        span: do_span,
        block: do_block,
    } = &draft.chunk.stmts[5]
    else {
        return Err(refuse(draft.chunk.stmts[5].span(), SHAPE_ERR));
    };
    if *do_span != witness.do_stmt || do_block.stmts.len() != 6 {
        return Err(refuse(*do_span, SHAPE_ERR));
    }
    check_plan_local_table(&do_block.stmts[0], witness.orphan_decl_stmt, witness.orphan)
        .ok_or_else(|| refuse(do_block.stmts[0].span(), SHAPE_ERR))?;
    check_plan_self_assign(&do_block.stmts[1], witness.orphan_self_stmt, witness.orphan)
        .ok_or_else(|| refuse(do_block.stmts[1].span(), SHAPE_ERR))?;
    check_plan_index_one(
        &do_block.stmts[2],
        witness.weak_write_stmt,
        witness.weak,
        witness.orphan,
    )
    .ok_or_else(|| refuse(do_block.stmts[2].span(), SHAPE_ERR))?;
    check_plan_local_table(&do_block.stmts[3], witness.held_decl_stmt, witness.held)
        .ok_or_else(|| refuse(do_block.stmts[3].span(), SHAPE_ERR))?;
    check_plan_self_assign(&do_block.stmts[4], witness.held_self_stmt, witness.held)
        .ok_or_else(|| refuse(do_block.stmts[4].span(), SHAPE_ERR))?;
    check_plan_index_one(
        &do_block.stmts[5],
        witness.strong_write_stmt,
        witness.strong,
        witness.held,
    )
    .ok_or_else(|| refuse(do_block.stmts[5].span(), SHAPE_ERR))?;

    // collectgarbage("collect") with exact root packet [weak, mode, strong].
    // The recollect shape carries a second site at statement index 8 that must
    // be the same decision and root packet, but its own site and host call.
    let (first_site, first_call) = check_collect_site(
        unit,
        draft,
        &draft.chunk.stmts[6],
        witness.collect_stmt,
        [witness.weak, witness.mode, witness.strong],
    )?;
    if let Some(second_collect_stmt) = witness.second_collect_stmt {
        let (second_site, second_call) = check_collect_site(
            unit,
            draft,
            &draft.chunk.stmts[8],
            second_collect_stmt,
            [witness.weak, witness.mode, witness.strong],
        )?;
        if second_site == first_site || second_call == first_call {
            return Err(refuse(second_collect_stmt, SHAPE_ERR));
        }
    }

    // The refill blocks: each write re-uses the collected key through the
    // ordinary `SetEdge` leaf, and the three `weak[1]` writes (orphan, first,
    // second) keep pairwise-distinct calls that all import the same target.
    let orphan_edge = refill_write_edge(draft, 5)
        .ok_or_else(|| refuse(draft.chunk.stmts[5].span(), SHAPE_ERR))?;
    if let Some(refill) = witness.refill {
        validate_refill(unit, draft, &witness, 7, &refill, &[orphan_edge])?;
    }
    if let Some(second_refill) = witness.second_refill {
        let first_edge = refill_write_edge(draft, 7)
            .ok_or_else(|| refuse(draft.chunk.stmts[7].span(), SHAPE_ERR))?;
        validate_refill(
            unit,
            draft,
            &witness,
            9,
            &second_refill,
            &[orphan_edge, first_edge],
        )?;
    }

    // Terminal return check against re-derived witness.
    if return_stmt.span() != witness.return_stmt {
        return Err(refuse(return_stmt.span(), SHAPE_ERR));
    }
    let syntax = witness.syntax;
    if plan.span != syntax.span
        || plan.and_span != syntax.and_span
        || plan.operator_spans != witness.operator_spans
        || plan.true_span != syntax.true_span
        || plan.true_value.to_bits() != syntax.true_value.to_bits()
        || plan.false_span != syntax.false_span
        || plan.false_value.to_bits() != syntax.false_value.to_bits()
        || plan.weak.call == plan.strong.call
    {
        return Err(refuse(plan.span, SHAPE_ERR));
    }
    validate_read_check(
        unit,
        draft,
        &plan.weak,
        &syntax.weak,
        witness.weak,
        syntax.weak.expect_nil,
    )?;
    validate_read_check(
        unit,
        draft,
        &plan.strong,
        &syntax.strong,
        witness.strong,
        syntax.strong.expect_nil,
    )?;
    Ok(())
}

/// Validate one drafted `collectgarbage("collect")` site: exact span, the
/// collection decision, the `"collect"` argument and the three-element root
/// packet `[weak, mode, strong]`. Returns the site/host-call identity so the
/// recollect shape can require two distinct ones.
fn check_collect_site(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    stmt: &PlanStmt,
    expected_span: Span,
    roots: [BindingId; 3],
) -> Result<(SiteId, HostCallId), PlanError> {
    let refuse = |span| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnsupportedExpression { shape: SHAPE_ERR },
        )
    };
    let PlanStmt::Call {
        span,
        call: ExprPlan::Call { site, .. },
    } = stmt
    else {
        return Err(refuse(stmt.span()));
    };
    if *span != expected_span {
        return Err(refuse(*span));
    }
    let site = draft
        .sites
        .get(*site as usize)
        .ok_or_else(|| refuse(*span))?;
    if site.decision != SiteDecision::Admit(BuiltinOp::CollectGarbageCollect)
        || !matches!(
            site.args.as_slice(),
            [ExprPlan::String { value, .. }] if value == "collect"
        )
        || site.roots != roots
    {
        return Err(refuse(*span));
    }
    Ok((site.id, site.call))
}

/// The `SetEdge` compiler call of the `weak[1]` write inside top-level
/// statement `index` (index 5 carries the orphan write, 7 the first refill and
/// 9 the second refill). `None` means the draft does not have that write.
fn refill_write_edge(draft: &PlanDraft<'_>, index: usize) -> Option<HostCallId> {
    let PlanStmt::Do { block, .. } = draft.chunk.stmts.get(index)? else {
        return None;
    };
    match block.stmts.get(2)? {
        PlanStmt::Assign { edge, .. } => Some(*edge),
        _ => None,
    }
}

/// Re-derive one refill block from the draft: the three statements keep their
/// own spans and bindings, the write stays `weak[1] = fresh`, and its
/// `set_edge` compiler call is present, distinct from every earlier `weak[1]`
/// write, and carries the main catalog's `set_edge` target.
fn validate_refill(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    witness: &Witness<'_>,
    index: usize,
    refill: &Refill,
    earlier_edges: &[HostCallId],
) -> Result<(), PlanError> {
    let refuse = |span| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnsupportedExpression { shape: SHAPE_ERR },
        )
    };
    let PlanStmt::Do {
        span: do_span,
        block,
    } = draft
        .chunk
        .stmts
        .get(index)
        .ok_or_else(|| refuse(witness.return_stmt))?
    else {
        return Err(refuse(witness.return_stmt));
    };
    if *do_span != refill.do_stmt || block.stmts.len() != 3 {
        return Err(refuse(*do_span));
    }
    check_plan_local_table(&block.stmts[0], refill.fresh_decl_stmt, refill.fresh)
        .ok_or_else(|| refuse(block.stmts[0].span()))?;
    check_plan_self_assign(&block.stmts[1], refill.fresh_self_stmt, refill.fresh)
        .ok_or_else(|| refuse(block.stmts[1].span()))?;
    let PlanStmt::Assign {
        span: write_span,
        target:
            TargetPlan::Index {
                span: target_span,
                table,
                key,
                ..
            },
        value,
        edge,
    } = &block.stmts[2]
    else {
        return Err(refuse(block.stmts[2].span()));
    };
    let (
        ExprPlan::Local { binding: owner, .. },
        ExprPlan::Number {
            value: key_value, ..
        },
    ) = (table.as_ref(), key.as_ref())
    else {
        return Err(refuse(*write_span));
    };
    if *write_span != refill.fresh_write_stmt
        || *owner != witness.weak
        || key_value.to_bits() != 1.0_f64.to_bits()
        || !matches!(value, ExprPlan::Local { binding, .. } if *binding == refill.fresh)
    {
        return Err(refuse(*write_span));
    }
    // A re-use of an earlier write's call id would mean the draft mutated that
    // call instead of planning this one: all three `weak[1]` writes stay
    // pairwise distinct.
    if earlier_edges.contains(edge) {
        return Err(refuse(*write_span));
    }
    let call = draft
        .calls
        .get(*edge as usize)
        .ok_or_else(|| refuse(*write_span))?;
    let reference_edge = earlier_edges.first().ok_or_else(|| refuse(*write_span))?;
    let reference_call = draft
        .calls
        .get(*reference_edge as usize)
        .ok_or_else(|| refuse(*write_span))?;
    if call.id != *edge
        || call.span != *target_span
        || call.origin != HostOrigin::Compiler(CompilerOp::SetEdge)
        || call.target.name != SET_EDGE_HOST
        || call.target != reference_call.target
    {
        return Err(refuse(*write_span));
    }
    Ok(())
}

fn validate_read_check(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    check: &ReadCheck,
    expected: &ReadSyntax<'_>,
    expected_owner: BindingId,
    expected_nil: bool,
) -> Result<(), PlanError> {
    let refuse = |span| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnsupportedExpression { shape: SHAPE_ERR },
        )
    };
    if check.cmp_span != expected.cmp_span
        || check.call_span != expected.call_span
        || check.callee_span != expected.callee.span
        || check.owner_span != expected.owner_span
        || check.owner != expected_owner
        || check.key_span != expected.key_span
        || check.key.to_bits() != expected.key.to_bits()
        || check.nil_span != expected.nil_span
        || check.expect_nil != expected_nil
    {
        return Err(refuse(check.cmp_span));
    }
    let call = draft
        .calls
        .get(check.call as usize)
        .ok_or_else(|| refuse(check.call_span))?;
    let target = pending_table_argument::read_target(unit, check.call_span, Phase::Validate)?;
    if call.id != check.call
        || call.span != check.call_span
        || call.origin != HostOrigin::WeakValueEntryRead
        || call.target != target
    {
        return Err(refuse(check.call_span));
    }
    Ok(())
}

fn check_plan_local_table(stmt: &PlanStmt, expected_span: Span, expected: BindingId) -> Option<()> {
    let PlanStmt::Local {
        span,
        binding,
        value: ExprPlan::Table { .. },
    } = stmt
    else {
        return None;
    };
    (*span == expected_span && *binding == expected).then_some(())
}

fn check_plan_self_assign(stmt: &PlanStmt, expected_span: Span, expected: BindingId) -> Option<()> {
    let PlanStmt::Assign {
        span,
        target: TargetPlan::Field { table, name, .. },
        value: ExprPlan::Local { binding: v, .. },
        ..
    } = stmt
    else {
        return None;
    };
    let ExprPlan::Local { binding: t, .. } = table.as_ref() else {
        return None;
    };
    (*span == expected_span && *t == expected && *v == expected && name == "self").then_some(())
}

fn check_plan_index_one(
    stmt: &PlanStmt,
    expected_span: Span,
    owner: BindingId,
    value: BindingId,
) -> Option<()> {
    let PlanStmt::Assign {
        span,
        target: TargetPlan::Index { table, key, .. },
        value: ExprPlan::Local { binding: v, .. },
        ..
    } = stmt
    else {
        return None;
    };
    let (ExprPlan::Local { binding: t, .. }, ExprPlan::Number { value: k, .. }) =
        (table.as_ref(), key.as_ref())
    else {
        return None;
    };
    (*span == expected_span && *t == owner && k.to_bits() == 1.0_f64.to_bits() && *v == value)
        .then_some(())
}

#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Forgery {
    SwapOwners,
    ChangeKey,
    SwapPolarity,
    TamperOperatorSpan,
    ReuseCallId,
    SwapCallOrigin,
    TamperImportSchema,
    DropRightSide,
    ExpandCollectRoots,
    /// Refill-shape forgeries: the second block's owner, key, value, presence,
    /// call identity and terminal scalar each get their own seam.
    SwapRefillOwner,
    ChangeRefillKey,
    SwapRefillValue,
    DropRefillWrite,
    ReuseRefillCall,
    TamperTerminalValue,
    /// Recollect-shape forgeries: the second collection is dropped, re-spelled
    /// as `"step"`, or moved before the refill block that it must follow.
    DropSecondCollect,
    SwapSecondCollectOp,
    MoveSecondCollectBeforeRefill,
    /// Refill-twice forgeries: the second refill block gets its own owner, key,
    /// value, presence, call identity and placement seams.
    SwapSecondRefillOwner,
    ChangeSecondRefillKey,
    SwapSecondRefillValue,
    DropSecondRefillWrite,
    ReuseSecondRefillCall,
    MoveSecondRefillBeforeSecondCollect,
}

#[cfg(test)]
pub(crate) fn seal_with_forgery<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    forgery: Forgery,
) -> Result<PlannedUnit, PlanError> {
    let mut draft = build_chunk_draft(unit, catalog, profile, None, true)?;
    match forgery {
        Forgery::SwapOwners => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                std::mem::swap(&mut plan.weak.owner, &mut plan.strong.owner);
            }
        }
        Forgery::ChangeKey => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                plan.weak.key = 2.0;
            }
        }
        Forgery::SwapPolarity => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                plan.weak.expect_nil = false;
                plan.strong.expect_nil = true;
            }
        }
        Forgery::TamperOperatorSpan => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                plan.operator_spans[2].end += 1;
            }
        }
        Forgery::ReuseCallId => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                plan.strong.call = plan.weak.call;
            }
        }
        Forgery::SwapCallOrigin => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last()
            {
                let call_id = plan.weak.call as usize;
                draft.calls[call_id].origin = HostOrigin::Compiler(CompilerOp::ReadNumber);
            }
        }
        Forgery::TamperImportSchema => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last()
            {
                let call_id = plan.weak.call as usize;
                draft.calls[call_id].target.return_type = HostTypeSchema::Bool;
            }
        }
        Forgery::DropRightSide => {
            if let Some(PlanStmt::Return { value, .. }) = draft.chunk.stmts.last_mut()
                && let ExprPlan::WeakValueEntryCheck(plan) = value
            {
                *value = ExprPlan::Number {
                    span: plan.span,
                    value: 1.0,
                };
            }
        }
        Forgery::ExpandCollectRoots => {
            if let Some(PlanStmt::Call {
                call: ExprPlan::Call { site, .. },
                ..
            }) = draft.chunk.stmts.get(6)
            {
                draft.sites[*site as usize].roots.push(3);
            }
        }
        Forgery::SwapRefillOwner => {
            // `weak[1] = fresh` becomes `fresh[1] = weak`.
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(7)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { table, .. },
                    value,
                    ..
                }) = block.stmts.get_mut(2)
            {
                let swapped = Box::new(value.clone());
                *value = table.as_ref().clone();
                *table = swapped;
            }
        }
        Forgery::ChangeRefillKey => {
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(7)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { key, .. },
                    ..
                }) = block.stmts.get_mut(2)
            {
                let key_span = key.span();
                **key = ExprPlan::Number {
                    span: key_span,
                    value: 2.0,
                };
            }
        }
        Forgery::SwapRefillValue => {
            // `weak[1] = fresh` becomes `weak[1] = weak`.
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(7)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { table, .. },
                    value,
                    ..
                }) = block.stmts.get_mut(2)
            {
                *value = table.as_ref().clone();
            }
        }
        Forgery::DropRefillWrite => {
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(7) {
                block.stmts.truncate(2);
            }
        }
        Forgery::ReuseRefillCall => {
            let first_edge = match &draft.chunk.stmts[5] {
                PlanStmt::Do {
                    block: first_block, ..
                } => match &first_block.stmts[2] {
                    PlanStmt::Assign { edge, .. } => Some(*edge),
                    _ => None,
                },
                _ => None,
            };
            if let Some(first_edge) = first_edge
                && let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(7)
                && let Some(PlanStmt::Assign { edge, .. }) = block.stmts.get_mut(2)
            {
                *edge = first_edge;
            }
        }
        Forgery::TamperTerminalValue => {
            if let Some(PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            }) = draft.chunk.stmts.last_mut()
            {
                plan.true_value = 1.0;
            }
        }
        Forgery::DropSecondCollect => {
            if draft.chunk.stmts.len() >= 10 {
                draft.chunk.stmts.remove(8);
            }
        }
        Forgery::SwapSecondCollectOp => {
            if let Some(PlanStmt::Call {
                call: ExprPlan::Call { site, .. },
                ..
            }) = draft.chunk.stmts.get(8)
                && let Some(ExprPlan::String { value, .. }) =
                    draft.sites[*site as usize].args.get_mut(0)
            {
                *value = "step".to_string();
            }
        }
        Forgery::MoveSecondCollectBeforeRefill => {
            if draft.chunk.stmts.len() >= 10 {
                draft.chunk.stmts.swap(7, 8);
            }
        }
        Forgery::SwapSecondRefillOwner => {
            // `weak[1] = second` becomes `second[1] = weak`.
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(9)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { table, .. },
                    value,
                    ..
                }) = block.stmts.get_mut(2)
            {
                let swapped = Box::new(value.clone());
                *value = table.as_ref().clone();
                *table = swapped;
            }
        }
        Forgery::ChangeSecondRefillKey => {
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(9)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { key, .. },
                    ..
                }) = block.stmts.get_mut(2)
            {
                let key_span = key.span();
                **key = ExprPlan::Number {
                    span: key_span,
                    value: 2.0,
                };
            }
        }
        Forgery::SwapSecondRefillValue => {
            // `weak[1] = second` becomes `weak[1] = weak`.
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(9)
                && let Some(PlanStmt::Assign {
                    target: TargetPlan::Index { table, .. },
                    value,
                    ..
                }) = block.stmts.get_mut(2)
            {
                *value = table.as_ref().clone();
            }
        }
        Forgery::DropSecondRefillWrite => {
            if let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(9) {
                block.stmts.truncate(2);
            }
        }
        Forgery::ReuseSecondRefillCall => {
            if let Some(first_edge) = refill_write_edge(&draft, 7)
                && let Some(PlanStmt::Do { block, .. }) = draft.chunk.stmts.get_mut(9)
                && let Some(PlanStmt::Assign { edge, .. }) = block.stmts.get_mut(2)
            {
                *edge = first_edge;
            }
        }
        Forgery::MoveSecondRefillBeforeSecondCollect => {
            if draft.chunk.stmts.len() == 11 {
                draft.chunk.stmts.swap(8, 9);
            }
        }
    }
    seal_draft(unit, catalog, profile, draft)
}
