//! Finite typed guest backtracking VM. All matching executes in guest IR.
#![allow(dead_code)]
use super::super::lowerer::{Lowerer, assert_stmt};
use super::super::regexp_lowering::{Pattern, RegexpLiteral, SCRATCH_LIMIT, TRANSITION_LIMIT};
use super::super::{heap as layout, representation as value};
use super::object as obj;
use vm::compiler::ir::{FunctionDecl, FunctionImpl, StructDecl, StructDeclOrigin};
use vm::{
    BuiltinFunction as B, Expr as E, FrontendIr, ParseError, Stmt as S, TypeSchema as T, ValueType,
};
fn v(s: u16) -> E {
    E::Var(s)
}
fn n(x: i64) -> E {
    E::Int(x)
}
fn call(i: u16, args: Vec<E>) -> E {
    E::Call(i, vec![], args, None, None)
}
fn builtin(b: B, args: Vec<E>) -> E {
    call(b.call_index(), args)
}
fn add(a: E, b: E) -> E {
    E::Add(Box::new(a), Box::new(b))
}
fn sub(a: E, b: E) -> E {
    E::Sub(Box::new(a), Box::new(b))
}
fn mul(a: E, b: E) -> E {
    E::Mul(Box::new(a), Box::new(b))
}
fn eq(a: E, b: E) -> E {
    E::Eq(Box::new(a), Box::new(b))
}
fn lt(a: E, b: E) -> E {
    E::Lt(Box::new(a), Box::new(b))
}
fn and(a: E, b: E) -> E {
    E::And(Box::new(a), Box::new(b))
}
fn or(a: E, b: E) -> E {
    E::Or(Box::new(a), Box::new(b))
}
fn not(a: E) -> E {
    E::Not(Box::new(a))
}
fn borrow(s: u16) -> E {
    E::Borrow(Box::new(v(s)))
}
fn read(s: u16, i: E) -> E {
    builtin(B::Get, vec![borrow(s), i])
}
fn len(s: u16) -> E {
    builtin(B::Len, vec![borrow(s)])
}
fn put(s: u16, i: E, x: E) -> S {
    assign(s, builtin(B::Set, vec![v(s), i, x]))
}
fn push(s: u16, x: E) -> S {
    assign(s, builtin(B::ArrayPush, vec![v(s), x]))
}
fn assign(index: u16, expr: E) -> S {
    S::Assign {
        kind: vm::AssignmentKind::Set,
        index,
        expr,
        line: 1,
    }
}
fn branch(condition: E, then_branch: Vec<S>, else_branch: Vec<S>) -> S {
    S::IfElse {
        condition,
        then_branch,
        else_branch,
        line: 1,
    }
}
fn wh(condition: E, body: Vec<S>) -> S {
    S::While {
        condition,
        body,
        line: 1,
    }
}
fn inc(s: u16) -> S {
    assign(s, add(v(s), n(1)))
}
fn tick(body: Vec<S>) -> S {
    branch(
        lt(v(SPENT), v(BUDGET)),
        {
            let mut b = vec![inc(SPENT)];
            b.extend(body);
            b
        },
        vec![assign(STATUS, n(2))],
    )
}
fn running() -> E {
    lt(v(STATUS), n(0))
}
fn write(i: E, x: E) -> S {
    branch(
        eq(i.clone(), len(ST)),
        vec![push(ST, x.clone())],
        vec![put(ST, i, x)],
    )
}
const SUBJECT: u16 = 0;
const START: u16 = 1;
const BUDGET: u16 = 2;
const LIMIT: u16 = 3;
const PC: u16 = 4;
const POS: u16 = 5;
const SEARCH: u16 = 6;
const LENGTH: u16 = 7;
const STATUS: u16 = 8;
const SPENT: u16 = 9;
const SP: u16 = 10;
const ST: u16 = 11;
const CODE: u16 = 12;
const RANGES: u16 = 13;
const X: u16 = 14;
const I: u16 = 15;
const FRAME: u16 = 16;
const KIND: u16 = 17;
const CONT: u16 = 18;
const NEXT: u16 = 19;
const OP: u16 = 20;
const A: u16 = 21;
const C: u16 = 22;
const D: u16 = 23;
const F: u16 = 24;
const G: u16 = 25;
const COUNT: u16 = 26;
const FAIL: u16 = 27;
const PUSH: u16 = 28;
const PUSH_KIND: u16 = 29;
const PUSH_PC: u16 = 30;
const J: u16 = 31;
const Y: u16 = 32;
const OK: u16 = 33;
const CAPS: u16 = 34;
const RESERVED: u16 = 35;
const H: u16 = 36;
#[allow(clippy::too_many_arguments)] // Mirrors the typed guest declaration fields.
fn declaration(
    ir: &mut FrontendIr,
    index: u16,
    name: &str,
    params: Vec<u16>,
    schemas: Vec<T>,
    result: T,
    body: Vec<S>,
    expr: E,
) {
    ir.functions.push(FunctionDecl {
        name: name.into(),
        arity: params.len() as u8,
        index,
        args: params.iter().map(|i| format!("p{i}")).collect(),
        arg_schemas: schemas.into_iter().map(Some).collect(),
        return_schema: Some(result),
        type_params: vec![],
        exported: false,
        return_type: if name.ends_with("fold") {
            ValueType::Int
        } else {
            ValueType::Map
        },
        symbol: None,
    });
    ir.function_impls.insert(
        index,
        FunctionImpl {
            param_slots: params,
            capture_copies: vec![],
            body_stmts: body,
            body_expr: expr,
            body_expr_line: 1,
        },
    );
}
fn folding(pairs: &[(i64, i64)]) -> E {
    let unit = H + 1;
    if pairs.is_empty() {
        return v(unit);
    }
    let mid = pairs.len() / 2;
    let (a, b) = pairs[mid];
    E::IfElse {
        condition: Box::new(eq(v(unit), n(a))),
        then_expr: Box::new(n(b)),
        else_expr: Box::new(E::IfElse {
            condition: Box::new(lt(v(unit), n(a))),
            then_expr: Box::new(folding(&pairs[..mid])),
            else_expr: Box::new(folding(&pairs[mid + 1..])),
        }),
    }
}
fn line_terminator(x: E) -> E {
    or(
        or(eq(x.clone(), n(10)), eq(x.clone(), n(13))),
        or(eq(x.clone(), n(0x2028)), eq(x, n(0x2029))),
    )
}
fn word(x: E) -> E {
    or(
        or(
            and(not(lt(x.clone(), n(48))), lt(x.clone(), n(58))),
            and(not(lt(x.clone(), n(65))), lt(x.clone(), n(91))),
        ),
        or(
            and(not(lt(x.clone(), n(97))), lt(x.clone(), n(123))),
            eq(x, n(95)),
        ),
    )
}
pub(crate) fn append(
    ir: &mut FrontendIr,
    p: &Pattern,
    shared_fold: Option<u16>,
) -> Result<u16, ParseError> {
    let base =
        u16::try_from(ir.locals).map_err(|_| ParseError::new("RegExp local slot capacity"))?;
    let locals = ir
        .locals
        .checked_add(usize::from(H) + 2)
        .filter(|&n| n <= usize::from(u16::MAX) + 1)
        .ok_or_else(|| ParseError::new("RegExp local slot capacity"))?;
    let next = match ir.functions.iter().map(|f| f.index).max() {
        None => 0,
        Some(n) => n
            .checked_add(1)
            .ok_or_else(|| ParseError::new("RegExp function capacity"))?,
    };
    // A second ignore-case kernel reuses the realm fold table. Shifting that
    // existing function again would corrupt the case-sensitive matcher.
    let (fold, matcher) = if let Some(fold) = shared_fold {
        (fold, next)
    } else {
        (
            next,
            next.checked_add(1)
                .ok_or_else(|| ParseError::new("RegExp function capacity"))?,
        )
    };
    if shared_fold.is_none() {
        let pairs = include_str!("../../../tests/fixtures/regexp/unicode-3.0-es5.txt")
            .lines()
            .filter_map(|l| {
                let mut s = l.split_whitespace();
                if s.next() != Some("U") {
                    return None;
                }
                Some((
                    i64::from_str_radix(s.next().unwrap(), 16).unwrap(),
                    i64::from_str_radix(s.next().unwrap(), 16).unwrap(),
                ))
            })
            .collect::<Vec<_>>();
        declaration(
            ir,
            fold,
            &format!("__es5_regexp_{fold}_fold"),
            vec![H + 1],
            vec![T::Int],
            T::Int,
            vec![],
            folding(&pairs),
        );
    }
    let caplen = (2 * (p.captures + 1)) as i64;
    let state = caplen + 2 * p.repeats as i64;
    let width = state + 3;
    let array = T::Array(Box::new(T::Int));
    let mut body = Vec::new();
    for slot in 4..=H {
        let (schema, expr) = if [ST, CODE, RANGES, CAPS].contains(&slot) {
            (array.clone(), builtin(B::ArrayNew, vec![]))
        } else if [FAIL, PUSH, OK].contains(&slot) {
            (T::Bool, E::Bool(false))
        } else {
            (T::Int, n(0))
        };
        body.push(S::Let {
            index: slot,
            declared_schema: Some(schema),
            expr,
            line: 1,
        });
    }
    for row in &p.code {
        for &x in row {
            body.push(push(CODE, n(x)))
        }
    }
    for &x in &p.ranges {
        body.push(push(RANGES, n(x)))
    }
    body.extend([
        assign(LENGTH, len(SUBJECT)),
        assign(STATUS, n(-1)),
        assign(SEARCH, v(START)),
        assign(POS, v(START)),
        assign(PC, n(p.entry)),
        assign(SP, n(state)),
    ]);
    body.push(branch(
        or(
            or(lt(v(BUDGET), n(0)), lt(n(TRANSITION_LIMIT), v(BUDGET))),
            or(lt(v(LIMIT), n(0)), lt(n(SCRATCH_LIMIT), v(LIMIT))),
        ),
        vec![assign(STATUS, n(4))],
        vec![],
    ));
    body.push(branch(
        lt(v(START), n(0)),
        vec![assign(STATUS, n(4))],
        vec![],
    ));
    body.push(branch(
        and(running(), lt(v(LIMIT), n(state + caplen))),
        vec![assign(STATUS, n(3))],
        vec![],
    ));
    // Invalid-domain status 4 stays 4. A still-running call records that the
    // initial state plus full capture output fits the selected scratch limit.
    body.push(branch(running(), vec![assign(RESERVED, n(1))], vec![]));
    body.push(wh(
        and(running(), lt(v(I), n(state))),
        vec![tick(vec![push(ST, n(-1)), inc(I)])],
    ));
    body.push(assign(I, n(0)));
    body.push(wh(
        and(running(), lt(v(I), v(LENGTH))),
        vec![tick(vec![
            assign(X, read(SUBJECT, v(I))),
            branch(
                or(lt(v(X), n(0)), lt(n(65535), v(X))),
                vec![assign(STATUS, n(4))],
                vec![],
            ),
            inc(I),
        ])],
    ));
    body.push(branch(
        and(running(), lt(v(LENGTH), v(START))),
        vec![assign(STATUS, n(0))],
        vec![],
    ));
    body.push(branch(running(), vec![put(ST, n(0), v(SEARCH))], vec![]));
    let restore = |first: i64| {
        vec![
            assign(I, n(first)),
            wh(
                and(running(), lt(v(I), n(state))),
                vec![tick(vec![
                    put(ST, v(I), read(ST, add(add(v(SP), n(3)), v(I)))),
                    inc(I),
                ])],
            ),
        ]
    };
    let mut pop = vec![
        assign(SP, sub(v(SP), n(width))),
        assign(KIND, read(ST, v(SP))),
        assign(CONT, read(ST, add(v(SP), n(1)))),
        assign(POS, read(ST, add(v(SP), n(2)))),
    ];
    pop.extend(restore(0));
    pop.extend([assign(PC, v(CONT)), assign(FAIL, eq(v(KIND), n(1)))]);
    let new_search = vec![
        inc(SEARCH),
        branch(
            lt(v(LENGTH), v(SEARCH)),
            vec![assign(STATUS, n(0))],
            vec![
                assign(I, n(0)),
                wh(
                    and(running(), lt(v(I), n(state))),
                    vec![tick(vec![put(ST, v(I), n(-1)), inc(I)])],
                ),
                put(ST, n(0), v(SEARCH)),
                assign(POS, v(SEARCH)),
                assign(PC, n(p.entry)),
                assign(FAIL, E::Bool(false)),
            ],
        ),
    ];
    let fail = vec![branch(eq(v(SP), n(state)), new_search, pop)];
    let mut ops: Vec<(i64, Vec<S>)> = vec![
        (0, vec![put(ST, n(1), v(POS)), assign(STATUS, n(1))]),
        (
            1,
            vec![
                assign(OK, E::Bool(false)),
                branch(
                    lt(v(POS), v(LENGTH)),
                    vec![
                        assign(X, read(SUBJECT, v(POS))),
                        assign(I, v(A)),
                        assign(J, add(v(A), mul(v(C), n(2)))),
                        wh(
                            and(and(running(), lt(v(I), v(J))), not(v(OK))),
                            vec![tick(vec![
                                assign(
                                    OK,
                                    and(
                                        not(lt(v(X), read(RANGES, v(I)))),
                                        not(lt(read(RANGES, add(v(I), n(1))), v(X))),
                                    ),
                                ),
                                assign(I, add(v(I), n(2))),
                            ])],
                        ),
                    ],
                    vec![],
                ),
                branch(
                    v(OK),
                    vec![inc(POS), assign(PC, v(NEXT))],
                    vec![assign(FAIL, E::Bool(true))],
                ),
            ],
        ),
        (2, vec![put(ST, v(A), v(POS)), assign(PC, v(NEXT))]),
        (
            3,
            vec![
                assign(PUSH, E::Bool(true)),
                assign(PUSH_KIND, n(0)),
                assign(PUSH_PC, v(A)),
                assign(PC, v(NEXT)),
            ],
        ),
        (4, vec![assign(PC, v(NEXT))]),
    ];
    let beginning = if p.flags.multiline {
        or(
            eq(v(POS), n(0)),
            and(
                lt(n(0), v(POS)),
                line_terminator(read(SUBJECT, sub(v(POS), n(1)))),
            ),
        )
    } else {
        eq(v(POS), n(0))
    };
    ops.push((
        5,
        vec![branch(
            beginning,
            vec![assign(PC, v(NEXT))],
            vec![assign(FAIL, E::Bool(true))],
        )],
    ));
    let ending = if p.flags.multiline {
        or(
            eq(v(POS), v(LENGTH)),
            and(
                lt(v(POS), v(LENGTH)),
                line_terminator(read(SUBJECT, v(POS))),
            ),
        )
    } else {
        eq(v(POS), v(LENGTH))
    };
    ops.push((
        6,
        vec![branch(
            ending,
            vec![assign(PC, v(NEXT))],
            vec![assign(FAIL, E::Bool(true))],
        )],
    ));
    let boundary = not(eq(
        and(lt(n(0), v(POS)), word(read(SUBJECT, sub(v(POS), n(1))))),
        and(lt(v(POS), v(LENGTH)), word(read(SUBJECT, v(POS)))),
    ));
    ops.push((
        7,
        vec![branch(
            not(eq(boundary, eq(v(A), n(1)))),
            vec![assign(PC, v(NEXT))],
            vec![assign(FAIL, E::Bool(true))],
        )],
    ));
    let canon = |x: E| {
        if p.flags.ignore_case {
            call(fold, vec![x])
        } else {
            x
        }
    };
    ops.push((
        8,
        vec![
            assign(I, read(ST, v(A))),
            assign(J, read(ST, add(v(A), n(1)))),
            assign(OK, E::Bool(true)),
            branch(
                and(not(lt(v(I), n(0))), not(lt(v(J), n(0)))),
                vec![wh(
                    and(and(running(), lt(v(I), v(J))), v(OK)),
                    vec![tick(vec![branch(
                        lt(v(POS), v(LENGTH)),
                        vec![
                            assign(
                                OK,
                                eq(canon(read(SUBJECT, v(I))), canon(read(SUBJECT, v(POS)))),
                            ),
                            inc(POS),
                            inc(I),
                        ],
                        vec![assign(OK, E::Bool(false))],
                    )])],
                )],
                vec![],
            ),
            branch(
                v(OK),
                vec![assign(PC, v(NEXT))],
                vec![assign(FAIL, E::Bool(true))],
            ),
        ],
    ));
    ops.push((
        9,
        vec![
            assign(PUSH, E::Bool(true)),
            assign(PUSH_KIND, v(A)),
            assign(PUSH_PC, v(C)),
            assign(PC, v(NEXT)),
        ],
    ));
    let mut look = vec![
        assign(KIND, n(0)),
        wh(
            and(and(running(), lt(n(state), v(SP))), eq(v(KIND), n(0))),
            vec![tick(vec![
                assign(SP, sub(v(SP), n(width))),
                assign(KIND, read(ST, v(SP))),
            ])],
        ),
    ];
    let mut negative = restore(0);
    negative.push(assign(FAIL, E::Bool(true)));
    let mut positive = restore(caplen);
    positive.push(assign(PC, v(CONT)));
    // Exhaustion while searching for the assertion marker leaves SP at the
    // end of scratch. Do not dereference that unfinished pop operation.
    look.push(branch(
        running(),
        vec![
            assign(CONT, read(ST, add(v(SP), n(1)))),
            assign(POS, read(ST, add(v(SP), n(2)))),
            branch(eq(v(KIND), n(2)), negative, positive),
        ],
        vec![],
    ));
    ops.push((10, look));
    ops.push((11, vec![put(ST, v(A), n(0)), assign(PC, v(NEXT))]));
    ops.push((
        12,
        vec![
            assign(COUNT, read(ST, v(A))),
            branch(
                and(not(lt(v(D), n(0))), not(lt(v(COUNT), v(D)))),
                vec![assign(PC, v(G))],
                vec![branch(
                    lt(v(COUNT), v(C)),
                    vec![assign(PC, v(NEXT))],
                    vec![
                        assign(PUSH, E::Bool(true)),
                        assign(PUSH_KIND, n(0)),
                        branch(
                            eq(v(F), n(1)),
                            vec![assign(PUSH_PC, v(G)), assign(PC, v(NEXT))],
                            vec![assign(PUSH_PC, v(NEXT)), assign(PC, v(G))],
                        ),
                    ],
                )],
            ),
        ],
    ));
    ops.push((
        13,
        vec![
            assign(COUNT, read(ST, v(A))),
            branch(
                and(
                    eq(v(POS), read(ST, add(v(A), n(1)))),
                    not(lt(v(COUNT), v(D))),
                ),
                vec![assign(FAIL, E::Bool(true))],
                vec![put(ST, v(A), add(v(COUNT), n(1))), assign(PC, v(C))],
            ),
        ],
    ));
    ops.push((
        14,
        vec![
            assign(I, v(A)),
            wh(
                and(running(), lt(v(I), v(C))),
                vec![tick(vec![put(ST, v(I), n(-1)), inc(I)])],
            ),
            put(ST, add(v(D), n(1)), v(POS)),
            assign(PC, v(NEXT)),
        ],
    ));
    fn dispatch(ops: &[(i64, Vec<S>)]) -> Vec<S> {
        if ops.is_empty() {
            return vec![assign(STATUS, n(4))];
        }
        let m = ops.len() / 2;
        vec![branch(
            eq(v(OP), n(ops[m].0)),
            ops[m].1.clone(),
            vec![branch(
                lt(v(OP), n(ops[m].0)),
                dispatch(&ops[..m]),
                dispatch(&ops[m + 1..]),
            )],
        )]
    }
    let mut execute = vec![assign(H, mul(v(PC), n(10))), assign(OP, read(CODE, v(H)))];
    for (slot, offset) in [(A, 1), (C, 2), (D, 3), (F, 4), (G, 5), (NEXT, 9)] {
        execute.push(assign(slot, read(CODE, add(v(H), n(offset)))))
    }
    execute.extend(dispatch(&ops));
    let push_frame = vec![
        branch(
            lt(v(LIMIT), add(add(v(SP), n(width)), n(caplen))),
            vec![assign(STATUS, n(3))],
            vec![
                write(v(SP), v(PUSH_KIND)),
                write(add(v(SP), n(1)), v(PUSH_PC)),
                write(add(v(SP), n(2)), v(POS)),
                assign(I, n(0)),
                wh(
                    and(running(), lt(v(I), n(state))),
                    vec![tick(vec![
                        write(add(add(v(SP), n(3)), v(I)), read(ST, v(I))),
                        inc(I),
                    ])],
                ),
                assign(SP, add(v(SP), n(width))),
            ],
        ),
        assign(PUSH, E::Bool(false)),
    ];
    body.push(wh(
        running(),
        vec![tick(vec![
            branch(v(FAIL), fail, execute),
            branch(and(running(), v(PUSH)), push_frame, vec![]),
        ])],
    ));
    // Capture output counts in mutable scratch high water. Emit the full caplen
    // pairs only when that reservation was admitted, input stayed valid, and
    // actual ST high water plus those cells still fits the original limit.
    // Invalid input and a refused reservation keep their status and an empty
    // captures array; they are not rewritten as match or no-match.
    body.push(assign(I, n(0)));
    body.push(wh(
        and(
            and(
                and(eq(v(RESERVED), n(1)), not(eq(v(STATUS), n(4)))),
                not(lt(v(LIMIT), add(len(ST), n(caplen)))),
            ),
            lt(v(I), n(caplen)),
        ),
        vec![
            branch(
                eq(v(STATUS), n(1)),
                vec![push(CAPS, read(ST, v(I)))],
                vec![push(CAPS, n(-1))],
            ),
            inc(I),
        ],
    ));
    let name = "__Es5RegExpKernelResult";
    let fields = [
        ("status", T::Int),
        ("start", T::Int),
        ("end", T::Int),
        ("search_start", T::Int),
        ("transitions", T::Int),
        ("captures", array.clone()),
    ];
    ir.struct_schemas.insert(
        name.into(),
        StructDecl {
            name: name.into(),
            type_params: vec![],
            body_schema: T::Object(fields.into_iter().map(|(k, v)| (k.into(), v)).collect()),
            origin: StructDeclOrigin::Guest,
        },
    );
    let matched = |a: E| E::IfElse {
        condition: Box::new(eq(v(STATUS), n(1))),
        then_expr: Box::new(a),
        else_expr: Box::new(n(-1)),
    };
    let result = [
        ("status", v(STATUS)),
        ("start", matched(v(SEARCH))),
        ("end", matched(v(POS))),
        ("search_start", v(START)),
        ("transitions", v(SPENT)),
        ("captures", v(CAPS)),
    ]
    .into_iter()
    .fold(builtin(B::MapNew, vec![]), |r, (k, x)| {
        builtin(B::Set, vec![r, E::String(k.into()), x])
    });
    declaration(
        ir,
        matcher,
        &format!("__es5_regexp_{matcher}_kernel"),
        vec![SUBJECT, START, BUDGET, LIMIT],
        vec![array, T::Int, T::Int, T::Int],
        T::Named(name.into(), vec![]),
        body,
        result,
    );
    // Relocate only our finite generated trees, never caller IR. Their maximum
    // nesting is fixed by this emitter and the logarithmic fixed fold table.
    fn shift_expr(e: &mut E, base: u16) {
        match e {
            E::Var(i) => *i += base,
            E::Call(_, _, args, _, _) => {
                for a in args {
                    shift_expr(a, base);
                }
            }
            E::Borrow(e) | E::Not(e) => shift_expr(e, base),
            E::Add(a, b)
            | E::Sub(a, b)
            | E::Mul(a, b)
            | E::Eq(a, b)
            | E::Lt(a, b)
            | E::And(a, b)
            | E::Or(a, b) => {
                shift_expr(a, base);
                shift_expr(b, base);
            }
            E::IfElse {
                condition,
                then_expr,
                else_expr,
            } => {
                shift_expr(condition, base);
                shift_expr(then_expr, base);
                shift_expr(else_expr, base);
            }
            E::Int(_) | E::Bool(_) | E::String(_) => {}
            _ => unreachable!("expression not emitted by RegExp kernel"),
        }
    }
    fn shift_stmts(stmts: &mut [S], base: u16) {
        for s in stmts {
            match s {
                S::Let { index, expr, .. } | S::Assign { index, expr, .. } => {
                    *index += base;
                    shift_expr(expr, base);
                }
                S::IfElse {
                    condition,
                    then_branch,
                    else_branch,
                    ..
                } => {
                    shift_expr(condition, base);
                    shift_stmts(then_branch, base);
                    shift_stmts(else_branch, base);
                }
                S::While {
                    condition, body, ..
                } => {
                    shift_expr(condition, base);
                    shift_stmts(body, base);
                }
                _ => unreachable!("statement not emitted by RegExp kernel"),
            }
        }
    }
    let mut shift = vec![matcher];
    if shared_fold.is_none() {
        shift.insert(0, fold);
    }
    for index in shift {
        let implementation = ir.function_impls.get_mut(&index).unwrap();
        for slot in &mut implementation.param_slots {
            *slot += base;
        }
        shift_stmts(&mut implementation.body_stmts, base);
        shift_expr(&mut implementation.body_expr, base);
    }
    ir.locals = locals;
    Ok(matcher)
}

