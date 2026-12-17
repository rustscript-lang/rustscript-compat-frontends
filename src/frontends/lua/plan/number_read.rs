//! Must-analysis for typed table reads and exact table lengths. Nothing
//! from this walk is stored in the draft: sealing repeats it on the plan.

use std::collections::{HashMap, HashSet};

use super::{
    BindingId, BindingPlan, BlockPlan, BuiltinOp, CompilerOp, ExprClass, ExprPlan, HostCallPlan,
    HostOrigin, NumericForProof, Phase, PlanDraft, PlanError, PlanErrorKind, PlanStmt, SiteOrigin,
    TargetPlan, Unit, ast, error, for_limit_receiver, loop_literal, numeric_for_header, unpack,
    weak_string_source_read,
};

pub(super) const POSITION: &str =
    "numeric table reads are only admitted in a local initializer or number-local assignment";
pub(super) const RECEIVER: &str = "a numeric table read requires a local initialized with {}";
pub(super) const KEY: &str = "a numeric table read requires a finite decimal literal key";

pub(super) const NAMED_POSITION: &str =
    "named number reads require a local initializer in the ordinary whole-chunk seal";
pub(super) const NAMED_RECEIVER: &str = "a named number read requires a fresh table local";
pub(super) const NAMED_KEY: &str =
    "a named number read requires a UTF-8 field not starting with __";

/// The generic `rawget` string read needs the implicit environment at the call.
const RAWGET_ENVIRONMENT: &str =
    "a rawget string read requires the implicit root environment at the call";

pub(super) fn field(expr: &ast::Expr) -> Option<(&ast::Expr, &ast::Name)> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        ast::Suffix::Field {
            name, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((base, name))
}

pub(super) fn index(expr: &ast::Expr) -> Option<(&ast::Expr, &ast::Expr)> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let [
        ast::Suffix::Index {
            key, nav: false, ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((base, key))
}

/// An index used as part of a larger operator expression is not a whole
/// local initializer/rebinding. Keep its own span when reporting that error.
/// Do not look inside calls here; the call planner owns those operands.
pub(super) fn index_in_value(expr: &ast::Expr) -> Option<ast::Span> {
    if index(expr).is_some() {
        return Some(expr.span());
    }
    match expr {
        ast::Expr::Paren { inner, .. } | ast::Expr::Unary { expr: inner, .. } => {
            index_in_value(inner)
        }
        ast::Expr::Binary { left, right, .. } => {
            index_in_value(left).or_else(|| index_in_value(right))
        }
        ast::Expr::BinaryChain { base, steps, .. } => index_in_value(base)
            .or_else(|| steps.iter().find_map(|step| index_in_value(&step.expr))),
        _ => None,
    }
}

pub(super) fn decimal_key(expr: &ast::Expr) -> Option<f64> {
    let (literal, sign) = match expr {
        ast::Expr::Unary {
            op: ast::UnOp::Neg,
            expr,
            ..
        } => (expr.as_ref(), -1.0),
        _ => (expr, 1.0),
    };
    let ast::Expr::Number {
        raw,
        kind: ast::NumberKind::Integer | ast::NumberKind::Float,
        ..
    } = literal
    else {
        return None;
    };
    let value = sign * raw.parse::<f64>().ok()?;
    value.is_finite().then_some(value)
}

fn key_bits(key: f64) -> u64 {
    // Same binary64 equality as the heap, including signed zero.
    if key == 0.0 { 0 } else { key.to_bits() }
}

/// The proven while step, or `None` when the body has no counter store.
///
/// An ascending store is a positive add. A descending store is a positive
/// subtract, recorded here as a negative step so the simulation follows the
/// same `n += step` update. `prove_bounded_while` refuses every other step,
/// and a loop that plans any trips at all must have a counter store, so the
/// caller expects `Some`. A `None` here means the proof and the simulation
/// disagree, which is a programming error rather than a source shape.
fn while_counter_step(body: &BlockPlan, counter: BindingId) -> Option<f64> {
    body.stmts.iter().find_map(|stmt| match stmt {
        PlanStmt::SetLocal {
            target: TargetPlan::Name { binding, .. },
            value: ExprPlan::BinaryAdd { rhs, .. },
            ..
        } if *binding == counter => match rhs.as_ref() {
            ExprPlan::Number { value, .. } => Some(*value),
            _ => None,
        },
        PlanStmt::SetLocal {
            target: TargetPlan::Name { binding, .. },
            value: ExprPlan::BinarySub { rhs, .. },
            ..
        } if *binding == counter => match rhs.as_ref() {
            ExprPlan::Number { value, .. } => Some(-*value),
            _ => None,
        },
        _ => None,
    })
}

fn numeric_looking_key(key: &str) -> bool {
    let key = key.trim();
    let unsigned = key.strip_prefix(['+', '-']).unwrap_or(key);
    key.parse::<f64>().is_ok()
        || ["0x", "0X", "0b", "0B"]
            .iter()
            .any(|prefix| unsigned.starts_with(prefix))
}

const MISSING: u8 = 1;
const NUMBER: u8 = 2;
const OTHER: u8 = 4;
// Like MISSING, but records the loss of a possibly present key. This lets
// the length diagnostic distinguish a hole from a possible extension.
const DELETED: u8 = 8;
const STRING: u8 = 16;
const ABSENT: u8 = MISSING | DELETED;
const PRESENT: u8 = NUMBER | STRING | OTHER;

// A maximum over the string alternatives, independent of other value
// classes. None with STRING set means an unknown string length.
#[derive(Clone, Copy)]
struct Entry {
    classes: u8,
    string_bytes: Option<usize>,
}

impl Entry {
    fn scalar(classes: u8) -> Self {
        Self {
            classes,
            string_bytes: None,
        }
    }

    fn join(self, rhs: Self) -> Self {
        let string_bytes = match (self.classes & STRING != 0, rhs.classes & STRING != 0) {
            (true, true) => self
                .string_bytes
                .zip(rhs.string_bytes)
                .map(|(a, b)| a.max(b)),
            (true, false) => self.string_bytes,
            (false, true) => rhs.string_bytes,
            (false, false) => None,
        };
        Self {
            classes: self.classes | rhs.classes,
            string_bytes,
        }
    }

    fn after_write(self, before: Self) -> Self {
        if self.classes == MISSING && before.classes & PRESENT != 0 {
            Self::scalar(DELETED)
        } else {
            self
        }
    }
}

// Lua strings are a separate key domain. A dynamic string write can modify
// any named entry but cannot establish presence at a particular field.
#[derive(Clone)]
struct NamedEntries {
    entries: HashMap<String, u8>,
    default: u8,
}

impl Default for NamedEntries {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            default: MISSING,
        }
    }
}

impl NamedEntries {
    fn at(&self, key: &str) -> u8 {
        self.entries.get(key).copied().unwrap_or(self.default)
    }

    fn write(&mut self, key: &str, classes: u8) {
        self.entries.insert(key.to_owned(), classes);
    }

    fn maybe_write(&mut self, classes: u8) {
        self.default |= classes;
        for entry in self.entries.values_mut() {
            *entry |= classes;
        }
    }

    fn join(&mut self, rhs: &Self) {
        for (key, entry) in &mut self.entries {
            *entry |= rhs.at(key);
        }
        for (key, entry) in &rhs.entries {
            self.entries
                .entry(key.clone())
                .or_insert(self.default | entry);
        }
        self.default |= rhs.default;
    }
}

#[derive(Clone)]
struct Table {
    named: NamedEntries,
    entries: HashMap<u64, Entry>,
    object_entries: HashMap<BindingId, Entry>,
    empty_constructor: bool,
    packed: bool,
    // Packed numeric slots whose value is still exactly the string literal the
    // pack wrote there. One bit per pack position (1..=PACK_MAX_WIDTH). A
    // definite write to the key clears its bit, an unknown numeric-key write
    // clears every bit, a branch join intersects the paths, and a rebinding
    // starts a fresh table with no bits.
    original_text: u32,
    // Unknown-key writes may hit any key, including one we have not seen yet.
    default: Entry,
    metatable: bool,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            named: NamedEntries::default(),
            entries: HashMap::new(),
            object_entries: HashMap::new(),
            empty_constructor: false,
            packed: false,
            original_text: 0,
            default: Entry::scalar(MISSING),
            metatable: false,
        }
    }
}

