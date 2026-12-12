//! Positive source grammar for the private fixed-module runner.
use super::super::{ast as crate_lua_ast, parser, resolve};
use crate_lua_ast::{
    Args, AssignTarget, Block, Expr, Field, Name, NumberKind, Span, Stmt, Suffix, UnOp,
};

pub(crate) const NAME_LIMIT: usize = 64;
pub(crate) const SOURCE_LIMIT: usize = 16 * 1024;
pub(crate) const ROOT_WIDTH: usize = 2;
const BODY_LIMIT: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Main,
    Module,
}

#[derive(Debug)]
pub(crate) struct Refusal {
    pub origin: Origin,
    pub phase: &'static str,
    pub span: Span,
    pub message: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct At {
    pub origin: Origin,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scalar {
    Literal(u64),
    Read { binding: usize, key: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Request {
        binding: usize,
        site: usize,
        slot: i64,
    },
    Write {
        binding: usize,
        key: u64,
        value: u64,
    },
    Clear(usize),
    Collect(Vec<usize>),
    Return(Scalar),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Draft {
    name: Vec<u8>,
    entry: Vec<(At, Action)>,
    child: Child,
    root_width: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Child {
    pub binding: usize,
    pub returned: usize,
    pub allocate: At,
    pub fields: Vec<(At, u64)>,
    pub collect: At,
    pub roots: Vec<usize>,
    pub finish: At,
}

#[derive(Debug)]
pub(crate) struct FixedModulePlan(Draft);
impl FixedModulePlan {
    pub fn entry(&self) -> &[(At, Action)] {
        &self.0.entry
    }
    pub fn child(&self) -> &Child {
        &self.0.child
    }
}

struct Source {
    origin: Origin,
    chunk: crate_lua_ast::Chunk,
    resolution: resolve::Resolution,
}
impl Source {
    fn parse(origin: Origin, text: &str) -> Result<Self, Refusal> {
        let chunk = parser::parse_chunk(text.as_bytes()).map_err(|error| Refusal {
            origin,
            phase: "Parse",
            span: error.span,
            message: "invalid Lua syntax or text",
        })?;
        let resolution = resolve::resolve(&chunk);
        if !resolution.errors.is_empty() || !resolution.limits.is_empty() {
            return Err(Refusal {
                origin,
                phase: "Analyze",
                span: chunk.span,
                message: "invalid Lua bindings",
            });
        }
        Ok(Self {
            origin,
            chunk,
            resolution,
        })
    }
    fn at(&self, span: Span) -> At {
        At {
            origin: self.origin,
            span,
        }
    }
    fn refuse(&self, span: Span, message: &'static str) -> Refusal {
        Refusal {
            origin: self.origin,
            phase: "Plan",
            span,
            message,
        }
    }
    fn binder(&self, name: &Name) -> Option<usize> {
        self.resolution
            .bindings
            .iter()
            .position(|b| b.span == name.span && b.function_id == 0)
    }
    fn read(&self, expr: &Expr) -> Option<usize> {
        let Expr::Name { span, .. } = expr else {
            return None;
        };
        self.resolution
            .uses
            .iter()
            .find(|u| u.span == *span && u.function_id == 0)?
            .binding
    }
    fn direct_call<'a>(&self, expr: &'a Expr, spelling: &str) -> Option<(Span, &'a [Expr])> {
        let Expr::SuffixChain { base, steps, .. } = expr else {
            return None;
        };
        let Expr::Name { span, name } = base.as_ref() else {
            return None;
        };
        if !name.is(spelling)
            || !self
                .resolution
                .uses
                .iter()
                .any(|u| u.span == *span && u.binding.is_none() && u.function_id == 0)
        {
            return None;
        }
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
        Some((*span, args.exprs.as_slice()))
    }
    fn direct_literal<'a>(&self, expr: &'a Expr, spelling: &str) -> Option<(Span, &'a [u8])> {
        let (_, args) = self.direct_call(expr, spelling)?;
        let [Expr::String { span, bytes }] = args else {
            return None;
        };
        Some((*span, bytes))
    }
    fn collect(&self, expr: &Expr) -> bool {
        let Some((callee, args)) = self.direct_call(expr, "collectgarbage") else {
            return false;
        };
        match args {
            [Expr::String { bytes, .. }] => bytes == b"collect",
            [] | [Expr::Nil { .. }] => !self.resolution.bindings.iter().any(|binding| {
                binding.name == b"_ENV"
                    && binding.function_id == 0
                    && binding.visible_from <= callee.start
                    && callee.start < binding.visible_to
            }),
            _ => false,
        }
    }
}

fn local(stmt: &Stmt) -> Option<(&Name, &Expr)> {
    let Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    (!name.const_binding).then_some((&name.name, value))
}

fn number(expr: &Expr) -> Option<u64> {
    let Expr::Number {
        kind: NumberKind::Integer | NumberKind::Float,
        raw,
        ..
    } = expr
    else {
        return None;
    };
    let value = raw.parse::<f64>().ok()?;
    value.is_finite().then_some(value.to_bits())
}

fn key(expr: &Expr) -> Option<u64> {
    let f = f64::from_bits(number(expr)?);
    (f.fract() == 0.0 && (1.0..=16.0).contains(&f)).then_some(f.to_bits())
}

fn write_number(expr: &Expr) -> Option<u64> {
    match expr {
        Expr::Unary {
            op: UnOp::Neg,
            expr,
            ..
        } => Some((-f64::from_bits(number(expr)?)).to_bits()),
        _ => number(expr),
    }
}

struct Entry<'a> {
    source: &'a Source,
    name: &'a [u8],
    actions: Vec<(At, Action)>,
    visible: Vec<usize>,
    sites: usize,
    remaining: usize,
    collect_seen: bool,
}

impl Entry<'_> {
    fn push(&mut self, span: Span, action: Action) {
        self.actions.push((self.source.at(span), action));
    }
    fn live(&self, expr: &Expr) -> Option<usize> {
        self.source.read(expr).filter(|b| self.visible.contains(b))
    }
    fn walk(&mut self, block: &Block, depth: usize) -> Result<(), Refusal> {
        let src = self.source;
        if depth > 4 {
            return Err(src.refuse(block.span, "lexical block cap exceeded"));
        }
        let live_before = self.visible.len();
        for stmt in &block.stmts {
            let span = super::stmt_span(stmt);
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or_else(|| src.refuse(span, "statement cap exceeded"))?;
            match stmt {
                Stmt::Empty { .. } => (),
                Stmt::Do { body, .. } => self.walk(body, depth + 1)?,
                Stmt::Local { .. } => {
                    let (name, value) =
                        local(stmt).ok_or_else(|| src.refuse(span, "expected a request local"))?;
                    let (arg, bytes) = src.direct_literal(value, "require").ok_or_else(|| {
                        src.refuse(value.span(), "expected direct unshadowed literal require")
                    })?;
                    if bytes != self.name {
                        return Err(Refusal {
                            origin: Origin::Main,
                            phase: "Analyze",
                            span: arg,
                            message: "request name is not registered",
                        });
                    }
                    if self.sites == 2 {
                        return Err(src.refuse(value.span(), "only two request sites are admitted"));
                    }
                    let binding = src
                        .binder(name)
                        .ok_or_else(|| src.refuse(name.span, "unresolved request binding"))?;
                    self.push(
                        value.span(),
                        Action::Request {
                            binding,
                            site: self.sites,
                            slot: 0,
                        },
                    );
                    self.sites += 1;
                    self.visible.push(binding);
                }
                Stmt::Assign {
                    targets, values, ..
                } => {
                    let (
                        [
                            AssignTarget::Index {
                                table,
                                key: index,
                                nav: false,
                                ..
                            },
                        ],
                        [value],
                    ) = (targets.as_slice(), values.exprs.as_slice())
                    else {
                        return Err(src.refuse(span, "expected a numeric table field write"));
                    };
                    let binding = self.live(table).ok_or_else(|| {
                        src.refuse(table.span(), "expected a live request binding")
                    })?;
                    let key = key(index)
                        .ok_or_else(|| src.refuse(index.span(), "expected a fixed numeric key"))?;
                    let value = write_number(value).ok_or_else(|| {
                        src.refuse(value.span(), "expected a finite numeric literal")
                    })?;
                    self.push(
                        span,
                        Action::Write {
                            binding,
                            key,
                            value,
                        },
                    );
                }
                Stmt::Call { call, .. }
                    if src.collect(call)
                        && self.sites == 1
                        && self.visible.is_empty()
                        && !self.collect_seen =>
                {
                    self.collect_seen = true;
                    self.push(call.span(), Action::Collect(Vec::new()));
                }
                Stmt::Return { values, .. } if depth == 0 && self.sites == 2 => {
                    let [value] = values.exprs.as_slice() else {
                        return Err(src.refuse(span, "expected one scalar return"));
                    };
                    let scalar = if let Some(value) = number(value) {
                        Scalar::Literal(value)
                    } else if let Expr::SuffixChain { base, steps, .. } = value
                        && let [
                            Suffix::Index {
                                key: index,
                                nav: false,
                                ..
                            },
                        ] = steps.as_slice()
                        && let (Some(binding), Some(key)) = (self.live(base), key(index))
                    {
                        Scalar::Read { binding, key }
                    } else {
                        return Err(
                            src.refuse(value.span(), "expected a scalar or numeric field return")
                        );
                    };
                    self.push(value.span(), Action::Return(scalar));
                }
                _ => return Err(src.refuse(span, "outside the fixed-module entry grammar")),
            }
        }
        if depth != 0 {
            while self.visible.len() > live_before {
                let binding = self.visible.pop().expect("lexical suffix");
                self.push(block.span, Action::Clear(binding));
            }
        }
        Ok(())
    }
}

fn entry(main: &Source, name: &[u8]) -> Result<Vec<(At, Action)>, Refusal> {
    let mut walker = Entry {
        source: main,
        name,
        actions: Vec::new(),
        visible: Vec::new(),
        sites: 0,
        remaining: BODY_LIMIT,
        collect_seen: false,
    };
    walker.walk(&main.chunk.body, 0)?;
    if walker.sites != 2 || !matches!(walker.actions.last(), Some((_, Action::Return(_)))) {
        return Err(main.refuse(
            main.chunk.span,
            "expected two reachable requests and a scalar return",
        ));
    }
    Ok(walker.actions)
}

fn child(src: &Source) -> Result<Child, Refusal> {
    let stmts: Vec<_> = src
        .chunk
        .body
        .stmts
        .iter()
        .filter(|s| !matches!(s, Stmt::Empty { .. }))
        .collect();
    let [init, collect, ret] = stmts.as_slice() else {
        return Err(src.refuse(
            src.chunk.span,
            "expected table initializer, full collection and return",
        ));
    };
    let (name, value) =
        local(init).ok_or_else(|| src.refuse(super::stmt_span(init), "expected a table local"))?;
    let binding = src
        .binder(name)
        .ok_or_else(|| src.refuse(name.span, "unresolved module table binding"))?;
    let Expr::Table { fields, .. } = value else {
        return Err(src.refuse(value.span(), "expected a numeric table"));
    };
    if !(1..=16).contains(&fields.len()) {
        return Err(src.refuse(value.span(), "numeric table field cap"));
    }
    let fields = fields
        .iter()
        .map(|f| match f {
            Field::Item { span, value } => number(value)
                .map(|n| (src.at(*span), n))
                .ok_or_else(|| src.refuse(value.span(), "expected a finite numeric literal")),
            Field::Index { span, .. } | Field::Name { span, .. } => {
                Err(src.refuse(*span, "expected sequential numeric field"))
            }
        })
        .collect::<Result<_, _>>()?;
    let Stmt::Call { call, .. } = collect else {
        return Err(src.refuse(super::stmt_span(collect), "expected full collection"));
    };
    if !src.collect(call) {
        return Err(src.refuse(call.span(), "expected direct unshadowed full collection"));
    }
    let Stmt::Return { values, .. } = ret else {
        return Err(src.refuse(super::stmt_span(ret), "expected table return"));
    };
    let [returned] = values.exprs.as_slice() else {
        return Err(src.refuse(super::stmt_span(ret), "expected single table return"));
    };
    let returned_binding = src
        .read(returned)
        .filter(|b| *b == binding)
        .ok_or_else(|| {
            src.refuse(
                returned.span(),
                "return must use the original table binding",
            )
        })?;
    Ok(Child {
        binding,
        returned: returned_binding,
        allocate: src.at(value.span()),
        fields,
        collect: src.at(call.span()),
        roots: vec![binding],
        finish: src.at(returned.span()),
    })
}

pub(crate) fn validate_entry(main: &str, name: &[u8]) -> Result<(), Refusal> {
    entry(&Source::parse(Origin::Main, main)?, name).map(drop)
}

pub(crate) fn seal_bundle(
    main: &str,
    name: &[u8],
    module: &str,
) -> Result<FixedModulePlan, Refusal> {
    let main = Source::parse(Origin::Main, main)?;
    let entry = entry(&main, name)?;
    let module = Source::parse(Origin::Module, module)?;
    let child = child(&module)?;
    reseal(
        Draft {
            name: name.to_vec(),
            entry,
            child,
            root_width: ROOT_WIDTH,
        },
        &main,
        name,
        &module,
    )
}

fn reseal(
    draft: Draft,
    main: &Source,
    name: &[u8],
    module: &Source,
) -> Result<FixedModulePlan, Refusal> {
    let expected_entry = entry(main, name)?;
    let expected_child = child(module)?;
    // The only field reader returns a number. Prove presence by replaying
    // the sealed writes to this one request-name table in source order.
    let mut present = [false; 16];
    present[..expected_child.fields.len()].fill(true);
    for (at, action) in &expected_entry {
        match *action {
            Action::Write { key, .. } => present[f64::from_bits(key) as usize - 1] = true,
            Action::Return(Scalar::Read { key, .. })
                if !present[f64::from_bits(key) as usize - 1] =>
            {
                return Err(main.refuse(at.span, "numeric return field is not initialized"));
            }
            _ => {}
        }
    }
    let fail = |at: At, message| Refusal {
        origin: at.origin,
        phase: "Seal",
        span: at.span,
        message,
    };
    if draft.name != name {
        return Err(fail(
            main.at(main.chunk.span),
            "request name/slot map mismatch",
        ));
    }
    if draft.entry != expected_entry {
        let mismatch = draft
            .entry
            .iter()
            .zip(&expected_entry)
            .find(|(a, b)| a != b);
        let (at, message) = match mismatch {
            Some((
                (at, Action::Request { slot, .. }),
                (_, Action::Request { slot: expected, .. }),
            )) if slot != expected => (*at, "request name/slot map mismatch"),
            Some(((at, _), _)) => (*at, "entry order or binding mismatch"),
            None => (main.at(main.chunk.span), "entry length mismatch"),
        };
        return Err(fail(at, message));
    }
    if draft.child.returned != expected_child.returned {
        return Err(fail(expected_child.finish, "return binding mismatch"));
    }
    let width = 1 + draft.child.roots.len().max(1);
    if draft.child.roots != expected_child.roots
        || draft.root_width != width
        || width > super::S1A_ROOT_SLOTS as usize
    {
        return Err(fail(expected_child.collect, "root packet mismatch"));
    }
    if draft.child != expected_child {
        return Err(fail(expected_child.allocate, "module shape mismatch"));
    }
    Ok(FixedModulePlan(draft))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &[u8] = b"pd_fixed_bundle_fixture";
    const MAIN: &str = include_str!(
        "../../../../tests/fixtures/luajit/strict-fixed-module/after-last-local-and-collect.lua"
    );
    const MODULE: &str =
        include_str!("../../../../tests/fixtures/luajit/strict-fixed-module/module.lua");

    #[test]
    fn strict_fixed_module_refuses_mutated_draft_at_reseal() {
        let main = Source::parse(Origin::Main, MAIN).unwrap();
        let module = Source::parse(Origin::Module, MODULE).unwrap();
        let draft = seal_bundle(MAIN, NAME, MODULE).unwrap().0;
        assert!(reseal(draft.clone(), &main, NAME, &module).is_ok());
        for (index, expected) in [
            "request name/slot map mismatch",
            "return binding mismatch",
            "root packet mismatch",
            "entry order or binding mismatch",
        ]
        .into_iter()
        .enumerate()
        {
            let mut candidate = draft.clone();
            match index {
                0 => {
                    let (_, Action::Request { slot, .. }) = &mut candidate.entry[0] else {
                        unreachable!()
                    };
                    *slot = 1;
                }
                1 => candidate.child.returned += 1,
                2 => candidate.child.roots.clear(),
                3 => candidate.entry.swap(0, 1),
                _ => unreachable!(),
            }
            let error = reseal(candidate, &main, NAME, &module).unwrap_err();
            assert_eq!((error.phase, error.message), ("Seal", expected));
        }
    }

    #[test]
    fn strict_fixed_module_refuses_outside_signed_write_grammar() {
        for (from, to, offending, message) in [
            (
                "= 73",
                "= -1e309",
                "-1e309",
                "expected a finite numeric literal",
            ),
            (
                "= 73",
                "= -0x10",
                "-0x10",
                "expected a finite numeric literal",
            ),
            (
                "= 73",
                "= -2LL",
                "-2LL",
                "expected a finite numeric literal",
            ),
            (
                "= 73",
                "= -(-1)",
                "-(-1)",
                "expected a finite numeric literal",
            ),
            (
                "= 73",
                "= -(1)",
                "-(1)",
                "expected a finite numeric literal",
            ),
            (
                "= 73",
                "= -1 + 2",
                "-1 + 2",
                "expected a finite numeric literal",
            ),
            ("a[1]", "a[-1]", "-1", "expected a fixed numeric key"),
            (
                "return b[1]",
                "return -1",
                "-1",
                "expected a scalar or numeric field return",
            ),
        ] {
            let source = MAIN.replace(from, to);
            let err = seal_bundle(&source, NAME, MODULE).unwrap_err();
            assert_eq!(
                (err.origin, err.phase, err.message),
                (Origin::Main, "Plan", message)
            );
            assert_eq!(
                &source[err.span.start as usize..err.span.end as usize],
                offending
            );
        }
        let source = "local t = {-1}\ncollectgarbage('collect')\nreturn t\n";
        let err = seal_bundle(MAIN, NAME, source).unwrap_err();
        assert_eq!(
            (err.origin, err.phase, err.message),
            (Origin::Module, "Plan", "expected a finite numeric literal")
        );
        assert_eq!(
            &source[err.span.start as usize..err.span.end as usize],
            "-1"
        );
    }

    #[test]
    fn strict_fixed_module_reseal_refuses_changed_write_sign() {
        let text = MAIN.replace("= 73", "= -73.5");
        let main = Source::parse(Origin::Main, &text).unwrap();
        let module = Source::parse(Origin::Module, MODULE).unwrap();
        let mut draft = seal_bundle(&text, NAME, MODULE).unwrap().0;
        let (at, Action::Write { value, .. }) = &mut draft.entry[1] else {
            panic!("expected the first write");
        };
        assert_eq!(*value, (-73.5_f64).to_bits());
        *value = 73.5_f64.to_bits();
        let write = *at;
        let err = reseal(draft, &main, NAME, &module).unwrap_err();
        assert_eq!(
            (err.origin, err.phase, err.span, err.message),
            (
                Origin::Main,
                "Seal",
                write.span,
                "entry order or binding mismatch"
            )
        );
    }

    #[test]
    fn strict_fixed_module_only_resolves_direct_reachable_requests() {
        let first = format!(
            "local a = require('{}')\n",
            std::str::from_utf8(NAME).unwrap()
        );
        let second = first.replace("local a", "local b");
        let valid = format!("{first}-- require('other')\n{second}return b[1]\n");
        assert!(seal_bundle(&valid, NAME, MODULE).is_ok());
        let escaped = valid.replace("pd_fixed_bundle_fixture", "pd_fixed_bundle_\\102ixture");
        assert!(seal_bundle(&escaped, NAME, MODULE).is_ok());
        for src in [
            format!("local require = 0\n{first}{second}return b[1]"),
            format!(
                "local alias = require\n{}{second}return b[1]",
                first.replace("require(", "alias(")
            ),
            format!("require = 0\n{first}{second}return b[1]"),
            format!("local function unreachable()\n{first}end\n{second}return b[1]"),
            format!("local fake = \"{first}\"\n{second}return b[1]"),
            format!("--[[{first}]]\n{second}return b[1]"),
            format!("do\n{first}return 0\nend\n{second}return b[1]"),
        ] {
            assert_eq!(
                seal_bundle(&src, NAME, MODULE).unwrap_err().origin,
                Origin::Main,
                "{src}"
            );
        }
    }
}