/// The public `/a/.test` and `/a/.exec` slice: one completed-IR matcher, one
/// private value helper per admitted literal, and one dispatch adapter.
///
/// The literal value is a Kind-RegExp object with no own row. Its private
/// prototype carries the real `test` and `exec` data rows next to the branded
/// source/flags accessors, so the unchanged ordinary Get finds the real
/// function node through the prototype chain and the unchanged guest call
/// machinery dispatches it, exactly like the inherited `Date.prototype.valueOf`
/// row. Each method function keeps its own non-enumerable `length` row so
/// `r.test.length`/`r.exec.length` are the admitted arity. No intrinsic object
/// is installed: every admitted literal allocates its own methods, prototype
/// and keys in the caller's root frame, like the admitted `new Date(0)`. The
/// returned index is the kernel `append_matcher` actually appended, and the
/// caller records it so the gated `String.prototype.search` row calls that
/// exact function instead of recomputing it from `test_index`.
pub(crate) fn extra_regexp_marker(idx: usize, flags: &str) -> i64 {
    let slot = (idx as i64) + 1;
    let flag_code = match flags {
        "" | "m" => 0,
        "g" => 1,
        "i" => 2,
        _ => unreachable!("validated regexp flag"),
    };
    slot * 4 + flag_code
}

/// Predicate: `marker_expr` is an admitted non-global string-op marker
/// (`0.0`, plus every extra `""`/`"m"`/`"i"` literal marker; canonical
/// `/a/i` marker `2.0` stays outside `marker_is_nonglobal`).
pub(crate) fn marker_is_nonglobal(marker_expr: E, extra_literals: &[RegexpLiteral]) -> E {
    let mut expr = obj::eq(marker_expr.clone(), E::Float(0.0));
    for (idx, literal) in extra_literals.iter().enumerate() {
        if matches!(literal.flags, "" | "m" | "i") {
            let m = extra_regexp_marker(idx, literal.flags) as f64;
            expr = obj::or(expr, obj::eq(marker_expr.clone(), E::Float(m)));
        }
    }
    expr
}

/// Predicate: `marker_expr` is an admitted global marker (`1.0`, plus every
/// extra `"g"` literal marker).
pub(crate) fn marker_is_global(marker_expr: E, extra_literals: &[RegexpLiteral]) -> E {
    let mut expr = obj::eq(marker_expr.clone(), E::Float(1.0));
    for (idx, literal) in extra_literals.iter().enumerate() {
        if literal.flags == "g" {
            let m = extra_regexp_marker(idx, literal.flags) as f64;
            expr = obj::or(expr, obj::eq(marker_expr.clone(), E::Float(m)));
        }
    }
    expr
}