/// The one bit that names a pack position, or `None` for any other key.
fn pack_text_bit(key: u64) -> Option<u32> {
    let key = f64::from_bits(key);
    let width = f64::from(super::super::host_owner::PACK_MAX_WIDTH as u32);
    (key >= 1.0 && key <= width && key.fract() == 0.0).then(|| 1u32 << (key as u32 - 1))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BorderConflict {
    Metatable,
    UnknownKeyWrite,
    BelowMayBeMissing,
    AboveMayBePresent,
    AboveIsPresent,
}

impl Table {
    fn at(&self, key: u64) -> Entry {
        self.entries.get(&key).copied().unwrap_or(self.default)
    }

    fn object_at(&self, key: BindingId) -> Entry {
        self.object_entries
            .get(&key)
            .copied()
            .unwrap_or_else(|| Entry::scalar(MISSING))
    }

    fn join(&mut self, rhs: &Self) {
        for (key, possibilities) in &mut self.entries {
            *possibilities = possibilities.join(rhs.at(*key));
        }
        for (&key, &possibilities) in &rhs.entries {
            self.entries
                .entry(key)
                .or_insert(self.default.join(possibilities));
        }
        // Object keys are resolved table identities; a numeric unknown-key
        // write cannot reach them. Missing is their only default.
        for (key, possibilities) in &mut self.object_entries {
            *possibilities = possibilities.join(rhs.object_at(*key));
        }
        for (&key, &possibilities) in &rhs.object_entries {
            self.object_entries
                .entry(key)
                .or_insert(Entry::scalar(MISSING).join(possibilities));
        }
        self.named.join(&rhs.named);
        self.empty_constructor &= rhs.empty_constructor;
        self.packed |= rhs.packed;
        // Only a slot that is still the original string on every path keeps
        // its provenance; one rewritten branch cancels it.
        self.original_text &= rhs.original_text;
        self.default = self.default.join(rhs.default);
        self.metatable |= rhs.metatable;
    }

    fn write(&mut self, key: u64, value: Entry) {
        self.entries.insert(key, value.after_write(self.at(key)));
        // A definite write replaces the pack's string even when it repeats the
        // same text, so the slot is no longer a pack source.
        if let Some(bit) = pack_text_bit(key) {
            self.original_text &= !bit;
        }
    }

    fn maybe_write(&mut self, value: Entry) {
        self.default = self.default.join(value.after_write(self.default));
        for possibilities in self.entries.values_mut() {
            *possibilities = possibilities.join(value.after_write(*possibilities));
        }
        // The unknown numeric key may be any pack position.
        self.original_text = 0;
    }

    /// Whether the selected key still holds exactly the string the pack wrote.
    fn keeps_pack_text(&self, key: u64) -> bool {
        pack_text_bit(key).is_some_and(|bit| self.original_text & bit != 0)
    }

    fn exact_length(&self) -> Result<u32, &'static str> {
        if self.metatable {
            return Err(
                "numeric for rawlen bound requires an exact length: the table may have had a metatable set",
            );
        }
        // A non-nil value of any class counts. Untracked keys always have
        // MISSING in their possibilities, so the scan stops at or before
        // the first untracked key, even after an unknown-key write.
        for key in 1.. {
            let possibilities = self.at(key_bits(f64::from(key))).classes;
            if possibilities & PRESENT == 0 {
                return Ok(key - 1);
            }
            if possibilities & ABSENT != 0 {
                return Err(if possibilities & DELETED != 0 {
                    "numeric for rawlen bound requires an exact length: a key below the prefix may be missing"
                } else {
                    "numeric for rawlen bound requires an exact length: the next key may be present"
                });
            }
        }
        unreachable!("the table has finitely many tracked keys")
    }

    /// The one border `#t` may answer: every key in `1..=n` is present on
    /// every path, and no positive integral key above `n` is present on any
    /// path. `raw_sequence_len` answers the first prefix, so this is exactly
    /// the condition under which the first prefix is the unique border.
    ///
    /// Keys of another type are distinct heap keys and cannot move that
    /// border, so only positive integral keys are read here.
    fn unique_border(&self) -> Result<u32, &'static str> {
        self.unique_border_conflict()
            .map_err(Self::border_diagnostic)
    }

    fn border_diagnostic(conflict: BorderConflict) -> &'static str {
        match conflict {
            BorderConflict::Metatable => {
                "table length requires a proven unique sequence border: the table may have had a metatable set"
            }
            BorderConflict::UnknownKeyWrite => {
                "table length requires a proven unique sequence border: an unknown key write may leave any key present"
            }
            BorderConflict::BelowMayBeMissing => {
                "table length requires a proven unique sequence border: a key below the border may be missing"
            }
            BorderConflict::AboveMayBePresent => {
                "table length requires a proven unique sequence border: a key above the border may be present"
            }
            BorderConflict::AboveIsPresent => {
                "table length requires a proven unique sequence border: a key above the border is present"
            }
        }
    }

    /// The same unique border, reported as a numeric-for `rawlen` bound. A
    /// chunk that also reads terminal `#t` needs the loop and the operator to
    /// snapshot one border that both runtimes agree on, so the refusal names
    /// the loop bound rather than the later `#t`.
    fn unique_border_for_rawlen_loop(&self) -> Result<u32, &'static str> {
        self.unique_border_conflict().map_err(|conflict| match conflict {
            BorderConflict::Metatable => {
                "numeric for rawlen bound requires a proven unique table border: the table may have had a metatable set"
            }
            BorderConflict::UnknownKeyWrite => {
                "numeric for rawlen bound requires a proven unique table border: an unknown key write may leave any key present"
            }
            BorderConflict::BelowMayBeMissing => {
                "numeric for rawlen bound requires a proven unique table border: a key below the border may be missing"
            }
            BorderConflict::AboveMayBePresent => {
                "numeric for rawlen bound requires a proven unique table border: a key above the border may be present"
            }
            BorderConflict::AboveIsPresent => {
                "numeric for rawlen bound requires a proven unique table border: a key above the border is present"
            }
        })
    }

    fn unique_border_conflict(&self) -> Result<u32, BorderConflict> {
        if self.metatable {
            return Err(BorderConflict::Metatable);
        }
        self.numeric_border()
    }

    fn numeric_border(&self) -> Result<u32, BorderConflict> {
        // An unknown-key write may create any key, including one above the
        // border this walk could stop at, so no border is provable then.
        if self.default.classes & PRESENT != 0 {
            return Err(BorderConflict::UnknownKeyWrite);
        }
        let mut border = 0u32;
        while let Some(next) = border.checked_add(1) {
            let classes = self.at(key_bits(f64::from(next))).classes;
            if classes & PRESENT == 0 {
                break;
            }
            // A key that may be present on one path and missing on another
            // stops the definite prefix here. It is the border candidate
            // unless a definitely present key sits above it, which makes it an
            // interior hole under a later present key.
            if classes & ABSENT != 0 {
                let above = self.entries.iter().any(|(bits, possibilities)| {
                    let key = f64::from_bits(*bits);
                    key >= 1.0
                        && key.fract() == 0.0
                        && key > f64::from(next)
                        && possibilities.classes & PRESENT != 0
                        && possibilities.classes & ABSENT == 0
                });
                return Err(if above {
                    BorderConflict::BelowMayBeMissing
                } else {
                    BorderConflict::AboveMayBePresent
                });
            }
            border = next;
        }
        // Decide both facts before returning so the diagnostic cannot depend
        // on map iteration order: a definitely present later key always wins
        // over one that is only present on some path.
        let mut may_be_present = false;
        let mut is_present = false;
        for (bits, possibilities) in &self.entries {
            let key = f64::from_bits(*bits);
            if !(key >= 1.0 && key.fract() == 0.0) || key <= f64::from(border) {
                continue;
            }
            if possibilities.classes & PRESENT == 0 {
                continue;
            }
            if possibilities.classes & ABSENT == 0 {
                is_present = true;
            } else {
                may_be_present = true;
            }
        }
        if is_present {
            return Err(BorderConflict::AboveIsPresent);
        }
        if may_be_present {
            return Err(BorderConflict::AboveMayBePresent);
        }
        Ok(border)
    }
}

