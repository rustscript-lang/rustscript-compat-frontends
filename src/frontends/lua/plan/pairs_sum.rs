//! The ordinary-chunk `pairs` subset. A fresh table is private until the loop,
//! whose only effect is adding each stored value to one number local.

use std::collections::BTreeMap;

use super::{
    BindingId, HostCallId, NodeKind, Unit, ast, empty_iteration_collection,
    empty_iteration_metatable, number_read, resolve, stmt_span,
};

const MAX_KEY: i32 = 32;
const MAX_ENTRIES: usize = 32;
// Any ordering's partial sum is no larger than the sum of magnitudes.
const EXACT_INTEGER: u64 = 1 << 53;

#[derive(Clone, Debug, PartialEq)]
pub struct PairsSum {
    pub(super) source: Source,
    pub(super) calls: Vec<HostCallId>,
}

impl PairsSum {
    pub fn table(&self) -> BindingId {
        self.source.table
    }

    pub fn accumulator(&self) -> BindingId {
        self.source.accumulator
    }

    pub fn variables(&self) -> [BindingId; 2] {
        self.source.variables
    }

    pub fn body_span(&self) -> ast::Span {
        self.source.assign_span
    }

    pub fn reads(&self) -> impl Iterator<Item = (i32, HostCallId)> + '_ {
        self.source
            .keys
            .iter()
            .copied()
            .zip(self.calls.iter().copied())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Source {
    pub(super) table: BindingId,
    pub(super) accumulator: BindingId,
    pub(super) variables: [BindingId; 2],
    pub(super) keys: Vec<i32>,
    pub(super) iterator_span: ast::Span,
    variable_spans: [ast::Span; 2],
    callee_span: ast::Span,
    table_span: ast::Span,
    assign_span: ast::Span,
    target_span: ast::Span,
    add_span: ast::Span,
    operand_spans: [ast::Span; 2],
}

impl Source {
    pub(super) fn ledger(&self, out: &mut Vec<(NodeKind, ast::Span)>) {
        out.extend(self.variable_spans.map(|span| (NodeKind::ForIndex, span)));
        out.extend([
            (NodeKind::ExprCall, self.iterator_span),
            (NodeKind::ExprName, self.callee_span),
            (NodeKind::ExprName, self.table_span),
            (NodeKind::StmtAssign, self.assign_span),
            (NodeKind::TargetName, self.target_span),
            (NodeKind::ExprBinaryAdd, self.add_span),
        ]);
        out.extend(self.operand_spans.map(|span| (NodeKind::ExprName, span)));
    }
}

fn declaration(unit: &Unit<'_>, name: &ast::Name, kind: resolve::BindingKind) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span && binding.kind == kind && binding.function_id == 0
    })
}

fn name_use(unit: &Unit<'_>, expr: &ast::Expr) -> Option<BindingId> {
    let ast::Expr::Name { span, .. } = expr else {
        return None;
    };
    unit.use_at(*span)?.binding
}

fn integer(expr: &ast::Expr) -> Option<i64> {
    let value = number_read::decimal_key(expr)?;
    (value.fract() == 0.0 && value.abs() <= EXACT_INTEGER as f64).then_some(value as i64)
}