/// Predicate: `marker_expr` is an admitted non-global marker including `i`
/// (used by the `lastIndex` setter where the 3-entry environment admits
/// `""`, `"m"`, and `"i"`).
pub(crate) fn marker_is_non_global_any(
    marker_expr: E,
    needs_ignore: bool,
    extra_literals: &[RegexpLiteral],
) -> E {
    let mut expr = obj::eq(marker_expr.clone(), E::Float(0.0));
    if needs_ignore {
        expr = obj::or(expr, obj::eq(marker_expr.clone(), E::Float(2.0)));
    }
    for (idx, literal) in extra_literals.iter().enumerate() {
        if literal.flags != "g" {
            let m = extra_regexp_marker(idx, literal.flags) as f64;
            expr = obj::or(expr, obj::eq(marker_expr.clone(), E::Float(m)));
        }
    }
    expr
}

/// Dispatch to the right compiled regexp matcher kernel for `marker_var`.
/// When `extra_literals` is empty or `marker_var` is `None`, emits the single
/// `call(default_matcher, ...)` without any branch.
pub(crate) fn dispatch_regexp_matcher(
    default_matcher: u16,
    extra_base: u16,
    extra_literals: &[RegexpLiteral],
    marker_var: Option<u16>,
    units: E,
    start: E,
) -> E {
    let call_one = |m: u16| {
        obj::call(
            m,
            vec![
                units.clone(),
                start.clone(),
                obj::int(TRANSITION_LIMIT),
                obj::int(SCRATCH_LIMIT),
            ],
        )
    };
    let Some(marker_var) = marker_var else {
        return call_one(default_matcher);
    };
    if extra_literals.is_empty() {
        return call_one(default_matcher);
    }
    let mut expr = call_one(default_matcher);
    for (idx, literal) in extra_literals.iter().enumerate().rev() {
        let marker = extra_regexp_marker(idx, literal.flags) as f64;
        let extra_matcher = extra_base + (idx as u16) * 2;
        expr = obj::choose(
            obj::eq(obj::var(marker_var), E::Float(marker)),
            call_one(extra_matcher),
            expr,
        );
    }
    expr
}

pub(crate) fn append_test_support(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    value_index: u16,
    test_index: u16,
    h: obj::ObjectHelpers,
) -> Result<u16, ParseError> {
    let to_units = lower
        .utf16_units_helper()
        .ok_or_else(|| lower.error(span, "the admitted regexp test requires the UTF-16 bridge"))?;
    // The kernel reserves its own locals from the completed-IR high-water
    // mark, so both slot bounds must agree before and after it is appended.
    lower.reserve_private_locals(ir, span)?;
    let matcher = match super::super::regexp_lowering::append_matcher(ir, &[97u16], "", None) {
        Ok(matcher) => matcher,
        Err(error) => {
            return Err(lower.error(span, &format!("RegExp test kernel: {error}")));
        }
    };
    lower.reserve_private_locals(ir, span)?;
    // The realm's one `/a/` kernel is the shared specialisation both the
    // literal's `test` adapter and the gated `String.prototype.search` row
    // call. The private value helper takes the next index and the adapter
    // after it, so the kernel is exactly two below the test adapter; this
    // lowering-time check proves the contiguous window the helper reservation
    // relies on, while the actual returned index is handed to the caller.
    debug_assert_eq!(matcher.checked_add(2), Some(test_index));
    append_test_adapter(
        lower,
        ir,
        carrier_schema,
        span,
        stmts,
        test_index,
        matcher,
        to_units,
        h,
    )?;
    append_test_value(
        lower,
        ir,
        carrier_schema,
        span,
        stmts,
        value_index,
        "__compat_es5_regexp_test_value",
        "a",
        "",
        0,
    )?;
    Ok(matcher)
}