#[derive(Clone)]
struct State {
    tables: Vec<Table>,
    locals: Vec<Option<ExprClass>>,
    string_bytes: Vec<Option<usize>>,
    // A certified loop gives this index an exact value at each statement.
    // The third field is the amount a while-counter store adds. Numeric for
    // sets the index explicitly and keeps 1 so a store still adds one.
    counter: Option<(BindingId, f64, f64)>,
}

impl State {
    fn new(bindings: usize) -> Self {
        Self {
            tables: vec![Table::default(); bindings],
            locals: vec![None; bindings],
            string_bytes: vec![None; bindings],
            counter: None,
        }
    }

    fn bind(&mut self, binding: BindingId, value: &ExprPlan) {
        self.locals[binding] = self.class(value);
        self.string_bytes[binding] = self.string_bound(value);
        // Rebinding kills the previous table's facts. A numeric list then
        // establishes only its own one-based keys on the fresh table.
        let mut table = Table {
            empty_constructor: matches!(value, ExprPlan::Table { .. }),
            ..Table::default()
        };
        if let ExprPlan::NumericList { items, .. } = value {
            for (key, _) in super::numeric_list_entries(items) {
                table.entries.insert(key_bits(key), Entry::scalar(NUMBER));
            }
        }
        if let ExprPlan::PackTable { args, .. } = value {
            table.packed = true;
            table.named.write("n", NUMBER);
            for (offset, (_, value)) in args.iter().enumerate() {
                let entry = match value {
                    super::PackLiteral::Nil => continue,
                    super::PackLiteral::Number(_) => Entry::scalar(NUMBER),
                    super::PackLiteral::Text(text) => {
                        // The pack published exactly these decoded UTF-8 bytes
                        // under this one-based position.
                        table.original_text |= 1 << offset;
                        Entry {
                            classes: STRING,
                            string_bytes: Some(text.len()),
                        }
                    }
                };
                table.entries.insert(key_bits((offset + 1) as f64), entry);
            }
        }
        self.tables[binding] = table;
    }

    fn string_bound(&self, expr: &ExprPlan) -> Option<usize> {
        match expr {
            ExprPlan::String { value, .. } => Some(value.len()),
            ExprPlan::Local { binding, .. } => self.string_bytes[*binding],
            _ => None,
        }
    }

    fn class(&self, expr: &ExprPlan) -> Option<ExprClass> {
        match expr {
            ExprPlan::Local { binding, .. } => self.locals[*binding],
            _ => super::expr_class(&[], expr),
        }
    }
}

fn is_unpack_initializer(stmt: &PlanStmt) -> bool {
    matches!(
        stmt,
        PlanStmt::Local {
            value: ExprPlan::Unpack { .. },
            ..
        } | PlanStmt::UnpackLocals { .. }
    )
}

pub(super) fn prove(
    draft: &PlanDraft<'_>,
    trips: Option<u32>,
    phase: Phase,
    ordinary_chunk: bool,
) -> Result<Option<NumericForProof>, PlanError> {
    let has_unpack = draft.chunk.stmts.iter().any(is_unpack_initializer);
    let has_reads = draft
        .calls
        .iter()
        .any(|call| call.origin == HostOrigin::Compiler(CompilerOp::ReadNumber));
    let has_named_reads = draft
        .calls
        .iter()
        .any(|call| call.origin == HostOrigin::Compiler(CompilerOp::ReadNamedNumber));
    let has_concat = draft
        .calls
        .iter()
        .any(|call| call.origin == HostOrigin::Compiler(CompilerOp::ConcatStrings));
    let has_table_length = draft
        .calls
        .iter()
        .any(|call| call.origin == HostOrigin::TableLength);
    let has_pack = draft.calls.iter().any(|call| {
        matches!(
            call.origin,
            HostOrigin::Compiler(CompilerOp::PackTable | CompilerOp::PackTableText)
        )
    });
    if !has_reads
        && !has_unpack
        && !has_named_reads
        && !has_concat
        && !has_table_length
        && !has_pack
        && !draft
            .sites
            .iter()
            .any(|site| site.origin == SiteOrigin::LocalInitializer)
        && !draft
            .chunk
            .stmts
            .iter()
            .any(|stmt| matches!(stmt, PlanStmt::NumericFor { .. }))
    {
        return Ok(None);
    }
    let mut state = State::new(draft.bindings.len());
    let mut proof = Proof {
        unit: draft.unit,
        sites: &draft.sites,
        calls: &draft.calls,
        bindings: &draft.bindings,
        trips,
        numeric_for: None,
        has_reads,
        has_named_reads,
        has_table_length,
        phase,
    };
    proof.statements(&draft.chunk.stmts, &mut state, false, ordinary_chunk)?;
    text_slot_consumers(draft, phase)?;
    Ok(proof.numeric_for)
}

/// The narrow consumer rule for a single-slot packed-text binding.
///
/// The local is an existing `ProvenStringLocal`, whose generic consumers —
/// `#s`, concatenation, a write value, an argument — would otherwise admit it.
/// This round proves only the direct `return s` value (and no use at all), so
/// the same source use check runs in the planner and in the seal instead of
/// widening the shared string-local classification.
fn text_slot_consumers(draft: &PlanDraft<'_>, phase: Phase) -> Result<(), PlanError> {
    let text: Vec<BindingId> = draft
        .chunk
        .stmts
        .iter()
        .filter_map(|stmt| match stmt {
            PlanStmt::Local {
                binding,
                value:
                    ExprPlan::Unpack {
                        result: unpack::ResultPlan::Text { .. },
                        ..
                    },
                ..
            } => Some(*binding),
            _ => None,
        })
        .collect();
    if text.is_empty() {
        return Ok(());
    }
    // The one admitted position: the whole value of a return statement.
    let returned: Vec<ast::Span> = draft
        .unit
        .chunk()
        .body
        .stmts
        .iter()
        .filter_map(|stmt| match stmt {
            ast::Stmt::Return { values, .. } => match values.exprs.as_slice() {
                [ast::Expr::Name { span, .. }] => Some(*span),
                _ => None,
            },
            _ => None,
        })
        .collect();
    for use_site in &draft.unit.resolution().uses {
        let Some(binding) = use_site.binding else {
            continue;
        };
        if text.contains(&binding) && !returned.contains(&use_site.span) {
            return Err(unpack::text_consumer_refusal(
                draft.unit,
                phase,
                use_site.span,
            ));
        }
    }
    Ok(())
}

/// The declaration needs a scalar class before planning its consumers. Reuse
/// the same transfer rules on the already planned prefix; sealing walks the
/// whole chunk afresh and compares each result against the recorded proof.
pub(super) fn unpack_receiver(
    planner: &super::Planner<'_, '_>,
    prefix: &[PlanStmt],
    receiver: (ast::Span, BindingId),
    origin: unpack::ReceiverOrigin,
    quad_statement: Option<ast::Span>,
) -> Result<UnpackReceiver, PlanError> {
    let mut state = State::new(planner.bindings.len());
    let mut proof = Proof {
        unit: planner.unit,
        sites: &planner.sites,
        calls: &planner.calls,
        bindings: &planner.bindings,
        trips: super::prove_bounded_while(planner.unit, prefix, Phase::Plan)?,
        numeric_for: None,
        has_reads: false,
        has_named_reads: planner
            .calls
            .iter()
            .any(|call| call.origin == HostOrigin::Compiler(CompilerOp::ReadNamedNumber)),
        has_table_length: planner
            .calls
            .iter()
            .any(|call| call.origin == HostOrigin::TableLength),
        phase: Phase::Plan,
    };
    proof.statements(prefix, &mut state, true, false)?;
    let (_, default_end) =
        proof.checked_unpack_table(receiver, origin, &state, prefix, quad_statement)?;
    Ok(UnpackReceiver(
        state.tables.swap_remove(receiver.1),
        default_end,
    ))
}