/// Use the real resolver identities and source order, never a continuous length
/// or a spelling-based alias guess. Other prefix effects are outside this subset.
pub(super) fn prove(unit: &Unit<'_>, stmt: &ast::Stmt) -> Option<Source> {
    let ast::Stmt::GenericFor {
        span,
        names,
        iters,
        body,
    } = stmt
    else {
        return None;
    };
    let [key_name, value_name] = names.as_slice() else {
        return None;
    };
    if key_name.bytes == value_name.bytes {
        return None;
    }
    let key_binding = declaration(unit, key_name, resolve::BindingKind::ForIndex)?;
    let value_binding = declaration(unit, value_name, resolve::BindingKind::ForIndex)?;
    let [
        ast::Expr::SuffixChain {
            span: iterator_span,
            base,
            steps,
        },
    ] = iters.exprs.as_slice()
    else {
        return None;
    };
    let ast::Expr::Name {
        span: callee_span,
        name,
    } = base.as_ref()
    else {
        return None;
    };
    let callee = unit.use_at(*callee_span)?;
    if name.bytes != b"pairs" || callee.binding.is_some() || callee.function_id != 0 {
        return None;
    }
    // Lua 5.2 looks up a free name in the lexically visible environment.
    if unit.resolution().bindings.iter().any(|binding| {
        binding.name == b"_ENV"
            && binding.function_id == 0
            && binding.visible_from <= callee_span.start
            && callee_span.start < binding.visible_to
    }) {
        return None;
    }
    let [
        ast::Suffix::Call {
            args: ast::Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [receiver] = args.exprs.as_slice() else {
        return None;
    };
    let table = name_use(unit, receiver)?;
    let [
        ast::Stmt::Assign {
            span: assign_span,
            targets,
            values,
        },
    ] = body.stmts.as_slice()
    else {
        return None;
    };
    let (
        [ast::AssignTarget::Name(target)],
        [
            ast::Expr::BinaryChain {
                span: add_span,
                base,
                steps,
            },
        ],
    ) = (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Add,
            expr: value,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let accumulator = unit.use_at(target.span)?.binding?;
    if accumulator == table
        || name_use(unit, base)? != accumulator
        || name_use(unit, value)? != value_binding
    {
        return None;
    }

    let statements = &unit.chunk().body.stmts;
    let index = statements
        .iter()
        .position(|stmt| stmt_span(stmt) == *span)?;
    let prefix = &statements[..index];
    let attachment = empty_iteration_metatable(unit, prefix, *span, table);
    let collection = empty_iteration_collection(unit, prefix, table, attachment);
    let keys = prefix_keys(unit, prefix, table, accumulator, attachment, collection)?;
    Some(Source {
        table,
        accumulator,
        variables: [key_binding, value_binding],
        keys,
        iterator_span: *iterator_span,
        variable_spans: [key_name.span, value_name.span],
        callee_span: *callee_span,
        table_span: receiver.span(),
        assign_span: *assign_span,
        target_span: target.span,
        add_span: *add_span,
        operand_spans: [base.span(), value.span()],
    })
}

fn prefix_keys(
    unit: &Unit<'_>,
    prefix: &[ast::Stmt],
    table: BindingId,
    accumulator: BindingId,
    attachment: Option<(usize, BindingId)>,
    collection: Option<usize>,
) -> Option<Vec<i32>> {
    let mut slots = None;
    let mut initial = None;
    for (index, stmt) in prefix.iter().enumerate() {
        match stmt {
            ast::Stmt::Empty { .. } => {}
            ast::Stmt::Local { names, values, .. } => {
                let ([local], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
                    return None;
                };
                if local.const_binding {
                    return None;
                }
                let binding = declaration(unit, &local.name, resolve::BindingKind::Local)?;
                if binding == table {
                    let ast::Expr::Table { fields, .. } = value else {
                        return None;
                    };
                    if fields.len() > MAX_ENTRIES {
                        return None;
                    }
                    let mut entries = BTreeMap::new();
                    for (key, field) in (1..).zip(fields) {
                        let ast::Field::Item { value, .. } = field else {
                            return None;
                        };
                        entries.insert(key, integer(value)?);
                    }
                    slots = Some(entries);
                } else if binding == accumulator {
                    initial = Some(integer(value)?);
                } else if attachment.is_some_and(|(_, meta)| binding == meta) {
                    // The attachment witness has already proved this is `{}`.
                } else {
                    // Unrelated, non-escaping scalar declarations are harmless.
                    integer(value)?;
                }
            }
            ast::Stmt::Assign {
                targets, values, ..
            } => {
                let (
                    [
                        ast::AssignTarget::Index {
                            table: receiver,
                            key,
                            nav: false,
                            ..
                        },
                    ],
                    [value],
                ) = (targets.as_slice(), values.exprs.as_slice())
                else {
                    return None;
                };
                if name_use(unit, receiver)? != table {
                    return None;
                }
                let key = i32::try_from(integer(key)?).ok()?;
                if !(0..=MAX_KEY).contains(&key) {
                    return None;
                }
                let slots = slots.as_mut()?;
                if matches!(value, ast::Expr::Nil { .. }) {
                    slots.remove(&key);
                } else {
                    slots.insert(key, integer(value)?);
                }
                if slots.len() > MAX_ENTRIES {
                    return None;
                }
            }
            ast::Stmt::Call { .. } if attachment.is_some_and(|(attach, _)| index == attach) => {
                slots.as_ref()?;
            }
            ast::Stmt::Call { .. } if collection == Some(index) => {}
            _ => return None,
        }
    }
    let slots = slots?;
    slots
        .values()
        .try_fold(initial?.unsigned_abs(), |total, value| {
            total
                .checked_add(value.unsigned_abs())
                .filter(|sum| *sum <= EXACT_INTEGER)
        })?;
    Some(slots.into_keys().collect())
}

#[cfg(test)]
mod tests {
    use super::super::{
        Phase, PlanErrorKind, PlanStmt, analyze, build_draft, s1a_profile, seal_draft,
    };

    #[test]
    fn strict_pairs_seal_rederives_the_live_key_schedule() {
        let source = "local t = {2, 5, 11}; t[2] = nil; t[5] = 19; local acc = 0; for k, v in pairs(t) do acc = acc + v end; return acc";
        let catalog = super::super::super::host_owner::catalog().unwrap();
        let unit = analyze(source).unwrap();
        let profile = s1a_profile();
        let draft = || build_draft(&unit, &catalog, profile).unwrap();
        seal_draft(&unit, &catalog, profile, draft()).unwrap();
        for keys in [vec![1, 2, 5], vec![1, 3, 3], vec![3, 1, 5], vec![1, 3, 33]] {
            let mut forged = draft();
            let (span, traversal) = forged
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| {
                    if let PlanStmt::PairsSum { span, traversal } = stmt {
                        Some((*span, traversal))
                    } else {
                        None
                    }
                })
                .unwrap();
            assert_eq!(traversal.source.keys, [1, 3, 5]);
            traversal.source.keys = keys;
            let refusal = seal_draft(&unit, &catalog, profile, forged).unwrap_err();
            assert_eq!(refusal.phase, Phase::Validate);
            assert_eq!(refusal.span, span);
            assert_eq!(
                refusal.kind,
                PlanErrorKind::UnsupportedStatement {
                    shape: "generic for"
                }
            );
        }
    }
}