/// Test, exec and branded metadata adapters for the admitted non-global /a/
/// value.
///
/// The function is found by the unchanged ordinary Get on the object the one
/// admitted `/a/` literal returned, so no member name is special-cased in the
/// lowerer. The adapter is handed the actual callee the dispatch already
/// captured, because evaluating the argument may add or overwrite the
/// receiver's own rows; it never re-reads a row to rediscover the method.
/// Only the admitted shape succeeds: a first actual that is a String, a
/// missing or explicit `undefined` actual replaced by `"undefined"`, a
/// `null` replaced by `"null"`, a Boolean replaced by `"true"`/`"false"`,
/// a Number replaced by the accepted managed decimal String, or an Object
/// converted by String-hint ToString (`toString`, then `valueOf`) before the
/// global `lastIndex` read and the bridge. Later actuals are ignored, not
/// coerced. A callee
/// that is the function node carrying one of the
/// admitted codes on the function prototype chain. The String's UTF-16 units
/// come from the existing managed bridge and the real guest kernel decides the
/// match: `test` publishes the Boolean completion, `exec` publishes the real
/// Array result through the same adapter.
/// The code and the method value alone are copyable, so that captured
/// function must carry a private environment pair naming the original
/// owner. Public `test`/`exec` authenticate the callee and accept any receiver
/// with the private `KIND_REGEXP` brand; the receiver's own marker selects the
/// global or non-global arm. The metadata and `lastIndex` getter paths keep
/// the stricter owner comparison. A copied method on a plain receiver still
/// fails the brand and keeps the managed TypeError.
/// Status 1 is the match, status 0 the non-match, and the resource or domain
/// statuses 2..4 raise the managed TypeError: they are never reported as a
/// non-match. Everything else -- a borrowed function, an ordinary object
/// receiver, or a foreign callee -- keeps that same TypeError. A missing or
/// explicit `undefined` first actual is the literal String `"undefined"`.
fn append_test_adapter(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    index: u16,
    matcher: u16,
    to_units: u16,
    objects: obj::ObjectHelpers,
) -> Result<(), ParseError> {
    let c = lower.slot(span)?;
    let code = lower.slot(span)?;
    let receiver = lower.slot(span)?;
    let args = lower.slot(span)?;
    // The boxed function the dispatch resolved by ordinary Get. This private
    // adapter signature extends by one argument; the public dispatch ABI
    // stays the same four parameters.
    let callee = lower.slot(span)?;
    let heap = lower.heap_ref(span)?.helpers;
    let intrinsic = lower.intrinsics.expect("intrinsics");
    let number_string = lower.number_string_managed();
    let mut e = obj::Emit::new(lower, span, c)?;
    let l = e.line;
    let sp = e.lower.ir_span(span);
    let out = e.temp(
        value::logical_result_schema(),
        value::result_ok(value::completion_normal(), sp),
    )?;
    let frame = e.integer()?;
    let count = e.integer()?;
    let function_base = e.integer()?;
    let env_slot = e.integer()?;
    let env_generation = e.integer()?;
    let env_base = e.integer()?;
    let env_count = e.integer()?;
    let env_entry = e.integer()?;
    let env_tag = e.integer()?;
    let error = e.boxed()?;
    let string = e.boxed()?;
    let units = e.temp(
        T::Array(Box::new(T::Int)),
        obj::call(B::ArrayNew.call_index(), vec![]),
    )?;
    let kernel = e.lower.slot(span)?;
    let mut body = vec![assert_stmt(
        obj::or(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_TEST_CODE),
            ),
            obj::or(
                obj::eq(
                    obj::var(code),
                    obj::int(super::intrinsics::REGEXP_EXEC_CODE),
                ),
                obj::or(
                    obj::eq(
                        obj::var(code),
                        obj::int(super::intrinsics::REGEXP_SOURCE_GET_CODE),
                    ),
                    obj::or(
                        obj::eq(
                            obj::var(code),
                            obj::int(super::intrinsics::REGEXP_FLAGS_GET_CODE),
                        ),
                        obj::eq(
                            obj::var(code),
                            obj::int(super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
                        ),
                    ),
                ),
            ),
        ),
        l,
    )];
    body.push(obj::assign(
        frame,
        obj::call(heap.root_enter, vec![obj::var(c), obj::int(6)]),
        l,
    ));
    body.push(e.root(obj::var(frame), obj::int(0), obj::var(receiver))?);
    // The captured callee is rooted for the whole adapter: the caller may
    // already have overwritten or extended the receiver's own rows while
    // evaluating the argument, so this function is no longer discoverable
    // from the receiver and must not be re-read from those mutable rows.
    body.push(e.root(obj::var(frame), obj::int(3), obj::var(callee))?);
    // Fixed Micro ToString(undefined) is this one literal. Entry 4 holds it
    // for the adapter; argument_arm copies it into the string local when the
    // first actual is missing or explicit undefined. Execution of a real
    // String actual leaves entry 4 unused; exec success may later reuse it
    // for its Array.
    let undefined_literal = super::intrinsics::string(&mut e, "undefined", frame, 4, &mut body)?;
    let fail = vec![
        obj::assign(error, obj::call(intrinsic.type_error, vec![obj::var(c)]), l),
        e.root(obj::var(frame), obj::int(1), obj::var(error))?,
        obj::assign(out, value::result_err(obj::var(error), sp), l),
    ];
    // The captured callee is authenticated instead of the receiver's current
    // rows. It is the function node this literal published -- kind and
    // dispatch code -- and its own checked environment pair must name a
    // `KIND_ENVIRONMENT` record whose first Object entry names the actual
    // receiver's slot and generation. An argument that adds or overwrites
    // receiver rows therefore cannot break the brand, and a copied method on
    // an ordinary receiver still fails the owner identity check.
    let receiver_base = e.integer()?;
    let is_global = e.boolean()?;
    // Marker 2 is the admitted `/a/i` instance. Absent unless that literal
    // was admitted, so a program that never spells `i` keeps this adapter.
    let is_ignore = if objects.regexp_ignore_matcher != 0 {
        Some(e.boolean()?)
    } else {
        None
    };
    let extra_literals: Vec<RegexpLiteral> =
        e.lower.extra_regexp_literals.borrow().clone();
    let receiver_marker = if !extra_literals.is_empty() {
        Some(e.temp(T::Float, E::Float(0.0))?)
    } else {
        None
    };
    let extra_dispatch = (objects.regexp_extra_base, extra_literals.as_slice(), receiver_marker);
    let mut stored = vec![obj::assign(function_base, e.base(obj::var(callee)), l)];
    let test_match = vec![obj::assign(
        out,
        value::result_ok(value::completion_return(value::boolean(E::Bool(true))), sp),
        l,
    )];
    let test_miss = vec![obj::assign(
        out,
        value::result_ok(value::completion_return(value::boolean(E::Bool(false))), sp),
        l,
    )];
    let matched = argument_arm(
        &mut e,
        frame,
        args,
        count,
        string,
        undefined_literal,
        out,
        units,
        kernel,
        matcher,
        extra_dispatch,
        to_units,
        number_string,
        callee,
        objects.key_string,
        sp,
        &fail,
        obj::int(0),
        None,
        None,
        test_match.clone(),
        test_miss.clone(),
    )?;
    let matched_ignore = if objects.regexp_ignore_matcher != 0 {
        argument_arm(
            &mut e,
            frame,
            args,
            count,
            string,
            undefined_literal,
            out,
            units,
            kernel,
            objects.regexp_ignore_matcher,
            (0, &[], None),
            to_units,
            number_string,
            callee,
            objects.key_string,
            sp,
            &fail,
            obj::int(0),
            None,
            None,
            test_match.clone(),
            test_miss.clone(),
        )?
    } else {
        Vec::new()
    };
    // Slots stay here so the global start local is not renumbered. The read
    // itself is inside `argument_arm`, after args[0] ToString and only on the
    // non-failed path. `receiver_base` is still the getter's integer local;
    // the search re-derives into it only after conversion.
    let global_value = e.temp(T::Float, E::Float(0.0))?;
    let global_start = e.integer()?;
    let global_read = Some((
        receiver,
        layout::REGEXP_LASTINDEX_OFFSET,
        receiver_base,
        global_value,
        global_start,
    ));
    let matched_global = argument_arm(
        &mut e,
        frame,
        args,
        count,
        string,
        undefined_literal,
        out,
        units,
        kernel,
        matcher,
        extra_dispatch,
        to_units,
        number_string,
        callee,
        objects.key_string,
        sp,
        &fail,
        obj::int(0),
        global_read,
        Some((receiver, layout::REGEXP_LASTINDEX_OFFSET)),
        test_match,
        test_miss,
    )?;
    // Exec shares the same adapter, matcher, first-actual evaluation, owner/env
    // authentication and fail vector. Its outcome statements publish the real
    // Array (or `null`). The global variant asks `argument_arm` to read
    // `lastIndex` after ToString; the state write stays in the builders, after
    // the complete result exists.
    let exec_nong_match = append_exec_success(
        &mut e, frame, c, receiver, string, units, kernel, objects, false, out, sp,
    )?;
    let exec_nong_miss = append_exec_miss(&mut e, receiver, false, out, sp)?;
    let exec_nong = argument_arm(
        &mut e,
        frame,
        args,
        count,
        string,
        undefined_literal,
        out,
        units,
        kernel,
        matcher,
        extra_dispatch,
        to_units,
        number_string,
        callee,
        objects.key_string,
        sp,
        &fail,
        obj::int(0),
        None,
        None,
        exec_nong_match.clone(),
        exec_nong_miss.clone(),
    )?;
    let exec_ignore = if objects.regexp_ignore_matcher != 0 {
        argument_arm(
            &mut e,
            frame,
            args,
            count,
            string,
            undefined_literal,
            out,
            units,
            kernel,
            objects.regexp_ignore_matcher,
            (0, &[], None),
            to_units,
            number_string,
            callee,
            objects.key_string,
            sp,
            &fail,
            obj::int(0),
            None,
            None,
            exec_nong_match,
            exec_nong_miss,
        )?
    } else {
        Vec::new()
    };
    let exec_global_match = append_exec_success(
        &mut e, frame, c, receiver, string, units, kernel, objects, true, out, sp,
    )?;
    let exec_global_miss = append_exec_miss(&mut e, receiver, true, out, sp)?;
    let exec_global = argument_arm(
        &mut e,
        frame,
        args,
        count,
        string,
        undefined_literal,
        out,
        units,
        kernel,
        matcher,
        extra_dispatch,
        to_units,
        number_string,
        callee,
        objects.key_string,
        sp,
        &fail,
        obj::int(0),
        global_read,
        None,
        exec_global_match,
        exec_global_miss,
    )?;
    // The function node's own private environment pair names the single
    // KIND_ENVIRONMENT record the literal's value helper published, and that
    // record's first boxed entry names the owner object's slot and generation.
    // A copied method keeps this same function node, so a receiver that only
    // copies the public key row and method still fails this identity check.
    let mut record = vec![
        obj::assign(
            env_slot,
            e.decoded(obj::add(obj::var(function_base), obj::int(6))),
            l,
        ),
        obj::assign(
            env_generation,
            e.generation(obj::add(obj::var(function_base), obj::int(7))),
            l,
        ),
    ];
    let mut owner = vec![
        obj::assign(
            env_count,
            e.decoded(obj::add(obj::var(env_base), obj::int(2))),
            l,
        ),
        obj::assign(
            env_entry,
            obj::add(obj::var(env_base), obj::int(layout::ENV_HEADER_CELLS)),
            l,
        ),
        obj::assign(env_tag, e.decoded(obj::var(env_entry)), l),
    ];
    let metadata_entry = e.integer()?;
    let metadata_base = e.integer()?;
    // KIND_REGEXP is published for the closed `/a/` and `/a/g` domain. Its
    // immutable source and flags are real managed Strings in the private
    // environment, and the global marker is a private scalar cell. Metadata
    // accessors accept any receiver in this brand; the test method retains its
    // narrower captured-owner contract.
    let metadata = vec![
        obj::assign(
            metadata_entry,
            obj::add(obj::var(env_entry), obj::int(layout::ENV_CELLS_PER_ENTRY)),
            l,
        ),
        obj::branch(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_FLAGS_GET_CODE),
            ),
            vec![obj::assign(
                metadata_entry,
                obj::add(
                    obj::var(metadata_entry),
                    obj::int(layout::ENV_CELLS_PER_ENTRY),
                ),
                l,
            )],
            vec![],
            l,
        ),
        obj::branch(
            obj::eq(e.decoded(obj::var(metadata_entry)), obj::int(value::STRING)),
            vec![
                obj::assign(
                    string,
                    value::dynamic_value(
                        obj::int(value::STRING),
                        E::Float(0.0),
                        E::Bool(false),
                        e.decoded(obj::add(obj::var(metadata_entry), obj::int(3))),
                        e.generation(obj::add(obj::var(metadata_entry), obj::int(4))),
                    ),
                    l,
                ),
                obj::assign(metadata_base, e.base(obj::var(string)), l),
                obj::branch(
                    obj::eq(
                        e.decoded(obj::var(metadata_base)),
                        obj::int(layout::KIND_STRING),
                    ),
                    vec![obj::assign(
                        out,
                        value::result_ok(value::completion_return(obj::var(string)), sp),
                        l,
                    )],
                    fail.clone(),
                    l,
                ),
            ],
            fail.clone(),
            l,
        ),
    ];
    // `test` is receiver-branded. A method copied from `/a/` may be called
    // with another admitted regexp as `this`; the receiver's own marker
    // selects the global or non-global arm. Ordinary objects fail the
    // KIND_REGEXP check before this point.
    let test = vec![obj::branch(
        obj::var(is_global),
        matched_global.clone(),
        matched.clone(),
        l,
    )];
    let global_test = test.clone();
    // Code 363 returns the receiver's own private scalar; the environment only
    // authenticates the callable and its global marker, exactly like the
    // reference getter, which never converts and never returns metadata.
    let getter = vec![
        obj::assign(receiver_base, e.base(obj::var(receiver)), l),
        obj::assign(
            out,
            value::result_ok(
                value::completion_return(value::number(e.read(obj::add(
                    obj::var(receiver_base),
                    obj::int(layout::REGEXP_LASTINDEX_OFFSET),
                )))),
                sp,
            ),
            l,
        ),
    ];
    let nong_getter = getter.clone();
    let global_arm = vec![obj::branch(
        obj::eq(
            obj::var(code),
            obj::int(super::intrinsics::REGEXP_TEST_CODE),
        ),
        global_test,
        vec![obj::branch(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_EXEC_CODE),
            ),
            exec_global,
            vec![obj::branch(
                obj::or(
                    obj::eq(
                        obj::var(code),
                        obj::int(super::intrinsics::REGEXP_SOURCE_GET_CODE),
                    ),
                    obj::eq(
                        obj::var(code),
                        obj::int(super::intrinsics::REGEXP_FLAGS_GET_CODE),
                    ),
                ),
                metadata.clone(),
                vec![obj::branch(
                    obj::eq(
                        obj::var(code),
                        obj::int(super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
                    ),
                    getter,
                    fail.clone(),
                    l,
                )],
                l,
            )],
            l,
        )],
        l,
    )];
    // The public test method is receiver-branded. The receiver's own
    // `KIND_REGEXP` header and global marker choose the non-global or global
    // arm; the captured callee's environment is still authenticated below.
    let ignore_arm = if is_ignore.is_some() {
        vec![obj::branch(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_TEST_CODE),
            ),
            matched_ignore,
            vec![obj::branch(
                obj::eq(
                    obj::var(code),
                    obj::int(super::intrinsics::REGEXP_EXEC_CODE),
                ),
                exec_ignore,
                vec![obj::branch(
                    obj::eq(
                        obj::var(code),
                        obj::int(super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
                    ),
                    nong_getter.clone(),
                    metadata.clone(),
                    l,
                )],
                l,
            )],
            l,
        )]
    } else {
        Vec::new()
    };
    let nong_arm = vec![obj::branch(
        obj::eq(
            obj::var(code),
            obj::int(super::intrinsics::REGEXP_TEST_CODE),
        ),
        test,
        vec![obj::branch(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_EXEC_CODE),
            ),
            exec_nong,
            vec![obj::branch(
                obj::eq(
                    obj::var(code),
                    obj::int(super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
                ),
                nong_getter,
                metadata.clone(),
                l,
            )],
            l,
        )],
        l,
    )];
    // Public `test`/`exec` accept another branded receiver; the other
    // regexp-protocol arms keep the exact owner-environment shape that the
    // locked getter/setter contracts require.
    let marker_entry = obj::add(
        obj::var(env_entry),
        obj::int(3 * layout::ENV_CELLS_PER_ENTRY),
    );
    owner.push(obj::branch(
        obj::or(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_TEST_CODE),
            ),
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_EXEC_CODE),
            ),
        ),
        if let Some(is_ignore) = is_ignore {
            vec![obj::branch(
                obj::var(is_ignore),
                ignore_arm,
                vec![obj::branch(
                    obj::var(is_global),
                    global_arm.clone(),
                    nong_arm.clone(),
                    l,
                )],
                l,
            )]
        } else {
            vec![obj::branch(
                obj::var(is_global),
                global_arm.clone(),
                nong_arm.clone(),
                l,
            )]
        },
        vec![obj::branch(
            obj::and(
                obj::eq(obj::var(env_count), obj::int(3)),
                obj::and(
                    obj::eq(obj::var(env_tag), obj::int(value::OBJECT)),
                    obj::not(obj::var(is_global)),
                ),
            ),
            nong_arm,
            vec![obj::branch(
                obj::and(
                    obj::eq(obj::var(env_count), obj::int(4)),
                    obj::and(
                        obj::eq(obj::var(env_tag), obj::int(value::OBJECT)),
                        obj::and(
                            obj::var(is_global),
                            obj::and(
                                obj::eq(e.decoded(marker_entry.clone()), obj::int(value::NUMBER)),
                                obj::eq(e.read(obj::add(marker_entry, obj::int(1))), E::Float(1.0)),
                            ),
                        ),
                    ),
                ),
                global_arm,
                fail.clone(),
                l,
            )],
            l,
        )],
        l,
    ));
    // The environment pair is only dereferenced once it is a live nonzero edge,
    // and the record kind and reserved header cells are checked before its
    // count and entry are read. Any mismatch keeps the managed TypeError, so a
    // foreign function never reaches an internal assertion.
    record.push(obj::branch(
        obj::and(
            obj::not(obj::eq(obj::var(env_generation), obj::int(0))),
            obj::and(
                obj::not(obj::lt(obj::var(env_slot), obj::int(0))),
                obj::lt(obj::var(env_slot), obj::int(layout::MAX_SLOTS)),
            ),
        ),
        vec![
            obj::assign(
                env_base,
                obj::call(
                    heap.checked_base,
                    vec![obj::var(c), obj::var(env_slot), obj::var(env_generation)],
                ),
                l,
            ),
            obj::branch(
                obj::and(
                    obj::eq(
                        e.decoded(obj::var(env_base)),
                        obj::int(layout::KIND_ENVIRONMENT),
                    ),
                    obj::and(
                        obj::eq(
                            e.decoded(obj::add(obj::var(env_base), obj::int(3))),
                            obj::int(0),
                        ),
                        obj::eq(
                            e.generation(obj::add(obj::var(env_base), obj::int(4))),
                            obj::int(0),
                        ),
                    ),
                ),
                owner,
                fail.clone(),
                l,
            ),
        ],
        fail.clone(),
        l,
    ));
    stored.push(obj::branch(
        obj::and(
            obj::eq(
                e.decoded(obj::var(function_base)),
                obj::int(layout::KIND_FUNCTION),
            ),
            obj::eq(
                e.decoded(obj::add(obj::var(function_base), obj::int(5))),
                obj::var(code),
            ),
        ),
        record,
        fail.clone(),
        l,
    ));
    // The callee value is tag-checked before its base is read, so anything
    // that is not an object keeps the managed TypeError instead of failing an
    // internal assertion. Its kind and code are then read inside the function
    // layout before the private environment pair is dereferenced.
    body.push(obj::branch(
        obj::tag_is(obj::var(receiver), value::OBJECT),
        vec![
            obj::assign(receiver_base, e.base(obj::var(receiver)), l),
            obj::branch(
                obj::eq(
                    e.decoded(obj::var(receiver_base)),
                    obj::int(layout::KIND_REGEXP),
                ),
                {
                    let marker_read = e.read(obj::add(
                        obj::var(receiver_base),
                        obj::int(layout::REGEXP_GLOBAL_OFFSET),
                    ));
                    let mut reads = vec![obj::assign(
                        is_global,
                        marker_is_global(marker_read.clone(), &extra_literals),
                        l,
                    )];
                    if let Some(is_ignore) = is_ignore {
                        reads.push(obj::assign(
                            is_ignore,
                            obj::eq(marker_read.clone(), E::Float(2.0)),
                            l,
                        ));
                    }
                    if let Some(rm) = receiver_marker {
                        reads.push(obj::assign(rm, marker_read, l));
                    }
                    reads.push(obj::branch(
                        obj::tag_is(obj::var(callee), value::OBJECT),
                        stored,
                        fail.clone(),
                        l,
                    ));
                    reads
                },
                fail.clone(),
                l,
            ),
        ],
        fail,
        l,
    ));
    body.push(e.effect(heap.root_leave, vec![obj::var(c), obj::var(frame)])?);
    let body = e.finish(body);
    obj::declare(
        ir,
        stmts,
        "__compat_es5_regexp_test",
        index,
        vec![c, code, receiver, args, callee],
        vec![
            carrier_schema.clone(),
            T::Int,
            value::schema(),
            T::Array(Box::new(value::schema())),
            value::schema(),
        ],
        value::logical_result_schema(),
        body,
        obj::var(out),
        l,
    );
    Ok(())
}