struct Proof<'a, 'u> {
    unit: &'a Unit<'u>,
    sites: &'a [super::SitePlan],
    calls: &'a [HostCallPlan],
    bindings: &'a [BindingPlan],
    trips: Option<u32>,
    numeric_for: Option<NumericForProof>,
    has_reads: bool,
    has_named_reads: bool,
    has_table_length: bool,
    phase: Phase,
}

enum LengthPosition<'a> {
    OrdinaryLocal(&'a [PlanStmt]),
    OrdinaryTerminal(&'a [PlanStmt]),
    Other,
}

pub(super) struct UnpackReceiver(Table, Option<u32>);

impl UnpackReceiver {
    pub(super) fn slots<const N: usize>(
        &self,
        unit: &Unit<'_>,
        phase: Phase,
        span: ast::Span,
        operands: &unpack::Operands,
        text: bool,
    ) -> Result<[unpack::Slot; N], PlanError> {
        unpack_slots((&self.0, self.1), unit, phase, span, operands, text)
    }
}

fn unpack_slots<const N: usize>(
    receiver: (&Table, Option<u32>),
    unit: &Unit<'_>,
    phase: Phase,
    span: ast::Span,
    operands: &unpack::Operands,
    text: bool,
) -> Result<[unpack::Slot; N], PlanError> {
    let mut slots = [unpack::Slot::Absent; N];
    prove_unpack_slots(receiver, unit, phase, span, operands, text, &mut slots)?;
    Ok(slots)
}

fn prove_unpack_slots(
    (table, default_end): (&Table, Option<u32>),
    unit: &Unit<'_>,
    phase: Phase,
    span: ast::Span,
    operands: &unpack::Operands,
    text: bool,
    slots: &mut [unpack::Slot],
) -> Result<(), PlanError> {
    let refuse = |at, shape| unpack::refuse(unit, phase, at, shape);
    let end = match (operands.end(), default_end) {
        (Some(end), _) => i64::from(end),
        (None, Some(end)) => i64::from(end),
        (None, None) => i64::from(table.unique_border_conflict().map_err(|_| {
            refuse(
                operands.end_span(),
                "table.unpack default end requires a proven unique sequence border",
            )
        })?),
    };
    let start = i64::from(operands.start());
    if end - start + 1 > 32 {
        return Err(refuse(span, "table.unpack range width exceeds 32"));
    }
    // The text route names exactly one slot: one destination and `k,k`.
    let text_key = text.then(|| operands.text_key()).flatten();
    for ((position, result), key) in slots.iter_mut().enumerate().zip(start..=end) {
        // Padded positions never enter the loop. A default border is bounded
        // by the admitted table writes, not by the syntax of explicit bounds.
        let key = i32::try_from(key)
            .map_err(|_| refuse(span, "table.unpack selected key exceeds i32"))?;
        let classes = table.at(key_bits(f64::from(key))).classes;
        if classes == NUMBER {
            *result = unpack::Slot::Number(key);
        } else if classes == STRING
            && text_key == Some(key)
            && table.keeps_pack_text(key_bits(f64::from(key)))
        {
            // A lexical `_ENV` at the call means the `table` name may not
            // reach the builtin, so the packed slot has no source proof.
            if !super::uses_implicit_root_env(unit, operands.namespace_span()) {
                return Err(unpack::text_environment_refusal(
                    unit,
                    phase,
                    operands.namespace_span(),
                ));
            }
            *result = unpack::Slot::Text(key);
        } else if classes & PRESENT == 0 {
            *result = unpack::Slot::Absent;
        } else {
            return Err(match position {
                0 => refuse(
                    operands.start_span(),
                    "table.unpack first key must be definitely numeric or absent",
                ),
                1 => refuse(
                    span,
                    "table.unpack second key must be definitely numeric or absent",
                ),
                2 => refuse(
                    span,
                    "table.unpack third key must be definitely numeric or absent",
                ),
                _ => refuse(
                    span,
                    "table.unpack fourth key must be definitely numeric or absent",
                ),
            });
        }
    }
    Ok(())
}

impl Proof<'_, '_> {
    fn check(&self, expr: &ExprPlan, state: &State) -> Result<(), PlanError> {
        self.check_read(expr, state, false)
    }

    fn check_read(
        &self,
        expr: &ExprPlan,
        state: &State,
        proven_empty_metatable: bool,
    ) -> Result<(), PlanError> {
        let (span, table, key) = match expr {
            ExprPlan::ReadNumber {
                span, table, key, ..
            } => {
                let ExprPlan::Number { value, .. } = key.as_ref() else {
                    unreachable!("checked numeric read key");
                };
                (*span, table.as_ref(), Ok(key_bits(*value)))
            }
            ExprPlan::ReadNamedNumber {
                span, table, name, ..
            } => (*span, table.as_ref(), Err(name.as_str())),
            _ => return Ok(()),
        };
        // Both walks check the receiver resolves to a fresh table declaration.
        let ExprPlan::Local { binding, .. } = table else {
            unreachable!("checked read receiver");
        };
        let table = &state.tables[*binding];
        let shape = if table.metatable && !proven_empty_metatable {
            "the read table may have had a metatable set"
        } else {
            let classes = match key {
                Ok(bits) => table.at(bits).classes,
                Err(name) => table.named.at(name),
            };
            match classes {
                NUMBER => return Ok(()),
                absent if absent & PRESENT == 0 => "this key is missing at the read",
                non_number if non_number & !(STRING | OTHER) == 0 => {
                    "this key holds a non-number at the read"
                }
                _ => "not every path establishes a number at this key",
            }
        };
        Err(error(
            self.unit,
            self.phase,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        ))
    }

    fn check_table_length(
        &self,
        expr: &ExprPlan,
        state: &State,
        position: LengthPosition<'_>,
    ) -> Result<(), PlanError> {
        let ExprPlan::TableLength { operand, .. } = expr else {
            return Ok(());
        };
        // The planner and the seal both checked that the operand resolves to
        // the declaration of a fresh table; this walk only reads its contents.
        let ExprPlan::Local { binding, .. } = operand.as_ref() else {
            unreachable!("checked table-length operand")
        };
        let table = state.tables.get(*binding).ok_or_else(|| {
            error(
                self.unit,
                self.phase,
                operand.span(),
                PlanErrorKind::ForeignBinding { binding: *binding },
            )
        })?;
        let absent = table.metatable
            && match position {
                LengthPosition::OrdinaryLocal(prefix) => {
                    self.local_length_after_collect(prefix, *binding)
                }
                LengthPosition::OrdinaryTerminal(prefix) => {
                    self.absent_length_metamethod(prefix, *binding)
                        || self.detaches_metatable(prefix, *binding)
                }
                LengthPosition::Other => false,
            };
        let border = if absent {
            table.numeric_border().map_err(Table::border_diagnostic)
        } else {
            table.unique_border()
        };
        border.map(|_| ()).map_err(|shape| {
            error(
                self.unit,
                self.phase,
                operand.span(),
                PlanErrorKind::UnsupportedExpression { shape },
            )
        })
    }

    /// The ordinary terminal proof continues to account for every site.
    fn absent_length_metamethod(&self, prefix: &[PlanStmt], receiver: BindingId) -> bool {
        let (site, collection) = match self.sites {
            [site] => (site, None),
            [site, collect] => (site, Some(collect)),
            _ => return false,
        };
        self.prove_absent_length_metamethod(prefix, receiver, site, collection, None)
    }

    fn local_length_after_collect(&self, prefix: &[PlanStmt], receiver: BindingId) -> bool {
        let [attach, collect, ..] = self.sites else {
            return false;
        };
        // Both sites must occur in this prefix, in order. Later sites are
        // checked by their own statements and provide no evidence for this read.
        self.prove_absent_length_metamethod(prefix, receiver, attach, Some(collect), None)
    }

    /// Recognize a closed straight-line prefix. The unique attachment tells
    /// us whose raw field matters. Nothing else may alias either local,
    /// change write dispatch, or call into the runtime (apart from the
    /// existing constructor and direct store operations and one full GC).
    fn prove_absent_length_metamethod(
        &self,
        prefix: &[PlanStmt],
        receiver: BindingId,
        site: &super::SitePlan,
        collection: Option<&super::SitePlan>,
        empty_meta: Option<BindingId>,
    ) -> bool {
        if collection.is_some_and(|collect| {
            collect.origin != SiteOrigin::CallStatement
                || collect.decision.op() != BuiltinOp::CollectGarbageCollect
                || !super::uses_implicit_root_env(self.unit, collect.callee_span)
        }) {
            return false;
        }
        let [
            ExprPlan::Local { binding: owner, .. },
            ExprPlan::Local { binding: meta, .. },
        ] = site.args.as_slice()
        else {
            return false;
        };
        if *owner != receiver
            || owner == meta
            || empty_meta.is_some_and(|expected| *meta != expected)
            || site.origin != SiteOrigin::CallStatement
            || site.decision.op() != BuiltinOp::SetMetatable
            || !matches!(&site.callee, ExprPlan::GlobalName { name, .. } if name == "setmetatable")
            || !super::uses_implicit_root_env(self.unit, site.callee_span)
        {
            return false;
        }

        let mut fresh = std::collections::HashSet::new();
        let mut attached = false;
        let mut present = false;
        let mut collected = false;
        let literal = |expr: &ExprPlan| {
            matches!(
                expr,
                ExprPlan::Nil { .. }
                    | ExprPlan::Bool { .. }
                    | ExprPlan::Number { .. }
                    | ExprPlan::String { .. }
            )
        };
        for stmt in prefix {
            match stmt {
                PlanStmt::Local { binding, value, .. } => match value {
                    ExprPlan::Table { .. } => {
                        fresh.insert(*binding);
                    }
                    ExprPlan::NumericList { .. } if binding != meta => {
                        fresh.insert(*binding);
                    }
                    _ if literal(value) => {}
                    _ => return false,
                },
                PlanStmt::Call {
                    call: ExprPlan::Call { site: id, .. },
                    ..
                } if *id == site.id
                    && !attached
                    && fresh.contains(owner)
                    && fresh.contains(meta) =>
                {
                    attached = true;
                }
                PlanStmt::Call {
                    call: ExprPlan::Call { site: id, .. },
                    ..
                } if attached
                    && !present
                    && !collected
                    && collection.is_some_and(|collect| {
                        *id == collect.id
                            && collect.roots.contains(owner)
                            && collect.roots.contains(meta)
                    }) =>
                {
                    // The single attachment has no weak mode, and fresh
                    // tables and scalar writes introduce no finalizers or
                    // callbacks. Full GC preserves the rooted table's keys.
                    collected = true;
                }
                PlanStmt::Assign { target, value, .. } if literal(value) => {
                    // The plan carries decoded string bytes. An unmodeled
                    // key could name a metamethod, so never skip that write.
                    let (table, name) = match target {
                        TargetPlan::Field { table, name, .. } => (table, Some(name.as_str())),
                        TargetPlan::Index { table, key, .. } => match key.as_ref() {
                            ExprPlan::Number { .. } => (table, None),
                            ExprPlan::String { value, .. } => (table, Some(value.as_str())),
                            _ => return false,
                        },
                        TargetPlan::Name { .. } => return false,
                    };
                    let ExprPlan::Local { binding, .. } = table.as_ref() else {
                        return false;
                    };
                    if !fresh.contains(binding) || empty_meta == Some(*binding) {
                        return false;
                    }
                    if binding == meta {
                        match name {
                            Some("__len") => present = !matches!(value, ExprPlan::Nil { .. }),
                            Some(name) if name.starts_with("__") => return false,
                            _ => {}
                        }
                    }
                }
                PlanStmt::Skipped {
                    reason: super::SkipReason::EmptyStatement,
                    ..
                } => {}
                _ => return false,
            }
        }
        attached && !present && collected == collection.is_some()
    }

    /// Prove only this terminal receiver's detach, without clearing the
    /// sticky metatable fact or replacing the separate numeric border walk.
    fn detaches_metatable(&self, prefix: &[PlanStmt], receiver: BindingId) -> bool {
        let meta = match self.sites {
            [_detach] => None,
            [attach, _detach] => match attach.args.as_slice() {
                [_, ExprPlan::Local { binding, .. }] if *binding != receiver => Some(*binding),
                _ => return false,
            },
            _ => return false,
        };
        let mut source_calls = self
            .calls
            .iter()
            .enumerate()
            .filter(|(_, call)| matches!(call.origin, HostOrigin::Source(_)));
        let mut fresh = HashSet::new();
        let mut next_site = 0;
        let literal = |expr: &ExprPlan| {
            matches!(
                expr,
                ExprPlan::Nil { .. }
                    | ExprPlan::Bool { .. }
                    | ExprPlan::Number { .. }
                    | ExprPlan::String { .. }
            )
        };

        for stmt in prefix {
            match stmt {
                PlanStmt::Local { binding, value, .. } => match value {
                    ExprPlan::Table { .. } => {
                        if !fresh.insert(*binding) {
                            return false;
                        }
                    }
                    ExprPlan::NumericList { .. } if Some(*binding) != meta => {
                        if !fresh.insert(*binding) {
                            return false;
                        }
                    }
                    _ if literal(value) => {}
                    _ => return false,
                },
                PlanStmt::Call {
                    span: stmt_span,
                    call: ExprPlan::Call { site: id, span },
                } => {
                    let (Some(site), Some((ordinal, call))) =
                        (self.sites.get(next_site), source_calls.next())
                    else {
                        return false;
                    };
                    if *id as usize != next_site
                        || site.id != *id
                        || *stmt_span != *span
                        || site.span != *span
                        || site.origin != SiteOrigin::CallStatement
                        || site.decision.op() != BuiltinOp::SetMetatable
                        || ordinal != site.call as usize
                        || call.id != site.call
                        || call.span != *span
                        || call.origin != HostOrigin::Source(*id)
                        || call.target.name != "lua_internal::set_metatable"
                        || call.target.params.len() != 2
                        || !matches!(&site.callee, ExprPlan::GlobalName { name, span }
                            if name == "setmetatable" && *span == site.callee_span)
                        || !super::uses_implicit_root_env(self.unit, site.callee_span)
                    {
                        return false;
                    }
                    let [
                        ExprPlan::Local {
                            binding, use_span, ..
                        },
                        target,
                    ] = site.args.as_slice()
                    else {
                        return false;
                    };
                    if *binding != receiver
                        || !fresh.contains(binding)
                        || !self.resolves_to(*use_span, Some(receiver))
                    {
                        return false;
                    }
                    let expected_attach = meta.filter(|_| next_site == 0);
                    match (expected_attach, target) {
                        (
                            Some(meta),
                            ExprPlan::Local {
                                binding, use_span, ..
                            },
                        ) if *binding == meta
                            && fresh.contains(binding)
                            && self.resolves_to(*use_span, Some(meta)) => {}
                        (None, ExprPlan::Nil { .. }) => {}
                        _ => return false,
                    }
                    next_site += 1;
                }
                PlanStmt::Assign { target, value, .. } if literal(value) => {
                    let (table, name) = match target {
                        TargetPlan::Field { table, name, .. } => (table, Some(name.as_str())),
                        TargetPlan::Index { table, key, .. } => match key.as_ref() {
                            ExprPlan::Number { .. } => (table, None),
                            ExprPlan::String { value, .. } => (table, Some(value.as_str())),
                            _ => return false,
                        },
                        TargetPlan::Name { .. } => return false,
                    };
                    let ExprPlan::Local {
                        binding, use_span, ..
                    } = table.as_ref()
                    else {
                        return false;
                    };
                    if !fresh.contains(binding) || !self.resolves_to(*use_span, Some(*binding)) {
                        return false;
                    }
                    // Protection is checked on the currently attached table
                    // even when the second argument is nil. No weak modes or
                    // other metamethod writes are modeled by this proof.
                    if Some(*binding) == meta
                        && name.is_some_and(|name| name.starts_with("__") && name != "__len")
                    {
                        return false;
                    }
                }
                PlanStmt::Skipped {
                    reason: super::SkipReason::EmptyStatement,
                    ..
                } => {}
                _ => return false,
            }
        }
        next_site == self.sites.len() && source_calls.next().is_none()
    }

    fn resolves_to(&self, span: ast::Span, binding: Option<BindingId>) -> bool {
        self.unit
            .use_at(span)
            .is_some_and(|name| name.binding == binding && name.function_id == 0)
    }

    fn check_rawget(&self, expr: &ExprPlan, state: &State) -> Result<Option<Entry>, PlanError> {
        let ExprPlan::Call { span, site } = expr else {
            return Ok(None);
        };
        let site = &self.sites[*site as usize];
        if site.origin != SiteOrigin::LocalInitializer
            || site.decision.op() != BuiltinOp::RawGetObject
        {
            return Ok(None);
        }
        let [ExprPlan::Local { binding, .. }, key] = site.args.as_slice() else {
            unreachable!("checked rawget operands")
        };
        let table = &state.tables[*binding];
        let possibilities = match key {
            ExprPlan::Number { value, .. } => table.at(key_bits(*value)),
            ExprPlan::Local { binding, .. } => table.object_at(*binding),
            _ => unreachable!("checked rawget key"),
        };
        let weak_string_read =
            table.metatable && weak_string_source_read::proves(self.unit, *span, *binding);
        let (at, shape) = if !table.empty_constructor {
            (
                site.args[0].span(),
                "rawget string read requires a local initialized with {}",
            )
        } else if table.metatable && !weak_string_read {
            (*span, "the read table may have had a metatable set")
        } else {
            (
                *span,
                match possibilities.classes {
                    STRING => {
                        // The free `rawget` name reads the environment lexically
                        // visible at the callee, so a source `_ENV` covering it
                        // removes the builtin proof. Other table facts keep their
                        // own refusals above; only this admission is guarded, in
                        // the planner and in the seal re-derivation.
                        if !super::uses_implicit_root_env(self.unit, site.callee_span) {
                            return Err(error(
                                self.unit,
                                self.phase,
                                site.callee_span,
                                PlanErrorKind::UnsupportedCall {
                                    shape: RAWGET_ENVIRONMENT,
                                },
                            ));
                        }
                        return Ok(Some(possibilities));
                    }
                    absent if absent & PRESENT == 0 => "this key is missing at the read",
                    NUMBER => "this key holds a number at the read",
                    OTHER => "this key holds a non-string, non-number at the read",
                    _ => "not every path establishes a string at this key",
                },
            )
        };
        Err(error(
            self.unit,
            self.phase,
            at,
            PlanErrorKind::UnsupportedCall { shape },
        ))
    }

    fn concat_bound(&self, expr: &ExprPlan, state: &State) -> Result<Option<usize>, PlanError> {
        let ExprPlan::ConcatStrings { span, lhs, rhs, .. } = expr else {
            return Ok(None);
        };
        // Neither walk stores operand contents or forwards them into the emitter.
        state.string_bound(lhs).zip(state.string_bound(rhs))
            .and_then(|(left, right)| left.checked_add(right))
            .filter(|len| *len <= super::super::host_owner::CONCAT_MAX_BYTES)
            .map(Some)
            .ok_or_else(|| error(self.unit, self.phase, *span, PlanErrorKind::UnsupportedExpression {
                shape: "string concatenation requires a proven result bound of at most 8192 bytes",
            }))
    }

    fn for_limit(
        &self,
        limit: &ExprPlan,
        state: &State,
        unpack_depends_on_loop: bool,
    ) -> Result<Option<u32>, PlanError> {
        let ExprPlan::Call { span, site } = limit else {
            return Ok(None);
        };
        // The planner and seal checked the call's identity, arity and order.
        let site = &self.sites[*site as usize];
        // Keep the existing policy for `#` and packed tables. An unpack
        // proof also needs a portable trip count if it can use table facts
        // established by this loop's writes.
        let length = for_limit_receiver(self.bindings, &site.args[0]).and_then(|binding| {
            let table = &state.tables[binding];
            if table.packed {
                table.unique_border()
            } else if self.has_table_length || unpack_depends_on_loop {
                table.unique_border_for_rawlen_loop()
            } else {
                table.exact_length()
            }
        });
        length.map(Some).map_err(|shape| {
            error(
                self.unit,
                self.phase,
                *span,
                PlanErrorKind::UnsupportedExpression { shape },
            )
        })
    }

    fn write_entry(&self, value: &ExprPlan, state: &State) -> Entry {
        match state.class(value) {
            Some(ExprClass::Number) => Entry::scalar(NUMBER),
            Some(ExprClass::String) => Entry {
                classes: STRING,
                string_bytes: state.string_bound(value),
            },
            Some(ExprClass::Nil) => Entry::scalar(MISSING),
            _ => Entry::scalar(OTHER),
        }
    }

    fn checked_unpack_table<'s>(
        &self,
        (receiver, binding): (ast::Span, BindingId),
        origin: unpack::ReceiverOrigin,
        state: &'s State,
        prefix: &[PlanStmt],
        quad_statement: Option<ast::Span>,
    ) -> Result<(&'s Table, Option<u32>), PlanError> {
        let refuse = |shape| unpack::refuse(self.unit, self.phase, receiver, shape);
        let table = state
            .tables
            .get(binding)
            .ok_or_else(|| refuse(unpack::RECEIVER))?;
        if table.packed != (origin == unpack::ReceiverOrigin::Pack)
            || state.locals[binding] != Some(ExprClass::Table)
        {
            return Err(refuse(unpack::RECEIVER));
        }
        let default_end = if table.metatable {
            quad_statement
                .filter(|_| origin == unpack::ReceiverOrigin::Constructor)
                .and_then(|statement| {
                    self.unpack_after_empty_metatable_collect(prefix, statement, binding, table)
                })
                .ok_or_else(|| refuse("table.unpack receiver may have had a metatable set"))?
        } else {
            None
        };
        Ok((table, default_end))
    }

    fn unpack_after_empty_metatable_collect(
        &self,
        prefix: &[PlanStmt],
        statement: ast::Span,
        receiver: BindingId,
        table: &Table,
    ) -> Option<Option<u32>> {
        let witness = unpack::empty_metatable_collection(self.unit, statement, receiver)?;
        let attach = self.sites.iter().find(|site| site.span == witness.attach)?;
        let collect = self
            .sites
            .iter()
            .find(|site| site.span == witness.collect)?;
        let last = prefix.iter().rfind(|stmt| {
            !matches!(
                stmt,
                PlanStmt::Skipped {
                    reason: super::SkipReason::EmptyStatement,
                    ..
                }
            )
        });
        if !matches!(last, Some(PlanStmt::Call { call: ExprPlan::Call { site, .. }, .. }) if *site == collect.id)
            || !self.prove_absent_length_metamethod(
                prefix,
                receiver,
                attach,
                Some(collect),
                Some(witness.meta),
            )
        {
            return None;
        }
        let (mut keys, default_end) = match witness.bounds {
            unpack::EmptyMetatableBounds::Explicit(keys) => (keys, None),
            unpack::EmptyMetatableBounds::DefaultEnd => {
                // Only the sealed empty-metatable prefix permits raw sequence
                // reasoning here. The destination count never supplies the end.
                let end = table.numeric_border().ok().filter(|&end| end == 4)?;
                (1..=4, Some(end))
            }
        };
        keys.all(|key| table.at(key_bits(f64::from(key))).classes == NUMBER)
            .then_some(default_end)
    }

    fn reprove_unpack_table<'s>(
        &self,
        statement: ast::Span,
        operands: &unpack::Operands,
        state: &'s State,
        prefix: &[PlanStmt],
        quad: bool,
    ) -> Result<(&'s Table, Option<u32>), PlanError> {
        let origin = unpack::reprove_origin(self.unit, self.phase, statement, operands)?;
        self.checked_unpack_table(
            operands.receiver,
            origin,
            state,
            prefix,
            quad.then_some(statement),
        )
    }

    fn block(&mut self, block: &BlockPlan, state: &mut State) -> Result<(), PlanError> {
        self.statements(&block.stmts, state, false, false)
    }

    fn statements(
        &mut self,
        statements: &[PlanStmt],
        state: &mut State,
        unpack_follows_prefix: bool,
        ordinary_root: bool,
    ) -> Result<(), PlanError> {
        for (index, stmt) in statements.iter().enumerate() {
            match stmt {
                PlanStmt::Local {
                    span: statement,
                    binding,
                    value,
                } => {
                    if let ExprPlan::Unpack {
                        span,
                        operands,
                        result,
                    } = value
                    {
                        let table =
                            self.reprove_unpack_table(*statement, operands, state, &[], false)?;
                        let [actual] = unpack_slots(
                            table,
                            self.unit,
                            self.phase,
                            *span,
                            operands,
                            operands.text_key().is_some(),
                        )?;
                        if actual != result.slot() {
                            return Err(unpack::refuse(
                                self.unit,
                                self.phase,
                                *span,
                                "table.unpack result disagrees with the first-key proof",
                            ));
                        }
                    }
                    self.check(value, state)?;
                    let position = if ordinary_root {
                        LengthPosition::OrdinaryLocal(&statements[..index])
                    } else {
                        LengthPosition::Other
                    };
                    self.check_table_length(value, state, position)?;
                    let string_read = self.check_rawget(value, state)?;
                    let concat = self.concat_bound(value, state)?;
                    state.bind(*binding, value);
                    if let Some(read) = string_read {
                        state.locals[*binding] = Some(ExprClass::String);
                        state.string_bytes[*binding] = read.string_bytes;
                    } else if let Some(bytes) = concat {
                        state.locals[*binding] = Some(ExprClass::String);
                        state.string_bytes[*binding] = Some(bytes);
                    }
                }
                PlanStmt::UnpackLocals {
                    span,
                    expr_span,
                    operands,
                    positions,
                } => {
                    let table = self.reprove_unpack_table(
                        *span,
                        operands,
                        state,
                        &statements[..index],
                        (ordinary_root || unpack_follows_prefix)
                            && matches!(positions, unpack::Fixed::Quad(_)),
                    )?;
                    let expected = match positions {
                        unpack::Fixed::Pair(_) => {
                            "table.unpack results disagree with the two-position proof"
                        }
                        unpack::Fixed::Triple(_) => {
                            "table.unpack results disagree with the three-position proof"
                        }
                        unpack::Fixed::Quad(_) => {
                            "table.unpack results disagree with the four-position proof"
                        }
                    };
                    let positions = positions.as_slice();
                    let mut slots = [unpack::Slot::Absent; 4];
                    let slots = &mut slots[..positions.len()];
                    prove_unpack_slots(
                        table, self.unit, self.phase, *expr_span, operands, false, slots,
                    )?;
                    if !slots
                        .iter()
                        .copied()
                        .eq(positions.iter().map(|(_, result)| result.slot()))
                    {
                        return Err(unpack::refuse(self.unit, self.phase, *expr_span, expected));
                    }
                    for &(binding, result) in positions {
                        state.locals[binding] = Some(match result {
                            unpack::ResultPlan::Number { .. } => ExprClass::Number,
                            unpack::ResultPlan::Text { .. } => ExprClass::String,
                            unpack::ResultPlan::Nil => ExprClass::Nil,
                        });
                    }
                }
                PlanStmt::Return { value, .. } => {
                    self.concat_bound(value, state)?;
                    let position = if ordinary_root && index + 1 == statements.len() {
                        LengthPosition::OrdinaryTerminal(&statements[..index])
                    } else {
                        LengthPosition::Other
                    };
                    self.check_table_length(value, state, position)?;
                    if let ExprPlan::Call { span, site } = value {
                        let site = &self.sites[*site as usize];
                        if site.decision.op() == BuiltinOp::RawLen
                            && let [ExprPlan::Local { binding, .. }] = site.args.as_slice()
                            && state.tables[*binding].packed
                        {
                            state.tables[*binding].unique_border().map_err(|shape| {
                                error(
                                    self.unit,
                                    self.phase,
                                    *span,
                                    PlanErrorKind::UnsupportedExpression { shape },
                                )
                            })?;
                        }
                    }
                }
                PlanStmt::SetLocal {
                    target: TargetPlan::Name { binding, .. },
                    value,
                    ..
                } => {
                    self.check(value, state)?;
                    self.check_table_length(value, state, LengthPosition::Other)?;
                    state.bind(*binding, value);
                    if let Some((counter, n, step)) = &mut state.counter
                        && binding == counter
                    {
                        // prove_bounded_while checked the unique counter store
                        // is this proven step. Ascending adds it; descending
                        // stored it negative, so the same add walks down.
                        *n += *step;
                    }
                }
                PlanStmt::Assign {
                    target: TargetPlan::Index { table, key, .. },
                    value,
                    ..
                } => {
                    let ExprPlan::Local { binding: owner, .. } = table.as_ref() else {
                        continue;
                    };
                    // The heap stores names as Utf8/Field edges and numbers
                    // as Number edges, even for identical text. Reject this
                    // ambiguous spelling here so a later lowering change
                    // cannot turn a skipped named write into a numeric one.
                    if self.has_reads
                        && let ExprPlan::String { span, value } = key.as_ref()
                        && numeric_looking_key(value)
                    {
                        return Err(error(
                            self.unit,
                            self.phase,
                            *span,
                            PlanErrorKind::UnsupportedExpression {
                                shape: "numeric-looking string write key is not admitted with numeric table reads",
                            },
                        ));
                    }
                    let entry = self.write_entry(value, state);
                    if self.has_named_reads {
                        if let ExprPlan::String { value: name, .. } = key.as_ref() {
                            state.tables[*owner].named.write(name, entry.classes);
                        } else if state.class(key) == Some(ExprClass::String) {
                            state.tables[*owner].named.maybe_write(entry.classes);
                        }
                    }
                    let concrete_key = match key.as_ref() {
                        ExprPlan::Number { value, .. } => Some(*value),
                        ExprPlan::Local { binding, .. } => state
                            .counter
                            .filter(|(counter, _, _)| counter == binding)
                            .map(|(_, n, _)| n),
                        _ => None,
                    };
                    if let Some(key) = concrete_key {
                        state.tables[*owner].write(key_bits(key), entry);
                    } else if state.class(key) == Some(ExprClass::Number) {
                        state.tables[*owner].maybe_write(entry);
                    } else if let ExprPlan::Local { binding, .. } = key.as_ref()
                        && state.class(key) == Some(ExprClass::Table)
                    {
                        let table = &mut state.tables[*owner];
                        table
                            .object_entries
                            .insert(*binding, entry.after_write(table.object_at(*binding)));
                    }
                }
                PlanStmt::Assign {
                    target: TargetPlan::Field { table, name, .. },
                    value,
                    ..
                } if self.has_named_reads => {
                    if let ExprPlan::Local { binding, .. } = table.as_ref() {
                        let entry = self.write_entry(value, state);
                        state.tables[*binding].named.write(name, entry.classes);
                    }
                }
                PlanStmt::Call {
                    call: ExprPlan::Call { site, .. },
                    ..
                } => {
                    let site = &self.sites[*site as usize];
                    if site.decision.op() == BuiltinOp::SetMetatable
                        && let Some(ExprPlan::Local { binding, .. }) = site.args.first()
                    {
                        state.tables[*binding].metatable = true;
                    }
                }
                PlanStmt::Do { block, .. } => self.block(block, state)?,
                PlanStmt::If {
                    body, else_body, ..
                } => {
                    let mut taken = state.clone();
                    self.block(body, &mut taken)?;
                    if let Some(otherwise) = else_body {
                        self.block(otherwise, state)?;
                    }
                    for (left, right) in state.tables.iter_mut().zip(&taken.tables) {
                        left.join(right);
                    }
                    // Only number locals can be assigned. Branch-local
                    // declarations are invisible after the join.
                }
                PlanStmt::While { cond, body, .. } => {
                    let Some(trips @ 1..) = self.trips else {
                        continue;
                    };
                    let descending = matches!(cond, ExprPlan::NumericGt { .. });
                    let (ExprPlan::NumericLt { lhs, rhs, .. }
                    | ExprPlan::NumericGt { lhs, rhs, .. }) = cond
                    else {
                        unreachable!("checked loop condition")
                    };
                    let ExprPlan::Local { binding, .. } = lhs.as_ref() else {
                        unreachable!("checked loop counter")
                    };
                    let limit = loop_literal(self.unit, rhs).expect("checked loop limit");
                    let step = while_counter_step(body, *binding)
                        .expect("a planned loop with trips has a proven increment");
                    // Step 1 of an ascending loop starts at `limit - trips`. A
                    // larger step can overshoot, so the declared initialiser is
                    // the real start. Descending has no `limit - trips` start:
                    // that formula walks the wrong way and would admit a key
                    // the counter never writes.
                    let declared = statements[..index].iter().find_map(|stmt| match stmt {
                        PlanStmt::Local {
                            binding: id,
                            value: ExprPlan::Number { value, .. },
                            ..
                        } if id == binding => Some(*value),
                        _ => None,
                    });
                    let start = if descending {
                        declared.expect("checked descending loop start")
                    } else {
                        declared.unwrap_or(f64::from(limit - trips))
                    };
                    state.counter = Some((*binding, start, step));
                    for _ in 0..trips {
                        self.block(body, state)?;
                    }
                    state.counter = None;
                }
                PlanStmt::NumericFor {
                    span,
                    binding,
                    start,
                    limit,
                    step,
                    body,
                    ipairs,
                } => {
                    // The checked numeric-for grammar permits only scalar
                    // local assignments and indexed table writes. Be
                    // conservative about any table write, but do not tighten
                    // scalar-only loops or loops after the last unpack.
                    let unpack_depends_on_loop = body
                        .stmts
                        .iter()
                        .any(|stmt| matches!(stmt, PlanStmt::Assign { .. }))
                        && (unpack_follows_prefix
                            || statements[index + 1..].iter().any(is_unpack_initializer));
                    let exact_length = self.for_limit(limit, state, unpack_depends_on_loop)?;
                    let proof = numeric_for_header(
                        self.unit,
                        *span,
                        start,
                        limit,
                        step.as_ref(),
                        exact_length,
                        self.phase,
                    )?;
                    self.numeric_for = Some(proof);
                    state.locals[*binding] = Some(ExprClass::Number);
                    if let Some(ipairs) = ipairs {
                        state.locals[ipairs.value_binding] = Some(ExprClass::Number);
                    }
                    let mut index = proof.start;
                    // The unrolling below uses the header's upper trip bound,
                    // not an actual break-shortened trip count. That stays
                    // sound only while the body is the scalar subset: number
                    // stores into number locals never change table state, so a
                    // `Break`, a not-taken `If` arm and every skipped iteration
                    // have no effect this walk can observe. Widening the body
                    // to table writes would require a break-aware exit join
                    // here instead.
                    if super::plan_block_needs_scalar_control(body)
                        && !super::scalar_control_plan_block(body, self.bindings)
                    {
                        return Err(super::error(
                            self.unit,
                            self.phase,
                            *span,
                            super::PlanErrorKind::UnsupportedStatement {
                                shape: super::NUMERIC_FOR_SCALAR_CONTROL_BODY,
                            },
                        ));
                    }
                    for _ in 0..proof.trips {
                        state.counter = Some((*binding, index, 1.0));
                        if let Some(ipairs) = ipairs {
                            let read = ExprPlan::ReadNumber {
                                span: ipairs.iterator_span,
                                table: Box::new(ExprPlan::Local {
                                    span: ipairs.receiver_span,
                                    use_span: ipairs.receiver_span,
                                    binding: ipairs.table_binding,
                                }),
                                key: Box::new(ExprPlan::Number {
                                    span: ipairs.iterator_span,
                                    value: index,
                                }),
                                call: ipairs.read_call,
                            };
                            // The synthetic read is raw. The source proof,
                            // re-derived during sealing, excludes weak mode
                            // and hooks. Still prove a number at this index.
                            self.check_read(&read, state, ipairs.empty_metatable)?;
                        }
                        self.block(body, state)?;
                        index += proof.step;
                    }
                    state.counter = None;
                    state.locals[*binding] = None;
                    if let Some(ipairs) = ipairs {
                        state.locals[ipairs.value_binding] = None;
                    }
                }
                // The scalar-body invariant in the numeric-for arm above is
                // what keeps this arm inert: number-only stores leave `tables`
                // and `string_bytes` untouched, and `Break` changes neither.
                PlanStmt::Break { .. } => {}
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_length_follows_presence_and_first_gap() {
        for (body, want) in [
            ("local t = {1, 2, 3}", Ok(3)),
            ("local t = {1, 2, 3}; t[2] = nil", Ok(1)),
            ("local t = {}; t[3] = 'x'", Ok(0)),
            ("local t = {}; t[1] = 'x'", Ok(1)),
            ("local t = {}; t[1] = {}; t[2] = 'x'", Ok(2)),
            ("local t = {}; local k = 4; t[k] = nil", Ok(0)),
            ("local t = {1}; local k = 4; t[k] = 1; t[2] = nil", Ok(1)),
        ] {
            assert_eq!(length(body), want, "{body}");
        }
    }

    #[test]
    fn exact_length_refuses_uncertainty_and_metatables() {
        for (body, why) in [
            (
                "local t = {}; local n = 0; if n < 1 then t[1] = 1 end",
                "numeric for rawlen bound requires an exact length: the next key may be present",
            ),
            (
                "local t = {1, 2}; local n = 0; if n < 1 then t[1] = nil end",
                "numeric for rawlen bound requires an exact length: a key below the prefix may be missing",
            ),
            (
                "local t = {1, 2}; local k = 1; t[k] = nil",
                "numeric for rawlen bound requires an exact length: a key below the prefix may be missing",
            ),
            (
                "local t = {1}; local m = {}; setmetatable(t, m); setmetatable(t, nil)",
                "numeric for rawlen bound requires an exact length: the table may have had a metatable set",
            ),
        ] {
            assert_eq!(length(body), Err(why), "{body}");
        }
    }

    fn length(body: &str) -> Result<u32, &'static str> {
        let source = format!("{body}; return rawlen(t)");
        let catalog = super::super::super::host_owner::catalog().unwrap();
        let unit = super::super::analyze(&source).unwrap();
        let draft =
            super::super::build_draft(&unit, &catalog, super::super::s1a_profile()).unwrap();
        let mut state = State::new(draft.bindings.len());
        Proof {
            unit: &unit,
            sites: &draft.sites,
            calls: &draft.calls,
            bindings: &draft.bindings,
            trips: None,
            numeric_for: None,
            has_reads: false,
            has_named_reads: false,
            has_table_length: false,
            phase: Phase::Validate,
        }
        .block(&draft.chunk, &mut state)
        .unwrap();
        state.tables[0].exact_length()
    }
}