/// A missing or explicit `undefined` first actual is the literal String
/// `"undefined"`. A present `null` is the literal `"null"`, and a present
/// boolean is `"true"` or `"false"`. A present Number is the accepted managed
/// decimal String. An Object is String-hint ToString of args[0] only: the
/// existing `key_string` helper runs before the UTF-16 bridge, and its exact
/// thrown payload is the adapter result. Extra actuals are ignored. The argument
/// container is read through the existing Array Get, the String is rooted
/// before the bridge allocates, and only the kernel's own status decides
/// true/false. A global arm passes `Some((receiver, lastIndexOffset, base,
/// value, start))` and `int(0)`: after object/String conversion, and only when
/// that conversion did not fail, the arm re-derives `base` from the rooted
/// receiver, clamps a negative cell to zero, and stores the exact int in
/// `start` for the kernel. A non-global arm passes `None` and `int(0)`. The
/// same cell is written back on success (UTF-16 end) or failure (zero) only
/// when `writeback` is set; `exec` writes from its own builders instead.
#[allow(clippy::too_many_arguments)] // Mirrors the typed adapter's live locals.
fn argument_arm(
    e: &mut obj::Emit<'_, '_>,
    frame: u16,
    args: u16,
    count: u16,
    string: u16,
    undefined_literal: u16,
    out: u16,
    units: u16,
    kernel: u16,
    matcher: u16,
    extra_dispatch: (u16, &[RegexpLiteral], Option<u16>),
    to_units: u16,
    number_string: u16,
    callee: u16,
    key_string: u16,
    sp: vm::Span,
    fail: &[S],
    start: E,
    global: Option<(u16, i64, u16, u16, u16)>,
    writeback: Option<(u16, i64)>,
    mut on_match: Vec<S>,
    mut on_miss: Vec<S>,
) -> Result<Vec<S>, ParseError> {
    let l = e.line;
    let c = e.carrier;
    let assign_literal = obj::assign(string, obj::var(undefined_literal), l);
    let mut present = vec![obj::assign(
        string,
        obj::call(
            B::Get.call_index(),
            vec![E::Borrow(Box::new(obj::var(args))), obj::int(0)],
        ),
        l,
    )];
    // Explicit undefined, null, and boolean become fixed literals. A Number is
    // the managed decimal String. An Object is String-hint ToString of this
    // first actual only, before the bridge; a key_string error sets `out` and
    // the failure flag skips the kernel instead of the generic TypeError.
    present.push(obj::branch(
        obj::tag_is(obj::var(string), value::UNDEFINED),
        vec![assign_literal.clone()],
        Vec::new(),
        l,
    ));
    // These arms do not need the undefined literal rooted at entry 4. Publish
    // replaces that entry only after the tag is known, then the String check
    // below roots the chosen literal at entry 2 before the bridge allocates.
    let mut null_arm = Vec::new();
    let null_literal = super::intrinsics::string(e, "null", frame, 4, &mut null_arm)?;
    null_arm.push(obj::assign(string, obj::var(null_literal), l));
    present.push(obj::branch(
        obj::tag_is(obj::var(string), value::NULL),
        null_arm,
        Vec::new(),
        l,
    ));
    let mut boolean_arm = Vec::new();
    let true_literal = super::intrinsics::string(e, "true", frame, 4, &mut boolean_arm)?;
    let false_literal = super::intrinsics::string(e, "false", frame, 5, &mut boolean_arm)?;
    // Boolean payload is the record flag (`value::boolean` stores `E::Bool`
    // there). Branch on that flag; a fresh boolean record is not this actual.
    boolean_arm.push(obj::branch(
        obj::field(obj::var(string), "flag"),
        vec![obj::assign(string, obj::var(true_literal), l)],
        vec![obj::assign(string, obj::var(false_literal), l)],
        l,
    ));
    present.push(obj::branch(
        obj::tag_is(obj::var(string), value::BOOLEAN),
        boolean_arm,
        Vec::new(),
        l,
    ));
    // The producer returns a boxed String directly and publishes it at entry 4.
    // The String check below then roots that result at entry 2 before UTF-16.
    present.push(obj::branch(
        obj::tag_is(obj::var(string), value::NUMBER),
        vec![obj::assign(
            string,
            obj::call(
                number_string,
                vec![
                    obj::var(c),
                    obj::num(obj::field(obj::var(string), "number")),
                    obj::var(frame),
                    obj::int(4),
                ],
            ),
            l,
        )],
        Vec::new(),
        l,
    ));
    // `key_string` publishes into entries 3, 4 and 5. The actual stays at
    // entry 1 and the callee moves to entry 2 for that call, then the callee
    // is restored. A thrown payload is written to `out` and `failed` skips
    // the bridge, kernel, outcome writes and the generic TypeError vector.
    let failed = e.boolean()?;
    let converted = e.boxed()?;
    let conv_err = e.boxed()?;
    let schema = obj::result_schema(value::schema());
    let conversion = e.temp(
        schema.clone(),
        obj::result(schema.clone(), true, value::undefined(), sp),
    )?;
    let object_ok = vec![
        e.root(obj::var(frame), obj::int(3), obj::var(callee))?,
        obj::assign(string, obj::var(converted), l),
        e.root(obj::var(frame), obj::int(2), obj::var(string))?,
    ];
    let object_err = vec![
        e.root(obj::var(frame), obj::int(1), obj::var(conv_err))?,
        obj::assign(out, value::result_err(obj::var(conv_err), sp), l),
        e.root(obj::var(frame), obj::int(3), obj::var(callee))?,
        obj::assign(failed, E::Bool(true), l),
    ];
    let mut object_arm = vec![
        e.root(obj::var(frame), obj::int(1), obj::var(string))?,
        e.root(obj::var(frame), obj::int(2), obj::var(callee))?,
        obj::assign(
            conversion,
            obj::call(
                key_string,
                vec![obj::var(c), obj::var(string), obj::var(frame)],
            ),
            l,
        ),
    ];
    object_arm.push(obj::matched(
        e, conversion, schema, converted, conv_err, object_ok, object_err,
    )?);
    present.push(obj::branch(
        obj::tag_is(obj::var(string), value::OBJECT),
        object_arm,
        Vec::new(),
        l,
    ));
    let mut evaluate = vec![e.root(obj::var(frame), obj::int(2), obj::var(string))?];
    // Pinned Micro reads global lastIndex after ToString, not before. This
    // vector is reached only when conversion did not fail and the value is a
    // String, so a throwing toString never observes or resets the cell. The
    // receiver remains rooted at frame entry 0; key_string may have moved the
    // heap, so the base is derived here. `CheckedIntFromNumber` is the
    // existing Core exact-int conversion; the stored cell is always an int32.
    let kernel_start = if let Some((receiver, offset, base, value, start_slot)) = global {
        evaluate.push(obj::assign(base, e.base(obj::var(receiver)), l));
        evaluate.push(obj::assign(
            value,
            e.read(obj::add(obj::var(base), obj::int(offset))),
            l,
        ));
        evaluate.push(obj::assign(
            start_slot,
            obj::call(
                B::CheckedIntFromNumber.call_index(),
                vec![obj::choose(
                    obj::lt(obj::var(value), E::Float(0.0)),
                    E::Float(0.0),
                    obj::var(value),
                )],
            ),
            l,
        ));
        obj::var(start_slot)
    } else {
        start
    };
    evaluate.push(obj::assign(
        units,
        obj::call(to_units, vec![obj::var(c), obj::var(string)]),
        l,
    ));
    evaluate.push(S::Let {
        index: kernel,
        declared_schema: None,
        expr: dispatch_regexp_matcher(
            matcher,
            extra_dispatch.0,
            extra_dispatch.1,
            extra_dispatch.2,
            obj::var(units),
            kernel_start,
        ),
        line: l,
    });
    // Status 1 is the match and status 0 the non-match. Both are the kernel's
    // own typed result; the quota and bad-input statuses 2..4 keep the managed
    // TypeError and are never collapsed into `false`. The caller supplies the
    // outcome statements: `test` keeps its Boolean completion, while `exec`
    // publishes the real Array (or `null`) here.
    if let Some((receiver, offset)) = writeback {
        // The UTF-16 bridge and the kernel may have moved the heap, so the
        // physical base is re-derived from the rooted receiver handle at the
        // moment of the state write; it is never cached across the match.
        let base = e.integer()?;
        on_match.insert(0, obj::assign(base, e.base(obj::var(receiver)), l));
        on_match.insert(
            1,
            e.write(
                obj::add(obj::var(base), obj::int(offset)),
                obj::num(obj::field(obj::var(kernel), "end")),
            )?,
        );
        on_miss.insert(0, obj::assign(base, e.base(obj::var(receiver)), l));
        on_miss.insert(
            1,
            e.write(obj::add(obj::var(base), obj::int(offset)), E::Float(0.0))?,
        );
    }
    evaluate.push(obj::branch(
        obj::eq(
            obj::num(obj::field(obj::var(kernel), "status")),
            obj::num(obj::int(1)),
        ),
        on_match,
        vec![obj::branch(
            obj::eq(
                obj::num(obj::field(obj::var(kernel), "status")),
                obj::num(obj::int(0)),
            ),
            on_miss,
            fail.to_vec(),
            l,
        )],
        l,
    ));
    let string_check = obj::branch(
        obj::tag_is(obj::var(string), value::STRING),
        evaluate,
        fail.to_vec(),
        l,
    );
    let proceed = obj::branch(
        obj::not(obj::var(failed)),
        vec![string_check.clone()],
        Vec::new(),
        l,
    );
    present.push(proceed.clone());
    // A missing actual is the same literal, then the same String check.
    // `failed` is still false: this path never calls key_string.
    let missing = vec![assign_literal, proceed];
    Ok(vec![
        obj::assign(
            count,
            obj::call(
                B::Len.call_index(),
                vec![E::Borrow(Box::new(obj::var(args)))],
            ),
            l,
        ),
        obj::branch(
            obj::lt(obj::int(0), obj::var(count)),
            present,
            vec![obj::branch(
                obj::eq(obj::int(0), obj::var(count)),
                missing,
                fail.to_vec(),
                l,
            )],
            l,
        ),
    ])
}

/// Build the successful `exec` result: one real tagged Array rooted at adapter
/// entry 4 with group zero and one element per capture group, every element
/// String published through the existing managed bridge into entry 5, then
/// the two own data rows in `index`, `input` order. The group count and all
/// intervals come from the matcher's own kernel `captures` array, so this
/// shared adapter serves every admitted literal; a `-1/-1` pair publishes
/// `undefined`. Every cross-allocation base is re-derived from its rooted box:
/// the element String may collect and move, so the Array base used by
/// `array_put` is taken from the answer box only after the publisher returns.
/// The global state write happens last, after both defines succeeded.
#[allow(clippy::too_many_arguments)]
fn append_exec_success(
    e: &mut obj::Emit<'_, '_>,
    frame: u16,
    c: u16,
    receiver: u16,
    string: u16,
    units: u16,
    kernel: u16,
    objects: obj::ObjectHelpers,
    global_write: bool,
    out: u16,
    sp: vm::Span,
) -> Result<Vec<S>, ParseError> {
    let l = e.line;
    let heap = e.lower.heap_ref(e.span)?.helpers;
    let array_proto = e.lower.intrinsics.expect("intrinsics").array_proto;
    let publish = e.lower.utf16_publish_helper().ok_or_else(|| {
        e.lower
            .error(e.span, "RegExp exec requires the installed UTF-16 bridge")
    })?;
    let answer = e.boxed()?;
    let alloc = e.temp(
        value::allocation_schema(),
        value::allocation(obj::int(0), obj::int(0), obj::int(0)),
    )?;
    let base = e.integer()?;
    let proto = e.boxed()?;
    let cursor = e.integer()?;
    let sink = e.temp(T::Null, E::Null)?;
    let desc = e.temp(obj::descriptor_schema(), obj::empty_descriptor())?;
    let bools = obj::result_schema(T::Bool);
    let defres = e.temp(
        bools.clone(),
        obj::result(bools.clone(), true, E::Bool(true), sp),
    )?;
    let okb = e.boolean()?;
    let errb = e.boxed()?;
    let rb = e.integer()?;
    // Capture publication. The kernel always fills `2 * (captures + 1)` cells
    // on a match: group zero first, then every group as start/end or -1/-1.
    // The adapter is shared by every admitted literal, so the group count is
    // read from the kernel's own captures array, never fixed per literal.
    let groups = e.integer()?;
    let group = e.integer()?;
    let cap_at = e.integer()?;
    let cap_units = e.lower.slot(e.span)?;
    let cap_start = e.integer()?;
    let cap_end = e.integer()?;
    let cap_cursor = e.integer()?;
    let grp_chars = e.lower.slot(e.span)?;
    let grp_element = e.boxed()?;
    let mut body = vec![
        S::Let {
            index: cap_units,
            declared_schema: Some(T::Array(Box::new(T::Int))),
            expr: obj::field(obj::var(kernel), "captures"),
            line: l,
        },
        S::Let {
            index: groups,
            declared_schema: Some(T::Int),
            expr: E::Div(Box::new(len(cap_units)), Box::new(obj::int(2))),
            line: l,
        },
        // `groups` tagged entries, `present` = length + 1, plus the header.
        obj::assign(
            alloc,
            obj::call(
                heap.node_begin,
                vec![
                    obj::var(c),
                    obj::add(
                        obj::int(layout::ARRAY_HEADER_CELLS),
                        obj::mul(obj::int(layout::ARRAY_TAGGED_CELLS_PER_ENTRY), obj::var(groups)),
                    ),
                    obj::int(layout::KIND_TAGGED_ARRAY),
                ],
            ),
            l,
        ),
        obj::assign(base, obj::field(obj::var(alloc), "base"), l),
        obj::assign(proto, obj::call(array_proto, vec![obj::var(c)]), l),
    ];
    for (cell, payload) in [
        (2, obj::var(groups)),
        (3, obj::num(obj::field(obj::var(proto), "ref_slot"))),
        (4, obj::num(obj::field(obj::var(proto), "generation"))),
        (layout::ARRAY_PRESENT_OFFSET, obj::add(obj::var(groups), obj::int(1))),
    ] {
        body.push(e.write(obj::add(obj::var(base), obj::int(cell)), payload)?);
    }
    body.push(obj::assign(cursor, obj::int(0), l));
    body.push(S::While {
        condition: obj::lt(
            obj::var(cursor),
            obj::mul(obj::int(layout::ARRAY_TAGGED_CELLS_PER_ENTRY), obj::var(groups)),
        ),
        body: vec![
            e.write(
                obj::add(
                    obj::var(base),
                    obj::add(obj::int(layout::ARRAY_HEADER_CELLS), obj::var(cursor)),
                ),
                obj::int(0),
            )?,
            obj::assign(cursor, obj::add(obj::var(cursor), obj::int(1)), l),
        ],
        line: l,
    });
    body.extend([
        obj::assign(
            answer,
            obj::call(
                heap.node_publish,
                vec![
                    obj::var(c),
                    obj::field(obj::var(alloc), "slot"),
                    obj::field(obj::var(alloc), "generation"),
                    obj::var(base),
                    obj::var(frame),
                    obj::int(4),
                ],
            ),
            l,
        ),
        // The UTF-16 interval of each group comes from the matcher's own
        // kernel record. Group zero is the full match; a group cell pair of
        // -1/-1 publishes `undefined`, exactly the ES5 non-participating
        // group value. Every substring is built from the subject units and
        // published through the existing managed bridge before `array_put`.
        obj::assign(group, obj::int(0), l),
        obj::assign(cap_at, obj::int(0), l),
        S::While {
            condition: obj::lt(obj::var(cap_at), len(cap_units)),
            body: vec![
                obj::assign(
                    cap_start,
                    obj::call(
                        B::Get.call_index(),
                        vec![E::Borrow(Box::new(obj::var(cap_units))), obj::var(cap_at)],
                    ),
                    l,
                ),
                obj::assign(
                    cap_end,
                    obj::call(
                        B::Get.call_index(),
                        vec![
                            E::Borrow(Box::new(obj::var(cap_units))),
                            obj::add(obj::var(cap_at), obj::int(1)),
                        ],
                    ),
                    l,
                ),
                obj::branch(
                    obj::lt(obj::var(cap_start), obj::int(0)),
                    vec![obj::assign(grp_element, value::undefined(), l)],
                    vec![
                        S::Let {
                            index: grp_chars,
                            declared_schema: Some(T::Array(Box::new(T::Int))),
                            expr: obj::call(B::ArrayNew.call_index(), vec![]),
                            line: l,
                        },
                        obj::assign(cap_cursor, obj::var(cap_start), l),
                        S::While {
                            condition: obj::lt(obj::var(cap_cursor), obj::var(cap_end)),
                            body: vec![
                                obj::assign(
                                    grp_chars,
                                    obj::call(
                                        B::ArrayPush.call_index(),
                                        vec![
                                            E::MoveVar(grp_chars),
                                            obj::call(
                                                B::Get.call_index(),
                                                vec![
                                                    E::Borrow(Box::new(obj::var(units))),
                                                    obj::var(cap_cursor),
                                                ],
                                            ),
                                        ],
                                    ),
                                    l,
                                ),
                                obj::assign(
                                    cap_cursor,
                                    obj::add(obj::var(cap_cursor), obj::int(1)),
                                    l,
                                ),
                            ],
                            line: l,
                        },
                        // The publisher roots the String at entry 5 and may
                        // collect/move; the element box is the only live
                        // handle on the substring afterwards.
                        obj::assign(
                            grp_element,
                            obj::call(
                                publish,
                                vec![
                                    obj::var(c),
                                    E::MoveVar(grp_chars),
                                    obj::var(frame),
                                    obj::int(5),
                                ],
                            ),
                            l,
                        ),
                    ],
                    l,
                ),
                // Fresh Array base from the rooted answer after the element
                // publisher, exactly like group zero's old single-element
                // path. No allocating call sits between this and `array_put`.
                obj::assign(base, e.base(obj::var(answer)), l),
                obj::assign(
                    sink,
                    obj::call(
                        heap.array_put,
                        vec![
                            obj::var(c),
                            obj::var(base),
                            obj::var(group),
                            obj::var(grp_element),
                            obj::field(obj::var(answer), "ref_slot"),
                            obj::field(obj::var(answer), "generation"),
                        ],
                    ),
                    l,
                ),
                obj::assign(group, obj::add(obj::var(group), obj::int(1)), l),
                obj::assign(cap_at, obj::add(obj::var(cap_at), obj::int(2)), l),
            ],
            line: l,
        },
    ]);
    // `index` is defined before `input`; the key String may collect, but the
    // result Array is rooted at entry 4 and the element is in its payload.
    let index_key = super::intrinsics::string(e, "index", frame, 5, &mut body)?;
    body.push(obj::assign(
        desc,
        obj::data_descriptor(
            value::number(obj::num(obj::field(obj::var(kernel), "start"))),
            E::Bool(true),
            E::Bool(true),
            E::Bool(true),
        ),
        l,
    ));
    body.push(obj::assign(
        defres,
        obj::call(
            objects.define,
            vec![
                obj::var(c),
                obj::var(answer),
                obj::var(index_key),
                obj::var(desc),
                E::Bool(true),
            ],
        ),
        l,
    ));
    let mut input_body = Vec::new();
    let input_key = super::intrinsics::string(e, "input", frame, 5, &mut input_body)?;
    input_body.push(obj::assign(
        desc,
        obj::data_descriptor(
            obj::var(string),
            E::Bool(true),
            E::Bool(true),
            E::Bool(true),
        ),
        l,
    ));
    input_body.push(obj::assign(
        defres,
        obj::call(
            objects.define,
            vec![
                obj::var(c),
                obj::var(answer),
                obj::var(input_key),
                obj::var(desc),
                E::Bool(true),
            ],
        ),
        l,
    ));
    let mut success = Vec::new();
    if global_write {
        // Both defines succeeded; re-derive the receiver base after all of
        // their allocation points before writing the UTF-16 end.
        success.push(obj::assign(rb, e.base(obj::var(receiver)), l));
        success.push(e.write(
            obj::add(obj::var(rb), obj::int(layout::REGEXP_LASTINDEX_OFFSET)),
            obj::num(obj::field(obj::var(kernel), "end")),
        )?);
    }
    success.push(obj::assign(
        out,
        value::result_ok(value::completion_return(obj::var(answer)), sp),
        l,
    ));
    let fail_out = vec![obj::assign(out, value::result_err(obj::var(errb), sp), l)];
    input_body.push(obj::matched(
        e,
        defres,
        bools.clone(),
        okb,
        errb,
        success,
        fail_out.clone(),
    )?);
    body.push(obj::matched(
        e, defres, bools, okb, errb, input_body, fail_out,
    )?);
    Ok(body)
}

/// Build the ordinary-miss completion: `null`, with the global private cell
/// reset to zero only on the global variant. The receiver base is re-derived
/// from its root at the write, and no other allocation happens on this path.
fn append_exec_miss(
    e: &mut obj::Emit<'_, '_>,
    receiver: u16,
    global_write: bool,
    out: u16,
    sp: vm::Span,
) -> Result<Vec<S>, ParseError> {
    let l = e.line;
    let mut body = Vec::new();
    if global_write {
        let rb = e.integer()?;
        body.push(obj::assign(rb, e.base(obj::var(receiver)), l));
        body.push(e.write(
            obj::add(obj::var(rb), obj::int(layout::REGEXP_LASTINDEX_OFFSET)),
            E::Float(0.0),
        )?);
    }
    body.push(obj::assign(
        out,
        value::result_ok(value::completion_return(value::null()), sp),
        l,
    ));
    Ok(body)
}

/// Publish the admitted non-global /a/ value with inherited members.
///
/// Its private prototype carries the public `lastIndex` accessor pair, the
/// getter-only source/flags rows and the two `test` and `exec` data rows, so
/// the instance itself owns nothing. The shared setter adapter (code 364)
/// converts the actual and writes the instance's private int32 state; the
/// shared adapter answers code 363 with that same private cell and codes 274/
/// 365 with the shared matcher. `test`/`exec` never read or write it, so a
/// non-global search always starts at zero. The managed environment stores the
/// owner plus real source/flags Strings; all six functions retain it through
/// ordinary collector-visible edges. This remains the closed /a/ domain, not
/// a general RegExp constructor or shared realm.
fn append_test_value(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    index: u16,
    name: &str,
    source_text: &str,
    flags_text: &str,
    marker: i64,
) -> Result<(), ParseError> {
    let c = lower.slot(span)?;
    let heap = lower.heap_ref(span)?.helpers;
    let intrinsic = lower.intrinsics.expect("intrinsics");
    let mut e = obj::Emit::new(lower, span, c)?;
    let l = e.line;
    let object_proto = obj::call(intrinsic.root, vec![obj::var(c), obj::int(0)]);
    let function_proto = obj::call(intrinsic.root, vec![obj::var(c), obj::int(1)]);
    let method = e.boxed()?;
    let exec_method = e.boxed()?;
    let object = e.boxed()?;
    let prototype = e.boxed()?;
    let source_getter = e.boxed()?;
    let flags_getter = e.boxed()?;
    let index_getter = e.boxed()?;
    let index_setter = e.boxed()?;
    let length_key = e.boxed()?;
    let frame = e.integer()?;
    let mut body = vec![obj::assign(
        frame,
        obj::call(heap.root_enter, vec![obj::var(c), obj::int(14)]),
        l,
    )];
    let test = super::intrinsics::string(&mut e, "test", frame, 0, &mut body)?;
    let source = super::intrinsics::string(&mut e, source_text, frame, 4, &mut body)?;
    let flags = super::intrinsics::string(
        &mut e,
        super::super::regexp_lowering::canonical_flags(flags_text),
        frame,
        5,
        &mut body,
    )?;
    let source_key = super::intrinsics::string(&mut e, "source", frame, 7, &mut body)?;
    let flags_key = super::intrinsics::string(&mut e, "flags", frame, 8, &mut body)?;
    // `lastIndex` is not a bootstrap key, so this literal publishes and pays
    // for its own managed String. The two accessor functions take the entries
    // after it; the frame grew from 11 to 14 for exactly those three nodes.
    let index_key = super::intrinsics::string(&mut e, "lastIndex", frame, 11, &mut body)?;
    // The admitted method's own `length` key reuses the existing bootstrap
    // String node behind Function.prototype's first row, so this literal
    // publishes that row without allocating or charging another String.
    body.push(obj::assign(
        length_key,
        obj::call(intrinsic.length_key, vec![obj::var(c)]),
        l,
    ));
    for (slot, kind, proto, capacity, code, length, entry) in [
        (
            method,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            1,
            super::intrinsics::REGEXP_TEST_CODE,
            1,
            1,
        ),
        (
            source_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_SOURCE_GET_CODE,
            0,
            9,
        ),
        (
            flags_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_FLAGS_GET_CODE,
            0,
            10,
        ),
        (
            index_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_LASTINDEX_GET_CODE,
            0,
            12,
        ),
        (
            index_setter,
            layout::KIND_FUNCTION,
            function_proto,
            0,
            super::intrinsics::REGEXP_LASTINDEX_SET_CODE,
            0,
            13,
        ),
        (prototype, layout::KIND_OBJECT, object_proto, 5, 0, 0, 6),
    ] {
        body.push(obj::assign(
            slot,
            obj::call(
                intrinsic.allocate,
                vec![
                    obj::var(c),
                    obj::int(kind),
                    proto,
                    obj::int(capacity),
                    obj::int(code),
                    obj::int(length),
                    obj::int(0),
                    obj::var(frame),
                    obj::int(entry),
                    E::Float(0.0),
                ],
            ),
            l,
        ));
    }
    // Reference row order: the `lastIndex` accessor pair first, then the two
    // branded metadata getters, then the inherited `test` data row at position
    // three.
    super::intrinsics::trusted_accessor_pair(
        &mut e,
        obj::var(prototype),
        0,
        obj::var(index_key),
        obj::var(index_getter),
        obj::var(index_setter),
        (true, true),
        &mut body,
    )?;
    for (position, key, getter) in [(1, source_key, source_getter), (2, flags_key, flags_getter)] {
        super::intrinsics::trusted_accessor(
            &mut e,
            obj::var(prototype),
            position,
            obj::var(key),
            obj::var(getter),
            (true, true),
            &mut body,
        )?;
    }
    body.push(obj::assign(
        object,
        obj::call(
            intrinsic.allocate,
            vec![
                obj::var(c),
                obj::int(layout::KIND_REGEXP),
                obj::var(prototype),
                obj::int(0),
                obj::int(0),
                obj::int(0),
                obj::int(0),
                obj::var(frame),
                obj::int(2),
                E::Float(0.0),
            ],
        ),
        l,
    ));
    if marker != 0 {
        // `/a/i` keeps packed brand zero. The private marker cell is the only
        // difference from `/a/`, so allocate itself stays closed on 0 and 1.
        let marker_base = e.integer()?;
        body.push(obj::assign(marker_base, e.base(obj::var(object)), l));
        body.push(e.write(
            obj::add(
                obj::var(marker_base),
                obj::int(layout::REGEXP_GLOBAL_OFFSET),
            ),
            E::Float(marker as f64),
        )?);
    }
    // The admitted method owns only its standard own `length` data row;
    // the `test` and `exec` rows live on the private prototype and are
    // published after the accessor rows so the prototype ends with
    // five rows.
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(method),
        0,
        obj::var(length_key),
        value::number(E::Float(1.0)),
        (false, false, false),
        &mut body,
    )?;
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(prototype),
        3,
        obj::var(test),
        obj::var(method),
        (true, true, true),
        &mut body,
    )?;
    // The `test` key/method are now reachable through prototype row 3, so
    // entries 0 and 1 can be reused for the `exec` key and method. The Rust
    // `method` box stays a distinct local and is still linked to the same
    // environment by the final loop; only the root entries move on.
    let exec_key = super::intrinsics::string(&mut e, "exec", frame, 0, &mut body)?;
    body.push(obj::assign(
        exec_method,
        obj::call(
            intrinsic.allocate,
            vec![
                obj::var(c),
                obj::int(layout::KIND_FUNCTION),
                obj::call(intrinsic.root, vec![obj::var(c), obj::int(1)]),
                obj::int(1),
                obj::int(super::intrinsics::REGEXP_EXEC_CODE),
                obj::int(1),
                obj::int(0),
                obj::var(frame),
                obj::int(1),
                E::Float(0.0),
            ],
        ),
        l,
    ));
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(exec_method),
        0,
        obj::var(length_key),
        value::number(E::Float(1.0)),
        (false, false, false),
        &mut body,
    )?;
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(prototype),
        4,
        obj::var(exec_key),
        obj::var(exec_method),
        (true, true, true),
        &mut body,
    )?;

    // The owner and both Strings stay in caller roots while the environment
    // is pending. No function points to it before every entry is initialized.
    let allocation = e.temp(
        value::allocation_schema(),
        value::allocation(obj::int(0), obj::int(0), obj::int(0)),
    )?;
    let env_slot = e.integer()?;
    let env_generation = e.integer()?;
    let env_base = e.integer()?;
    body.push(obj::assign(
        allocation,
        obj::call(
            heap.node_begin,
            vec![
                obj::var(c),
                obj::int(layout::ENV_HEADER_CELLS + 3 * layout::ENV_CELLS_PER_ENTRY),
                obj::int(layout::KIND_ENVIRONMENT),
            ],
        ),
        l,
    ));
    for (target, name) in [
        (env_slot, "slot"),
        (env_generation, "generation"),
        (env_base, "base"),
    ] {
        body.push(obj::assign(
            target,
            obj::field(obj::var(allocation), name),
            l,
        ));
    }
    for (offset, payload) in [(2, obj::int(3)), (3, obj::int(0)), (4, obj::int(0))] {
        body.push(e.write(obj::add(obj::var(env_base), obj::int(offset)), payload)?);
    }
    for (position, tag, payload) in [
        (0, value::OBJECT, object),
        (1, value::STRING, source),
        (2, value::STRING, flags),
    ] {
        let entry = obj::add(
            obj::var(env_base),
            obj::int(layout::ENV_HEADER_CELLS + position * layout::ENV_CELLS_PER_ENTRY),
        );
        for (offset, cell) in [
            (0, obj::int(tag)),
            (1, E::Float(0.0)),
            (2, obj::int(0)),
            (3, obj::field(obj::var(payload), "ref_slot")),
            (4, obj::field(obj::var(payload), "generation")),
        ] {
            body.push(e.write(obj::add(entry.clone(), obj::int(offset)), cell)?);
        }
    }
    body.push(e.effect(
        heap.node_publish_edge,
        vec![
            obj::var(c),
            obj::var(env_slot),
            obj::var(env_generation),
            obj::var(env_base),
            obj::var(frame),
            obj::int(3),
            obj::int(layout::ROOT_INTERNAL),
        ],
    )?);
    let function_base = e.integer()?;
    // All five published functions need the private environment pair: the
    // method keeps its captured owner identity, and both metadata getters and
    // both `lastIndex` accessors authenticate the callable and its shape.
    for (function, code) in [
        (method, super::intrinsics::REGEXP_TEST_CODE),
        (exec_method, super::intrinsics::REGEXP_EXEC_CODE),
        (source_getter, super::intrinsics::REGEXP_SOURCE_GET_CODE),
        (flags_getter, super::intrinsics::REGEXP_FLAGS_GET_CODE),
        (index_getter, super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
        (index_setter, super::intrinsics::REGEXP_LASTINDEX_SET_CODE),
    ] {
        body.push(obj::assign(function_base, e.base(obj::var(function)), l));
        body.push(assert_stmt(
            obj::and(
                obj::eq(
                    e.decoded(obj::var(function_base)),
                    obj::int(layout::KIND_FUNCTION),
                ),
                obj::eq(
                    e.decoded(obj::add(obj::var(function_base), obj::int(5))),
                    obj::int(code),
                ),
            ),
            l,
        ));
        for (offset, payload) in [(6, obj::var(env_slot)), (7, obj::var(env_generation))] {
            body.push(e.write(obj::add(obj::var(function_base), obj::int(offset)), payload)?);
        }
    }
    body.push(e.effect(heap.root_leave, vec![obj::var(c), obj::var(frame)])?);
    let body = e.finish(body);
    obj::declare(
        ir,
        stmts,
        name,
        index,
        vec![c],
        vec![carrier_schema.clone()],
        value::schema(),
        body,
        obj::var(object),
        l,
    );
    Ok(())
}

/// Publish `/a/i` (brand 2, ignore-case kernel) or `/a/m` (brand 0, shared
/// matcher). Pattern `a` with `m` has no anchors, so the existing kernel is
/// already the right matcher; `i` is selected by the private marker.
pub(crate) fn append_flagged_value(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    flags: &str,
    brand: i64,
) -> Result<u16, ParseError> {
    let index = super::heap::fresh_index(lower, ir, span)?;
    let name = match flags {
        "i" => "__compat_es5_regexp_ignore_value",
        "m" => "__compat_es5_regexp_multiline_value",
        _ => {
            return Err(lower.error(span, "regexp flagged value helper admits only i or m"));
        }
    };
    append_test_value(
        lower,
        ir,
        carrier_schema,
        span,
        stmts,
        index,
        name,
        "a",
        flags,
        brand,
    )?;
    Ok(index)
}

/// Publish an extra admitted regexp literal beyond the shared `/a/`
/// specialization with its unique marker in `REGEXP_GLOBAL_OFFSET`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn append_extra_value(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    idx: usize,
    literal: &RegexpLiteral,
    marker: i64,
) -> Result<u16, ParseError> {
    let name = format!("__compat_es5_regexp_extra_value_{idx}");
    if literal.flags == "g" {
        append_global_value_with(
            lower,
            ir,
            carrier_schema,
            span,
            stmts,
            &name,
            &literal.source,
            marker,
        )
    } else {
        let index = super::heap::fresh_index(lower, ir, span)?;
        append_test_value(
            lower,
            ir,
            carrier_schema,
            span,
            stmts,
            index,
            &name,
            &literal.source,
            literal.flags,
            marker,
        )?;
        Ok(index)
    }
}

/// Publish the admitted global `/a/g` literal with inherited members.
///
/// The value is a real private `KIND_REGEXP` node with zero own rows, so
/// `Object.keys(r)` stays empty and `delete r.lastIndex` is a no-op on an
/// inherited accessor. Its private prototype owns five rows in reference
/// order: the `lastIndex` accessor pair, the branded `source` and `flags`
/// getters, and the real `test` and `exec` methods. The private environment
/// names the instance, both immutable metadata Strings and a Number marker
/// entry that every `/a/g` method/getter compares against the receiver before
/// acting. This is still the closed `/a/` RegExp domain: no `constructor`,
/// no global `match`/`replace`, and no shared realm prototype identity.
pub(crate) fn append_global_value(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
) -> Result<u16, ParseError> {
    append_global_value_with(
        lower,
        ir,
        carrier_schema,
        span,
        stmts,
        "__compat_es5_regexp_global_value",
        "a",
        1,
    )
}

#[allow(clippy::too_many_arguments)]
fn append_global_value_with(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    name: &str,
    source_text: &str,
    marker: i64,
) -> Result<u16, ParseError> {
    let index = super::heap::fresh_index(lower, ir, span)?;
    let c = lower.slot(span)?;
    let heap = lower.heap_ref(span)?.helpers;
    let intrinsic = lower.intrinsics.expect("intrinsics");
    let mut e = obj::Emit::new(lower, span, c)?;
    let l = e.line;
    let object_proto = obj::call(intrinsic.root, vec![obj::var(c), obj::int(0)]);
    let function_proto = obj::call(intrinsic.root, vec![obj::var(c), obj::int(1)]);
    let method = e.boxed()?;
    let exec_method = e.boxed()?;
    let object = e.boxed()?;
    let prototype = e.boxed()?;
    let source_getter = e.boxed()?;
    let flags_getter = e.boxed()?;
    let index_getter = e.boxed()?;
    let index_setter = e.boxed()?;
    let length_key = e.boxed()?;
    let frame = e.integer()?;
    let mut body = vec![obj::assign(
        frame,
        obj::call(heap.root_enter, vec![obj::var(c), obj::int(14)]),
        l,
    )];
    let test = super::intrinsics::string(&mut e, "test", frame, 0, &mut body)?;
    let source = super::intrinsics::string(&mut e, source_text, frame, 3, &mut body)?;
    let flags = super::intrinsics::string(&mut e, "g", frame, 4, &mut body)?;
    let index_key = super::intrinsics::string(&mut e, "lastIndex", frame, 5, &mut body)?;
    let source_key = super::intrinsics::string(&mut e, "source", frame, 6, &mut body)?;
    let flags_key = super::intrinsics::string(&mut e, "flags", frame, 7, &mut body)?;
    // The method's own non-enumerable `length` row reuses the existing
    // bootstrap String node behind Function.prototype's first row.
    body.push(obj::assign(
        length_key,
        obj::call(intrinsic.length_key, vec![obj::var(c)]),
        l,
    ));
    for (slot, kind, proto, capacity, code, length, entry) in [
        (
            method,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            1,
            super::intrinsics::REGEXP_TEST_CODE,
            1,
            1,
        ),
        (
            source_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_SOURCE_GET_CODE,
            0,
            9,
        ),
        (
            flags_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_FLAGS_GET_CODE,
            0,
            10,
        ),
        (
            index_getter,
            layout::KIND_FUNCTION,
            function_proto.clone(),
            0,
            super::intrinsics::REGEXP_LASTINDEX_GET_CODE,
            0,
            11,
        ),
        (
            index_setter,
            layout::KIND_FUNCTION,
            function_proto,
            0,
            super::intrinsics::REGEXP_LASTINDEX_SET_CODE,
            0,
            12,
        ),
        (prototype, layout::KIND_OBJECT, object_proto, 5, 0, 0, 8),
    ] {
        body.push(obj::assign(
            slot,
            obj::call(
                intrinsic.allocate,
                vec![
                    obj::var(c),
                    obj::int(kind),
                    proto,
                    obj::int(capacity),
                    obj::int(code),
                    obj::int(length),
                    obj::int(0),
                    obj::var(frame),
                    obj::int(entry),
                    E::Float(0.0),
                ],
            ),
            l,
        ));
    }
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(method),
        0,
        obj::var(length_key),
        value::number(E::Float(1.0)),
        (false, false, false),
        &mut body,
    )?;
    super::intrinsics::trusted_accessor_pair(
        &mut e,
        obj::var(prototype),
        0,
        obj::var(index_key),
        obj::var(index_getter),
        obj::var(index_setter),
        (true, true),
        &mut body,
    )?;
    super::intrinsics::trusted_accessor(
        &mut e,
        obj::var(prototype),
        1,
        obj::var(source_key),
        obj::var(source_getter),
        (true, true),
        &mut body,
    )?;
    super::intrinsics::trusted_accessor(
        &mut e,
        obj::var(prototype),
        2,
        obj::var(flags_key),
        obj::var(flags_getter),
        (true, true),
        &mut body,
    )?;
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(prototype),
        3,
        obj::var(test),
        obj::var(method),
        (true, true, true),
        &mut body,
    )?;
    // The `test` key/method are now reachable through prototype row 3, so
    // entries 0 and 1 can be reused for the `exec` key and method. The Rust
    // `method` box stays a distinct local and is still linked to the same
    // environment by the final loop; only the root entries move on.
    let exec_key = super::intrinsics::string(&mut e, "exec", frame, 0, &mut body)?;
    body.push(obj::assign(
        exec_method,
        obj::call(
            intrinsic.allocate,
            vec![
                obj::var(c),
                obj::int(layout::KIND_FUNCTION),
                obj::call(intrinsic.root, vec![obj::var(c), obj::int(1)]),
                obj::int(1),
                obj::int(super::intrinsics::REGEXP_EXEC_CODE),
                obj::int(1),
                obj::int(0),
                obj::var(frame),
                obj::int(1),
                E::Float(0.0),
            ],
        ),
        l,
    ));
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(exec_method),
        0,
        obj::var(length_key),
        value::number(E::Float(1.0)),
        (false, false, false),
        &mut body,
    )?;
    super::intrinsics::trusted_data(
        &mut e,
        obj::var(prototype),
        4,
        obj::var(exec_key),
        obj::var(exec_method),
        (true, true, true),
        &mut body,
    )?;
    // The seventh `allocate` argument is the private global marker here,
    // never a packed Date/Error brand: cell 6 becomes one and cell 5 starts at
    // zero.
    body.push(obj::assign(
        object,
        obj::call(
            intrinsic.allocate,
            vec![
                obj::var(c),
                obj::int(layout::KIND_REGEXP),
                obj::var(prototype),
                obj::int(0),
                obj::int(0),
                obj::int(0),
                obj::int(1),
                obj::var(frame),
                obj::int(2),
                E::Float(0.0),
            ],
        ),
        l,
    ));
    if marker != 1 {
        let marker_base = e.integer()?;
        body.push(obj::assign(marker_base, e.base(obj::var(object)), l));
        body.push(e.write(
            obj::add(
                obj::var(marker_base),
                obj::int(layout::REGEXP_GLOBAL_OFFSET),
            ),
            E::Float(marker as f64),
        )?);
    }
    // The owner, both metadata Strings and the marker stay in caller roots
    // while the environment is pending; no function points to it before every
    // entry is initialized.
    let allocation = e.temp(
        value::allocation_schema(),
        value::allocation(obj::int(0), obj::int(0), obj::int(0)),
    )?;
    let env_slot = e.integer()?;
    let env_generation = e.integer()?;
    let env_base = e.integer()?;
    body.push(obj::assign(
        allocation,
        obj::call(
            heap.node_begin,
            vec![
                obj::var(c),
                obj::int(layout::ENV_HEADER_CELLS + 4 * layout::ENV_CELLS_PER_ENTRY),
                obj::int(layout::KIND_ENVIRONMENT),
            ],
        ),
        l,
    ));
    for (target, name) in [
        (env_slot, "slot"),
        (env_generation, "generation"),
        (env_base, "base"),
    ] {
        body.push(obj::assign(
            target,
            obj::field(obj::var(allocation), name),
            l,
        ));
    }
    for (offset, payload) in [(2, obj::int(4)), (3, obj::int(0)), (4, obj::int(0))] {
        body.push(e.write(obj::add(obj::var(env_base), obj::int(offset)), payload)?);
    }
    for (position, tag, number, payload) in [
        (0, value::OBJECT, E::Float(0.0), Some(object)),
        (1, value::STRING, E::Float(0.0), Some(source)),
        (2, value::STRING, E::Float(0.0), Some(flags)),
        (3, value::NUMBER, E::Float(1.0), None),
    ] {
        let entry = obj::add(
            obj::var(env_base),
            obj::int(layout::ENV_HEADER_CELLS + position * layout::ENV_CELLS_PER_ENTRY),
        );
        let (slot, generation) = match payload {
            Some(payload) => (
                obj::field(obj::var(payload), "ref_slot"),
                obj::field(obj::var(payload), "generation"),
            ),
            None => (obj::int(0), obj::int(0)),
        };
        for (offset, cell) in [
            (0, obj::int(tag)),
            (1, number),
            (2, obj::int(0)),
            (3, slot),
            (4, generation),
        ] {
            body.push(e.write(obj::add(entry.clone(), obj::int(offset)), cell)?);
        }
    }
    body.push(e.effect(
        heap.node_publish_edge,
        vec![
            obj::var(c),
            obj::var(env_slot),
            obj::var(env_generation),
            obj::var(env_base),
            obj::var(frame),
            obj::int(13),
            obj::int(layout::ROOT_INTERNAL),
        ],
    )?);
    let function_base = e.integer()?;
    for (function, code) in [
        (method, super::intrinsics::REGEXP_TEST_CODE),
        (exec_method, super::intrinsics::REGEXP_EXEC_CODE),
        (source_getter, super::intrinsics::REGEXP_SOURCE_GET_CODE),
        (flags_getter, super::intrinsics::REGEXP_FLAGS_GET_CODE),
        (index_getter, super::intrinsics::REGEXP_LASTINDEX_GET_CODE),
        (index_setter, super::intrinsics::REGEXP_LASTINDEX_SET_CODE),
    ] {
        body.push(obj::assign(function_base, e.base(obj::var(function)), l));
        body.push(assert_stmt(
            obj::and(
                obj::eq(
                    e.decoded(obj::var(function_base)),
                    obj::int(layout::KIND_FUNCTION),
                ),
                obj::eq(
                    e.decoded(obj::add(obj::var(function_base), obj::int(5))),
                    obj::int(code),
                ),
            ),
            l,
        ));
        for (offset, payload) in [(6, obj::var(env_slot)), (7, obj::var(env_generation))] {
            body.push(e.write(obj::add(obj::var(function_base), obj::int(offset)), payload)?);
        }
    }
    body.push(e.effect(heap.root_leave, vec![obj::var(c), obj::var(frame)])?);
    let body = e.finish(body);
    obj::declare(
        ir,
        stmts,
        name,
        index,
        vec![c],
        vec![carrier_schema.clone()],
        value::schema(),
        body,
        obj::var(object),
        l,
    );
    Ok(index)
}

/// Inherited `lastIndex` setter adapter (dispatch code 364).
///
/// One adapter serves both admitted shapes. The captured callee is
/// authenticated first (function kind, code 364 and the private environment:
/// three entries name the non-global `/a/` owner pair, four entries additionally
/// carry the Number marker 1, which is read only inside that four-entry arm);
/// no receiver brand is consulted yet. Exactly one actual is read once from the
/// caller's Core argument container. An Object goes through the existing
/// numeric-hint DefaultValue (`valueOf`, then `toString`), a primitive through
/// the existing bounded ToNumber, then ToInt32. Only a successful conversion
/// reaches the re-derived receiver brand, the marker/shape match and the private
/// state write, so a throwing `valueOf` propagates the original value and leaves
/// the state untouched. `args` is a Core Array and never a root entry; Put's
/// accessor call or the ordinary call/apply path already root receiver, callee
/// and the actual.
pub(crate) fn append_lastindex_set_adapter(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    carrier_schema: &T,
    span: swc_common::Span,
    stmts: &mut Vec<S>,
    objects: obj::ObjectHelpers,
) -> Result<u16, ParseError> {
    let index = super::heap::fresh_index(lower, ir, span)?;
    let c = lower.slot(span)?;
    let code = lower.slot(span)?;
    let receiver = lower.slot(span)?;
    let args = lower.slot(span)?;
    let callee = lower.slot(span)?;
    let heap = lower.heap_ref(span)?.helpers;
    let intrinsic = lower.intrinsics.expect("intrinsics");
    let mut e = obj::Emit::new(lower, span, c)?;
    let l = e.line;
    let sp = e.lower.ir_span(span);
    let out = e.temp(
        value::logical_result_schema(),
        value::result_ok(value::completion_normal(), sp),
    )?;
    let count = e.integer()?;
    let rhs = e.boxed()?;
    let primitive = e.boxed()?;
    let number = e.temp(T::Float, E::Float(0.0))?;
    let error = e.boxed()?;
    // `numeric_default_value` is declared with the physical
    // `Result<JsValue, JsValue>` schema, so the scrutinee temp must carry that
    // same explicit schema; its logical payload shape is unchanged.
    let raw = e.temp(
        value::value_result_schema(),
        obj::result(value::value_result_schema(), true, value::undefined(), sp),
    )?;
    let err = e.boxed()?;
    let function_base = e.integer()?;
    let env_slot = e.integer()?;
    let env_generation = e.integer()?;
    let env_base = e.integer()?;
    let env_count = e.integer()?;
    let env_entry = e.integer()?;
    let env_tag = e.integer()?;
    let marker_entry = e.integer()?;
    let receiver_base = e.integer()?;
    let fail = vec![
        obj::assign(error, obj::call(intrinsic.type_error, vec![obj::var(c)]), l),
        obj::assign(out, value::result_err(obj::var(error), sp), l),
    ];
    let (int32, mut tail) = super::math::math_ext::to_int32(&mut e, l, number)?;
    // Brand and write live only on the conversion-success path. The base is
    // re-derived from the rooted receiver handle here, after any collection
    // the conversion callbacks may have caused. The private marker must match
    // the shape of the environment that authenticated the callable: a
    // three-entry environment belongs to a non-global `/a/` instance (marker
    // zero), a four-entry one to a `/a/g` instance (marker one). A borrowed
    // accessor across that boundary keeps the managed TypeError.
    tail.push(obj::branch(
        obj::tag_is(obj::var(receiver), value::OBJECT),
        vec![
            obj::assign(receiver_base, e.base(obj::var(receiver)), l),
            obj::branch(
                obj::eq(
                    e.decoded(obj::var(receiver_base)),
                    obj::int(layout::KIND_REGEXP),
                ),
                vec![obj::branch(
                    {
                        let extra_literals = e.lower.extra_regexp_literals.borrow();
                        let marker = e.read(obj::add(
                            obj::var(receiver_base),
                            obj::int(layout::REGEXP_GLOBAL_OFFSET),
                        ));
                        let nong = marker_is_non_global_any(
                            marker.clone(),
                            e.lower.needs_regexp_ignore.get(),
                            &extra_literals,
                        );
                        let glob = marker_is_global(marker, &extra_literals);
                        obj::or(
                            obj::and(obj::eq(obj::var(env_count), obj::int(3)), nong),
                            obj::and(obj::eq(obj::var(env_count), obj::int(4)), glob),
                        )
                    },
                    vec![
                        e.write(
                            obj::add(
                                obj::var(receiver_base),
                                obj::int(layout::REGEXP_LASTINDEX_OFFSET),
                            ),
                            obj::var(int32),
                        )?,
                        obj::assign(
                            out,
                            value::result_ok(value::completion_return(value::undefined()), sp),
                            l,
                        ),
                    ],
                    fail.clone(),
                    l,
                )],
                fail.clone(),
                l,
            ),
        ],
        fail.clone(),
        l,
    ));
    let mut body = vec![
        assert_stmt(
            obj::eq(
                obj::var(code),
                obj::int(super::intrinsics::REGEXP_LASTINDEX_SET_CODE),
            ),
            l,
        ),
        obj::assign(
            count,
            obj::call(
                B::Len.call_index(),
                vec![E::Borrow(Box::new(obj::var(args)))],
            ),
            l,
        ),
    ];
    // Captured-callee authentication over private function/ENV cells only.
    body.push(obj::branch(
        obj::tag_is(obj::var(callee), value::OBJECT),
        vec![
            obj::assign(function_base, e.base(obj::var(callee)), l),
            obj::branch(
                obj::and(
                    obj::eq(
                        e.decoded(obj::var(function_base)),
                        obj::int(layout::KIND_FUNCTION),
                    ),
                    obj::eq(
                        e.decoded(obj::add(obj::var(function_base), obj::int(5))),
                        obj::int(super::intrinsics::REGEXP_LASTINDEX_SET_CODE),
                    ),
                ),
                vec![
                    obj::assign(
                        env_slot,
                        e.decoded(obj::add(obj::var(function_base), obj::int(6))),
                        l,
                    ),
                    obj::assign(
                        env_generation,
                        e.generation(obj::add(obj::var(function_base), obj::int(7))),
                        l,
                    ),
                    obj::branch(
                        obj::and(
                            obj::not(obj::eq(obj::var(env_generation), obj::int(0))),
                            obj::and(
                                obj::not(obj::lt(obj::var(env_slot), obj::int(0))),
                                obj::lt(obj::var(env_slot), obj::int(layout::MAX_SLOTS)),
                            ),
                        ),
                        vec![
                            obj::assign(
                                env_base,
                                obj::call(
                                    heap.checked_base,
                                    vec![
                                        obj::var(c),
                                        obj::var(env_slot),
                                        obj::var(env_generation),
                                    ],
                                ),
                                l,
                            ),
                            obj::branch(
                                obj::and(
                                    obj::eq(
                                        e.decoded(obj::var(env_base)),
                                        obj::int(layout::KIND_ENVIRONMENT),
                                    ),
                                    obj::and(
                                        obj::eq(
                                            e.decoded(obj::add(
                                                obj::var(env_base),
                                                obj::int(3),
                                            )),
                                            obj::int(0),
                                        ),
                                        obj::eq(
                                            e.generation(obj::add(
                                                obj::var(env_base),
                                                obj::int(4),
                                            )),
                                            obj::int(0),
                                        ),
                                    ),
                                ),
                                vec![
                                    obj::assign(
                                        env_count,
                                        e.decoded(obj::add(
                                            obj::var(env_base),
                                            obj::int(2),
                                        )),
                                        l,
                                    ),
                                    obj::assign(
                                        env_entry,
                                        obj::add(
                                            obj::var(env_base),
                                            obj::int(layout::ENV_HEADER_CELLS),
                                        ),
                                        l,
                                    ),
                                    obj::assign(
                                        env_tag,
                                        e.decoded(obj::var(env_entry)),
                                        l,
                                    ),
                                    obj::assign(
                                        marker_entry,
                                        obj::add(
                                            obj::var(env_entry),
                                            obj::int(3 * layout::ENV_CELLS_PER_ENTRY),
                                        ),
                                        l,
                                    ),
                                    obj::branch(
                                        obj::and(
                                            obj::eq(
                                                obj::var(env_tag),
                                                obj::int(value::OBJECT),
                                            ),
                                            // Both admitted shapes pass here. The
                                            // three-entry arm is short-circuited
                                            // first, so a `/a/` environment never
                                            // evaluates or reads its missing entry
                                            // 3; only the four-entry arm checks the
                                            // Number marker 1.
                                            obj::or(
                                                obj::eq(obj::var(env_count), obj::int(3)),
                                                obj::and(
                                                    obj::eq(obj::var(env_count), obj::int(4)),
                                                    obj::and(
                                                        obj::eq(
                                                            e.decoded(obj::var(marker_entry)),
                                                            obj::int(value::NUMBER),
                                                        ),
                                                        obj::eq(
                                                            e.read(obj::add(
                                                                obj::var(marker_entry),
                                                                obj::int(1),
                                                            )),
                                                            E::Float(1.0),
                                                        ),
                                                    ),
                                                ),
                                            ),
                                        ),
                                        vec![
                                            obj::branch(
                                                obj::eq(obj::var(count), obj::int(1)),
                                                vec![obj::assign(
                                                    rhs,
                                                    obj::call(
                                                        B::Get.call_index(),
                                                        vec![
                                                            E::Borrow(Box::new(obj::var(
                                                                args,
                                                            ))),
                                                            obj::int(0),
                                                        ],
                                                    ),
                                                    l,
                                                )],
                                                fail.clone(),
                                                l,
                                            ),
                                            obj::branch(
                                                obj::tag_is(obj::var(rhs), value::OBJECT),
                                                vec![
                                                    obj::assign(
                                                        raw,
                                                        obj::call(
                                                            objects.numeric_default_value,
                                                            vec![
                                                                obj::var(c),
                                                                obj::var(rhs),
                                                                E::Bool(false),
                                                            ],
                                                        ),
                                                        l,
                                                    ),
                                                    obj::matched(
                                                        &mut e,
                                                        raw,
                                                        value::value_result_schema(),
                                                        primitive,
                                                        err,
                                                        {
                                                            let mut success = vec![obj::assign(
                                                                number,
                                                                super::values::number_argument_with_mode(
                                                                    objects.number_parser(),
                                                                    c,
                                                                    obj::var(primitive),
                                                                    3,
                                                                ),
                                                                l,
                                                            )];
                                                            success.extend(tail.clone());
                                                            success
                                                        },
                                                        // Conversion errors propagate the
                                                        // original value; the brand/write tail
                                                        // never runs on this arm.
                                                        vec![obj::assign(
                                                            out,
                                                            value::result_err(obj::var(err), sp),
                                                            l,
                                                        )],
                                                    )?,
                                                ],
                                                {
                                                    let mut miss = vec![obj::assign(
                                                        number,
                                                        super::values::number_argument_with_mode(
                                                            objects.number_parser(),
                                                            c,
                                                            obj::var(rhs),
                                                            3,
                                                        ),
                                                        l,
                                                    )];
                                                    miss.extend(tail);
                                                    miss
                                                },
                                                l,
                                            ),
                                        ],
                                        fail.clone(),
                                        l,
                                    ),
                                ],
                                fail.clone(),
                                l,
                            ),
                        ],
                        fail.clone(),
                        l,
                    ),
                ],
                fail.clone(),
                l,
            ),
        ],
        fail,
        l,
    ));
    let body = e.finish(body);
    obj::declare(
        ir,
        stmts,
        "__compat_es5_regexp_lastindex_set",
        index,
        vec![c, code, receiver, args, callee],
        vec![
            carrier_schema.clone(),
            T::Int,
            value::schema(),
            T::Array(Box::new(value::schema())),
            value::schema(),
        ],
        value::logical_result_schema(),
        body,
        obj::var(out),
        l,
    );
    Ok(index)
}
