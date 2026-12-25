//! Compile-time outlining of repeated UTF-16 initializer writes.
//!
//! Each eligible exact `Vec<u16>` sequence gets one private guest helper
//! for this compilation. The helper only stores length and units through
//! the existing `__compat_ref_write` numeric cell write. It does not begin,
//! publish, root, collect, or reenter the host. `__compat_ref_write` is the
//! B1 numeric store; collection is a different dispatcher operation and is
//! not reachable from that write, so a pending newborn cannot be reclaimed
//! by the initializer itself.
//!
//! Sequences shorter than four units, a full 64-helper pool, or a flat
//! index that cannot be reserved keep the original inline writes. This is
//! an emission policy, not a source admission limit.

use super::super::heap as layout;
use super::super::lowerer::Lowerer;
use super::heap::declare_helper;
use std::collections::HashMap;
use vm::{BuiltinFunction, Expr, FrontendIr, ParseError, Stmt, TypeSchema, ValueType};

pub(super) const MIN_UNITS: usize = 4;
pub(super) const POOL_LIMIT: u16 = 64;
/// Early reservation above the dispatch index. `append_declarations` rejects
/// it unless the armed pool origin and every guest function already declared
/// still leave exactly this slot free.
pub(super) const JSON_DECODE_OFFSET: u16 = POOL_LIMIT + 64;
pub(super) const JSON_DECIMAL_OFFSET: u16 = JSON_DECODE_OFFSET - 1;
pub(super) const JSON_RENDER_OFFSET: u16 = JSON_DECIMAL_OFFSET - 1;
pub(super) const JSON_SKIP_SPACE_OFFSET: u16 = JSON_RENDER_OFFSET - 1;
pub(super) const JSON_MEASURE_OFFSET: u16 = JSON_DECODE_OFFSET + 1;

/// The JSON helpers must leave room for the final boxed-undefined helper.
pub(super) fn has_guest_successor(index: u16) -> bool {
    let floor = BuiltinFunction::JsonDecodeTyped.call_index();
    index < floor && index.checked_add(1).is_some_and(|next| next < floor)
}
const NAME_PREFIX: &str = "__compat_es5_utf16_init_";

#[derive(Clone)]
struct Outlined {
    index: u16,
    units: Vec<u16>,
}

#[derive(Default)]
pub(crate) struct Utf16InitPool {
    armed: bool,
    next_index: Option<u16>,
    remaining: u16,
    by_units: HashMap<Vec<u16>, u16>,
    helpers: Vec<Outlined>,
    helper_write: Option<u16>,
    carrier_schema: Option<TypeSchema>,
    /// First index passed to `arm`, kept after `next_index` advances.
    armed_first: Option<u16>,
    /// Highest flat index this pool reserved at `arm` and has not declared
    /// yet. Any fresh helper or host import must stay above it: the pool
    /// declares its helpers only in `append_declarations`, long after body
    /// emission, so a later allocation that took a reserved index would
    /// collide with the pool's helper at declaration time (measured: index 93
    /// was reserved for `__compat_es5_utf16_init_0` and then taken by
    /// `compat_eval::foreign_receiver`).
    reserved_through: Option<u16>,
    /// Reserved by parse emission; declared after the pool, before render.
    pub(crate) json_skip_space: Option<u16>,
    /// Reserved by stringify emission; declared after the pool, before decimal.
    pub(crate) json_render: Option<u16>,
    /// Reserved by parse emission; declared immediately before the decoder.
    pub(crate) json_decimal: Option<u16>,
    /// Reserved by `object::append`; declared here after the pool is armed.
    pub(crate) json_decode: Option<u16>,
    /// Reserved by stringify emission; declared only after the decoder.
    pub(crate) json_measure: Option<u16>,
}

impl Utf16InitPool {
    pub(crate) fn is_armed(&self) -> bool {
        self.armed
    }

    /// Highest flat index reserved but not declared by the pool.
    pub(crate) fn reserved_through(&self) -> Option<u16> {
        self.reserved_through
    }

    /// Close the pool to any further interning while keeping the helpers it
    /// already interned. `append_declarations` still owns their declaration;
    /// this only guarantees a *later* emitter cannot take a reserved slot.
    pub(crate) fn stop_interning(&mut self) {
        self.remaining = 0;
        self.next_index = None;
    }
}

/// How many collision-free helper indices fit in `u16`, capped at the trial
/// pool. `None` means the first index itself overflowed.
pub(super) fn reservable_utf16_indices(first: Option<u16>) -> u16 {
    let Some(mut cursor) = first else {
        return 0;
    };
    let mut count = 0u16;
    loop {
        count += 1;
        if count == POOL_LIMIT {
            break;
        }
        match cursor.checked_add(1) {
            Some(next) => cursor = next,
            None => break,
        }
    }
    count
}

pub(crate) fn arm(
    pool: &mut Utf16InitPool,
    first: Option<u16>,
    helper_write: u16,
    carrier_schema: TypeSchema,
) {
    debug_assert!(!pool.armed, "utf16 initializer pool armed twice");
    let remaining = reservable_utf16_indices(first);
    #[cfg(test)]
    let remaining = if tests::DISABLE_TEST_POOL.with(std::cell::Cell::get) {
        0
    } else {
        remaining
    };
    pool.armed = true;
    pool.armed_first = first;
    pool.remaining = remaining;
    pool.reserved_through = first.and_then(|first| {
        // `reservable_utf16_indices` proved the whole window fits in `u16`.
        (remaining > 0).then(|| first + remaining - 1)
    });
    pool.next_index = if remaining == 0 { None } else { first };
    pool.helper_write = Some(helper_write);
    pool.carrier_schema = Some(carrier_schema);
}

/// Return the shared helper index, or `None` to keep the original inline writes.
pub(crate) fn intern(pool: &mut Utf16InitPool, units: &[u16]) -> Option<u16> {
    if !pool.armed || units.len() < MIN_UNITS || pool.helper_write.is_none() {
        return None;
    }
    if let Some(index) = pool.by_units.get(units) {
        return Some(*index);
    }
    if pool.remaining == 0 {
        return None;
    }
    let index = pool.next_index?;
    pool.remaining -= 1;
    pool.next_index = if pool.remaining == 0 {
        None
    } else {
        // `reservable_utf16_indices` already proved this successor exists.
        Some(index.checked_add(1).expect("utf16 index reservation"))
    };
    pool.by_units.insert(units.to_vec(), index);
    pool.helpers.push(Outlined {
        index,
        units: units.to_vec(),
    });
    Some(index)
}

pub(crate) fn append_declarations(
    lower: &mut Lowerer<'_>,
    ir: &mut FrontendIr,
    statements: &mut Vec<Stmt>,
    insert_at: usize,
    span: swc_common::Span,
) -> Result<(), ParseError> {
    // JSON reservations need this pass even when no initializer was interned.
    let json_skip_space = lower.utf16_inits.json_skip_space.take();
    let json_render = lower.utf16_inits.json_render.take();
    let json_decimal = lower.utf16_inits.json_decimal.take();
    let json_decode = lower.utf16_inits.json_decode.take();
    let json_measure = lower.utf16_inits.json_measure.take();
    if lower.utf16_inits.helpers.is_empty()
        && json_skip_space.is_none()
        && json_render.is_none()
        && json_decimal.is_none()
        && json_decode.is_none()
        && json_measure.is_none()
    {
        return Ok(());
    }
    let carrier_schema = lower
        .utf16_inits
        .carrier_schema
        .clone()
        .ok_or_else(|| lower.error(span, "utf16 initializer missing carrier schema"))?;
    let line = lower.line(span);
    let outlined = std::mem::take(&mut lower.utf16_inits.helpers);
    // Once these declarations take their reserved indices, the window is no
    // longer unavailable to later fresh helpers.
    lower.utf16_inits.reserved_through = None;
    let mut decls = Vec::new();
    for (ordinal, helper) in outlined.iter().enumerate() {
        let param_carrier = lower.slot(span)?;
        let param_base = lower.slot(span)?;
        let mut body = Vec::new();
        emit_initializer_writes(
            lower,
            param_carrier,
            param_base,
            &helper.units,
            span,
            line,
            &mut body,
        )?;
        declare_helper(
            ir,
            &mut decls,
            &format!("{NAME_PREFIX}{ordinal}"),
            helper.index,
            2,
            vec!["carrier".to_owned(), "base".to_owned()],
            vec![Some(carrier_schema.clone()), Some(TypeSchema::Int)],
            Some(TypeSchema::Int),
            ValueType::Int,
            vec![param_carrier, param_base],
            body,
            Expr::Var(param_base),
            line,
        );
    }
    if let Some(index) = json_skip_space {
        validate_json_skip_space_pin(
            lower.utf16_inits.armed_first,
            lower.helper_dispatch,
            json_decode,
            index,
            ir,
        )
        .map_err(|reason| lower.error(span, reason))?;
        super::object::append_json_skip_space(lower, ir, &carrier_schema, span, index, &mut decls)?;
    }
    if let Some(index) = json_render {
        validate_json_render_pin(
            lower.utf16_inits.armed_first,
            lower.helper_dispatch,
            json_decode,
            index,
            ir,
        )
        .map_err(|reason| lower.error(span, reason))?;
        super::object::append_json_quote_render(
            lower,
            ir,
            &carrier_schema,
            span,
            index,
            &mut decls,
        )?;
    }
    if let Some(index) = json_decimal {
        validate_json_decimal_pin(
            lower.utf16_inits.armed_first,
            lower.helper_dispatch,
            json_decode,
            index,
            ir,
        )
        .map_err(|reason| lower.error(span, reason))?;
        super::object::append_json_decimal_scan(
            lower,
            ir,
            &carrier_schema,
            span,
            index,
            &mut decls,
        )?;
    }
    if let Some(index) = json_decode {
        pin_json_decode_index(lower, ir, span, index)?;
        super::object::append_json_decode(lower, ir, &carrier_schema, span, index, &mut decls)?;
    }
    if let Some(index) = json_measure {
        validate_json_measure_pin(
            lower.utf16_inits.armed_first,
            lower.helper_dispatch,
            json_decode,
            index,
            ir,
        )
        .map_err(|reason| lower.error(span, reason))?;
        super::object::append_json_quote_measure(
            lower,
            ir,
            &carrier_schema,
            span,
            index,
            &mut decls,
        )?;
    }
    let at = insert_at.min(statements.len());
    for (offset, decl) in decls.into_iter().enumerate() {
        statements.insert(at + offset, decl);
    }
    Ok(())
}

pub(super) fn json_skip_space_above(ir: &FrontendIr, index: u16) -> bool {
    ir.functions.iter().all(|f| f.index < index)
        && ir.function_impls.keys().all(|&i| i < index)
        && ir.function_sources.keys().all(|&i| i < index)
}

fn validate_json_skip_space_pin(
    armed_first: Option<u16>,
    dispatch: Option<u16>,
    decoder_reserved: Option<u16>,
    index: u16,
    ir: &FrontendIr,
) -> Result<(), &'static str> {
    let origin = armed_first.ok_or("json skip-space reserved before the utf16 pool was armed")?;
    let predecessor = origin
        .checked_sub(1)
        .ok_or("utf16 pool origin has no dispatch predecessor")?;
    if Some(predecessor) != dispatch {
        return Err("json skip-space dispatch differs from the armed utf16 pool predecessor");
    }
    let pool_end = origin.checked_add(POOL_LIMIT - 1);
    if predecessor.checked_add(JSON_SKIP_SPACE_OFFSET) != Some(index)
        || !pool_end.is_some_and(|end| index > end)
    {
        return Err("json skip-space index is not the reserved offset above the utf16 pool");
    }
    if !has_guest_successor(index) {
        return Err("json skip-space and its successor must fit below the builtin floor");
    }
    match decoder_reserved {
        Some(decoder) if index.checked_add(3) == Some(decoder) && has_guest_successor(decoder) => {}
        _ => return Err("json skip-space is missing its decoder reservation"),
    }
    if !json_skip_space_above(ir, index) {
        return Err("json skip-space index is not above every function declared before it");
    }
    Ok(())
}

/// Reconcile the quote writer's forward calls with the completed pool.
fn validate_json_render_pin(
    armed_first: Option<u16>,
    dispatch: Option<u16>,
    decoder_reserved: Option<u16>,
    index: u16,
    ir: &FrontendIr,
) -> Result<(), &'static str> {
    let origin = armed_first.ok_or("json render reserved before the utf16 pool was armed")?;
    let predecessor = origin
        .checked_sub(1)
        .ok_or("utf16 pool origin has no dispatch predecessor")?;
    if Some(predecessor) != dispatch {
        return Err("json render dispatch differs from the armed utf16 pool predecessor");
    }
    let expected = predecessor.checked_add(JSON_RENDER_OFFSET);
    let pool_end = origin.checked_add(POOL_LIMIT - 1);
    if expected != Some(index) || !pool_end.is_some_and(|end| index > end) {
        return Err("json render index is not the reserved offset above the utf16 pool");
    }
    let decoder = predecessor
        .checked_add(JSON_DECODE_OFFSET)
        .filter(|next| Some(*next) == decoder_reserved && index.checked_add(2) == Some(*next))
        .ok_or("json render is missing its decoder reservation")?;
    if !(has_guest_successor(index) && has_guest_successor(decoder)) {
        return Err("json render and decoder must leave a guest successor");
    }
    if ir.functions.iter().any(|function| function.index >= index)
        || ir.function_impls.keys().any(|key| *key >= index)
        || ir.function_sources.keys().any(|key| *key >= index)
    {
        return Err("json render index is not above every function declared before it");
    }
    Ok(())
}

/// Reconcile the decimal gate's forward calls before declaring the decoder.
fn validate_json_decimal_pin(
    armed_first: Option<u16>,
    dispatch: Option<u16>,
    decoder_reserved: Option<u16>,
    index: u16,
    ir: &FrontendIr,
) -> Result<(), &'static str> {
    let origin = armed_first.ok_or("json decimal reserved before the utf16 pool was armed")?;
    let predecessor = origin
        .checked_sub(1)
        .ok_or("utf16 pool origin has no dispatch predecessor")?;
    if Some(predecessor) != dispatch {
        return Err("json decimal dispatch differs from the armed utf16 pool predecessor");
    }
    let expected = predecessor.checked_add(JSON_DECIMAL_OFFSET);
    let pool_end = origin.checked_add(POOL_LIMIT - 1);
    if expected != Some(index) || !pool_end.is_some_and(|end| index > end) {
        return Err("json decimal index is not the reserved offset above the utf16 pool");
    }
    let decoder = index
        .checked_add(1)
        .filter(|next| Some(*next) == decoder_reserved)
        .ok_or("json decimal is missing its adjacent decoder reservation")?;
    if !(has_guest_successor(index) && has_guest_successor(decoder)) {
        return Err("json decimal and decoder must leave a guest successor");
    }
    if ir.functions.iter().any(|function| function.index >= index)
        || ir.function_impls.keys().any(|key| *key >= index)
        || ir.function_sources.keys().any(|key| *key >= index)
    {
        return Err("json decimal index is not above every function declared before it");
    }
    Ok(())
}

/// Reject a decoder reservation that is not the armed dispatch plus
/// `JSON_DECODE_OFFSET`, that overlaps the pool, or that is not strictly
/// above every guest function already declared. Host builtin indices live
/// at the reserved floor and are not part of this guest-function maximum.
fn pin_json_decode_index(
    lower: &Lowerer<'_>,
    ir: &FrontendIr,
    span: swc_common::Span,
    index: u16,
) -> Result<(), ParseError> {
    let origin = lower.utf16_inits.armed_first.ok_or_else(|| {
        lower.error(
            span,
            "json decode reserved before the utf16 pool was armed",
        )
    })?;
    let dispatch = origin.checked_sub(1).ok_or_else(|| {
        lower.error(span, "utf16 pool origin has no dispatch predecessor")
    })?;
    let expected = dispatch.checked_add(JSON_DECODE_OFFSET).ok_or_else(|| {
        lower.error(span, "json decode index overflow")
    })?;
    if index != expected {
        return Err(lower.error(
            span,
            "json decode index is not the armed dispatch plus the reserved offset",
        ));
    }
    let pool_end = origin.checked_add(POOL_LIMIT).ok_or_else(|| {
        lower.error(span, "utf16 pool end overflow")
    })?;
    if index < pool_end {
        return Err(lower.error(
            span,
            "json decode index overlaps the utf16 pool",
        ));
    }
    let occupied = ir
        .functions
        .iter()
        .any(|function| function.index >= index)
        || ir.function_impls.keys().any(|key| *key >= index)
        || ir.function_sources.keys().any(|key| *key >= index);
    if occupied {
        return Err(lower.error(
            span,
            "json decode index is not above every function declared before it",
        ));
    }
    Ok(())
}

/// Reconcile the forward call with the completed guest declaration layout.
fn validate_json_measure_pin(
    armed_first: Option<u16>,
    dispatch: Option<u16>,
    decoder_reserved: Option<u16>,
    index: u16,
    ir: &FrontendIr,
) -> Result<(), &'static str> {
    let origin = armed_first.ok_or("json measure reserved before the utf16 pool was armed")?;
    let predecessor = origin
        .checked_sub(1)
        .ok_or("utf16 pool origin has no dispatch predecessor")?;
    if Some(predecessor) != dispatch {
        return Err("json measure dispatch differs from the armed utf16 pool predecessor");
    }
    let expected = predecessor.checked_add(JSON_MEASURE_OFFSET);
    let pool_end = origin.checked_add(POOL_LIMIT - 1);
    if expected != Some(index) || !pool_end.is_some_and(|end| index > end) {
        return Err("json measure index is not the reserved offset above the utf16 pool");
    }
    if !has_guest_successor(index) {
        return Err("json measure and its successor must fit below the builtin floor");
    }
    let decoder = predecessor.checked_add(JSON_DECODE_OFFSET);
    if decoder_reserved != decoder {
        return Err("json measure is missing its decoder reservation");
    }
    if !ir.functions.iter().any(|function| {
        Some(function.index) == decoder && function.name == super::object::JSON_DECODE
    }) || !decoder.is_some_and(|decoder| ir.function_impls.contains_key(&decoder))
    {
        return Err("json measure is missing the declared decoder");
    }
    if ir.functions.iter().any(|function| function.index >= index)
        || ir.function_impls.keys().any(|key| *key >= index)
        || ir.function_sources.keys().any(|key| *key >= index)
    {
        return Err("json measure index is not above every function declared before it");
    }
    Ok(())
}

/// Length at `base+2` and each unit at `STRING_HEADER_CELLS+i`, including
/// lone surrogates. Same numeric writes as the historical inline initializer.
pub(crate) fn emit_initializer_writes(
    lower: &mut Lowerer<'_>,
    carrier: u16,
    base: u16,
    units: &[u16],
    span: swc_common::Span,
    line: u32,
    statements: &mut Vec<Stmt>,
) -> Result<(), ParseError> {
    let length = units.len() as i64;
    lower.emit_cell_write(
        carrier,
        Expr::Add(Box::new(Expr::Var(base)), Box::new(Expr::Int(2))),
        Lowerer::as_number(Expr::Int(length)),
        span,
        line,
        statements,
    )?;
    for (position, unit) in units.iter().enumerate() {
        let offset = layout::STRING_HEADER_CELLS + position as i64;
        lower.emit_cell_write(
            carrier,
            Expr::Add(Box::new(Expr::Var(base)), Box::new(Expr::Int(offset))),
            Lowerer::as_number(Expr::Int(i64::from(*unit))),
            span,
            line,
            statements,
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn utf16_outline_reservation_stops_at_flat_index_end() {
        assert_eq!(reservable_utf16_indices(None), 0);
        assert_eq!(reservable_utf16_indices(Some(0)), 64);
        assert_eq!(reservable_utf16_indices(Some(u16::MAX)), 1);
        assert_eq!(reservable_utf16_indices(Some(u16::MAX - 2)), 3);
        assert_eq!(reservable_utf16_indices(Some(u16::MAX - 63)), 64);
        assert_eq!(reservable_utf16_indices(Some(u16::MAX - 62)), 63);
    }

    thread_local! {
        pub(in crate::javascript::prelude) static JSON_TEST_OCCUPANCY: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
        pub(super) static DISABLE_TEST_POOL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    fn json_ir() -> FrontendIr {
        let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
        let context = vm::SourceFrontendContext {
            source_id: 0,
            original_path: None,
            phase: vm::ParsePhase::Standalone,
            host_api_catalog: Some(&catalog),
            imports: &[],
        };
        vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, "JSON.parse('1');", &context)
            .expect("lower JSON reservation fixture")
    }

    fn json_emission_shape(ir: &FrontendIr, name: &str, target: u16) -> (usize, usize) {
        fn walk(stmts: &[Stmt], target: u16) -> (usize, usize) {
            let mut total = (0, 0);
            for stmt in stmts {
                let nested = match stmt {
                    Stmt::While { body, .. } => {
                        let (loops, calls) = walk(body, target);
                        (loops + 1, calls)
                    }
                    Stmt::IfElse {
                        then_branch,
                        else_branch,
                        ..
                    } => {
                        let a = walk(then_branch, target);
                        let b = walk(else_branch, target);
                        (a.0 + b.0, a.1 + b.1)
                    }
                    Stmt::Assign {
                        expr: Expr::Call(i, _, _, _, _),
                        ..
                    }
                    | Stmt::Let {
                        expr: Expr::Call(i, _, _, _, _),
                        ..
                    } if *i == target => (0, 1),
                    _ => (0, 0),
                };
                total.0 += nested.0;
                total.1 += nested.1;
            }
            total
        }
        let index = ir.functions.iter().find(|f| f.name == name).unwrap().index;
        walk(&ir.function_impls[&index].body_stmts, target)
    }

    #[test]
    fn json_measure_reservation_keeps_guest_successor() {
        use super::super::object::{json_decode_candidate, json_measure_candidate};
        let slots = |d, json, ir: &FrontendIr| {
            (
                json_decode_candidate(json, d, ir),
                json_measure_candidate(json, d, ir),
            )
        };
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        assert_eq!(BuiltinFunction::JsonDecodeTyped.call_index(), 0xFF8C);
        for (d, decoder, measure, successor) in [
            (0xFF09, Some(0xFF89), Some(0xFF8A), Some(0xFF8B)),
            (0xFF0A, Some(0xFF8A), None, Some(0xFF8B)),
            (0xFF0B, None, None, None),
            (0xFF7E, None, None, None),
            (0xFF7F, None, None, None),
            (0xFF80, None, None, None),
            (u16::MAX, None, None, None),
        ] {
            let actual = slots(Some(d), true, &empty);
            assert_eq!(actual, (decoder, measure), "dispatch={d:#06x}");
            assert_eq!(
                actual.1.or(actual.0).and_then(|i| i.checked_add(1)),
                successor
            );
        }
        assert_eq!(slots(None, true, &empty), (None, None));
        assert_eq!(slots(Some(100), false, &empty), (None, None));

        let ir = json_ir();
        let template = ir
            .functions
            .iter()
            .find(|f| f.name == super::super::object::JSON_DECODE)
            .unwrap();
        let implementation = &ir.function_impls[&template.index];
        for (index, result) in [(228, (None, None)), (229, (Some(228), None))] {
            for table in 0..3 {
                let mut ir = empty.clone();
                match table {
                    0 => {
                        let mut decl = template.clone();
                        decl.index = index;
                        ir.functions.push(decl);
                    }
                    1 => {
                        ir.function_impls.insert(index, implementation.clone());
                    }
                    2 => {
                        ir.function_sources
                            .insert(index, "test occupancy".to_owned());
                    }
                    _ => unreachable!(),
                }
                assert_eq!(
                    slots(Some(100), true, &ir),
                    result,
                    "index={index} table={table}"
                );
            }
        }

        // Force the same reservation outcomes during real emission, without
        // retaining an artificial collision in the later declaration phase.
        let d = ir
            .functions
            .iter()
            .find(|f| f.name == "__compat_es5_dispatch")
            .unwrap()
            .index;
        let baseline_quote = json_emission_shape(&ir, "__compat_es5_json_stringify", d + 129);
        let baseline_parse = json_emission_shape(&ir, "__compat_es5_json_parse", d + 128);
        assert_eq!((baseline_quote.1, baseline_parse.1), (9, 3));
        let absent = |ir: &FrontendIr, index: u16| {
            assert!(ir.functions.iter().all(|f| f.index != index));
            assert!(!ir.function_impls.contains_key(&index));
        };
        // Equalize the writer's reservation before measuring the original
        // nine sizing loops: losing the decoder also inlines the writer.
        let inline_render =
            JSON_TEST_OCCUPANCY.with(|cell| with_override(cell, None, Some(d + 126), json_ir));
        let baseline_inline_render =
            json_emission_shape(&inline_render, "__compat_es5_json_stringify", d + 129);
        for (collision, decoder_survives) in [(d + 128, false), (d + 129, true)] {
            let baseline_quote = if decoder_survives {
                baseline_quote
            } else {
                baseline_inline_render
            };
            let inline = JSON_TEST_OCCUPANCY.with(|cell| {
                struct Reset<'a>(&'a std::cell::Cell<Option<u16>>);
                impl Drop for Reset<'_> {
                    fn drop(&mut self) {
                        self.0.set(None);
                    }
                }
                assert_eq!(cell.replace(Some(collision)), None);
                let _reset = Reset(cell);
                json_ir()
            });
            assert!(
                inline
                    .functions
                    .iter()
                    .all(|f| f.name != super::super::object::JSON_QUOTE_MEASURE)
            );
            assert_eq!(
                json_emission_shape(&inline, "__compat_es5_json_stringify", d + 129).0,
                baseline_quote.0 + 9
            );
            let parse = json_emission_shape(&inline, "__compat_es5_json_parse", d + 128);
            if decoder_survives {
                assert_eq!(parse, baseline_parse);
            } else {
                assert!(parse.0 > baseline_parse.0);
                assert_eq!(parse.1, 0);
                absent(&inline, d + 128);
                absent(&inline, d + 129);
            }
        }

        // Even fixed realm bootstrap Strings can intern helpers in the
        // ASCII case; suppress only pooling to exercise the truly empty pool.
        let no_pool = DISABLE_TEST_POOL.with(|cell| {
            struct Reset<'a>(&'a std::cell::Cell<bool>);
            impl Drop for Reset<'_> {
                fn drop(&mut self) {
                    self.0.set(false);
                }
            }
            assert!(!cell.replace(true));
            let _reset = Reset(cell);
            json_ir()
        });
        assert!(
            !no_pool
                .functions
                .iter()
                .any(|f| f.name.starts_with(NAME_PREFIX))
        );
        assert_eq!(
            json_emission_shape(&no_pool, "__compat_es5_json_stringify", d + 129).1,
            9
        );
        assert_eq!(
            json_emission_shape(&no_pool, "__compat_es5_json_parse", d + 128).1,
            3
        );
        for (name, index) in [
            (super::super::object::JSON_DECODE, d + 128),
            (super::super::object::JSON_QUOTE_MEASURE, d + 129),
        ] {
            assert!(
                no_pool
                    .functions
                    .iter()
                    .any(|f| f.name == name && f.index == index)
            );
            assert!(no_pool.function_impls.contains_key(&index));
        }
    }

    #[test]
    fn json_measure_pin_rejects_inconsistent_reservation() {
        use super::super::object::{JSON_DECODE, JSON_QUOTE_MEASURE};
        let mut ir = json_ir();
        let find = |name| ir.functions.iter().find(|f| f.name == name).unwrap().index;
        let dispatch = find("__compat_es5_dispatch");
        let decoder = find(JSON_DECODE);
        let index = find(JSON_QUOTE_MEASURE);
        let origin = Some(dispatch + 1);
        let d = Some(dispatch);
        let prior = Some(decoder);
        ir.functions.retain(|f| f.index < index);
        ir.function_impls.retain(|&key, _| key < index);
        ir.function_sources.retain(|&key, _| key < index);
        assert_eq!(
            validate_json_measure_pin(origin, d, prior, index, &ir),
            Ok(())
        );
        for (origin, dispatch, prior, index, reason) in [
            (
                None,
                d,
                prior,
                index,
                "json measure reserved before the utf16 pool was armed",
            ),
            (
                Some(0),
                d,
                prior,
                index,
                "utf16 pool origin has no dispatch predecessor",
            ),
            (
                origin,
                Some(dispatch + 1),
                prior,
                index,
                "json measure dispatch differs from the armed utf16 pool predecessor",
            ),
            (
                origin,
                d,
                prior,
                index - 1,
                "json measure index is not the reserved offset above the utf16 pool",
            ),
            (
                Some(0xFF0B),
                Some(0xFF0A),
                Some(0xFF8A),
                0xFF8B,
                "json measure and its successor must fit below the builtin floor",
            ),
            (
                origin,
                d,
                None,
                index,
                "json measure is missing its decoder reservation",
            ),
            (
                origin,
                d,
                Some(decoder - 1),
                index,
                "json measure is missing its decoder reservation",
            ),
        ] {
            assert_eq!(
                validate_json_measure_pin(origin, dispatch, prior, index, &ir),
                Err(reason)
            );
        }
        let mut missing = ir.clone();
        missing.functions.retain(|f| f.index != decoder);
        assert_eq!(
            validate_json_measure_pin(origin, d, prior, index, &missing),
            Err("json measure is missing the declared decoder")
        );
        let mut missing = ir.clone();
        missing.function_impls.remove(&decoder);
        assert_eq!(
            validate_json_measure_pin(origin, d, prior, index, &missing),
            Err("json measure is missing the declared decoder")
        );
        for colliding in [index, index + 1] {
            for table in 0..3 {
                let mut collision = ir.clone();
                match table {
                    0 => {
                        let mut decl = ir
                            .functions
                            .iter()
                            .find(|f| f.index == decoder)
                            .unwrap()
                            .clone();
                        decl.index = colliding;
                        collision.functions.push(decl);
                    }
                    1 => {
                        collision
                            .function_impls
                            .insert(colliding, ir.function_impls[&decoder].clone());
                    }
                    2 => {
                        collision
                            .function_sources
                            .insert(colliding, "test occupancy".to_owned());
                    }
                    _ => unreachable!(),
                }
                assert_eq!(
                    validate_json_measure_pin(origin, d, prior, index, &collision),
                    Err("json measure index is not above every function declared before it"),
                    "table={table} index={colliding}"
                );
            }
        }
    }

    // Use the same unwind-safe override for both test-only reservation seams.
    fn with_override<T: Copy + PartialEq + std::fmt::Debug, R>(
        cell: &std::cell::Cell<T>,
        old: T,
        value: T,
        run: impl FnOnce() -> R,
    ) -> R {
        struct Reset<'a, T: Copy>(&'a std::cell::Cell<T>, T);
        impl<T: Copy> Drop for Reset<'_, T> {
            fn drop(&mut self) {
                self.0.set(self.1);
            }
        }
        assert_eq!(cell.get(), old);
        let _reset = Reset(cell, cell.replace(value));
        run()
    }

    #[test]
    fn json_decimal_reservation_keeps_existing_json_layout() {
        use super::super::object::{JSON_DECIMAL_SCAN, JSON_DECODE, JSON_QUOTE_MEASURE};
        use super::super::object::{
            json_decimal_candidate, json_decode_candidate, json_measure_candidate,
        };

        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        let slots = |dispatch, ir: &FrontendIr| {
            (
                json_decimal_candidate(true, dispatch, ir),
                json_decode_candidate(true, dispatch, ir),
                json_measure_candidate(true, dispatch, ir),
            )
        };
        for (dispatch, expected, successor) in [
            (
                0xFF09,
                (Some(0xFF88), Some(0xFF89), Some(0xFF8A)),
                Some(0xFF8B),
            ),
            (0xFF0A, (Some(0xFF89), Some(0xFF8A), None), Some(0xFF8B)),
            (0xFF0B, (None, None, None), None),
            (0xFF0C, (None, None, None), None),
            (0xFF7D, (None, None, None), None),
            (0xFF7E, (None, None, None), None),
            (0xFF7F, (None, None, None), None),
            (0xFF80, (None, None, None), None),
            (0xFF81, (None, None, None), None),
            (u16::MAX, (None, None, None), None),
        ] {
            let actual = slots(Some(dispatch), &empty);
            assert_eq!(actual, expected, "dispatch={dispatch:#06x}");
            assert_eq!(actual.2.or(actual.1).or(actual.0).map(|i| i + 1), successor);
        }
        assert_eq!(slots(None, &empty), (None, None, None));
        assert_eq!(json_decimal_candidate(false, Some(100), &empty), None);

        let ir = json_ir();
        let declaration = |name| ir.functions.iter().find(|f| f.name == name).unwrap();
        let d = declaration("__compat_es5_dispatch").index;
        let template = declaration(JSON_DECIMAL_SCAN);
        assert_eq!(template.index, d + 127);
        for (index, expected) in [
            (227, (None, Some(228), Some(229))),
            (228, (None, None, None)),
            (229, (Some(227), Some(228), None)),
        ] {
            for table in 0..3 {
                let mut occupied = empty.clone();
                add_occupancy(&mut occupied, table, index, template, &ir);
                assert_eq!(
                    slots(Some(100), &occupied),
                    expected,
                    "{index}: table {table}"
                );
            }
        }

        let parse = "__compat_es5_json_parse";
        let parse_index = declaration(parse).index;
        let loops = |ir: &FrontendIr| scanner_loops(&ir.function_impls[&parse_index].body_stmts);
        let baseline = loops(&ir);
        let shared_quote_loops = json_emission_shape(&ir, "__compat_es5_json_stringify", d + 129).0;
        let inline_render =
            JSON_TEST_OCCUPANCY.with(|cell| with_override(cell, None, Some(d + 126), json_ir));
        let shared_measure_inline_render_loops =
            json_emission_shape(&inline_render, "__compat_es5_json_stringify", d + 129).0;
        let check = |ir: &FrontendIr, decimal: bool, decoder: bool, measure: bool| {
            let find = |name| {
                ir.functions
                    .iter()
                    .find(|f| f.name == name)
                    .map(|f| f.index)
            };
            for (name, offset, present) in [
                (JSON_DECIMAL_SCAN, 127, decimal),
                (JSON_DECODE, 128, decoder),
                (JSON_QUOTE_MEASURE, 129, measure),
            ] {
                assert_eq!(find(name), present.then_some(d + offset), "{name}");
                assert_eq!(
                    ir.function_impls.contains_key(&(d + offset)),
                    present || find("__compat_es5_undefined") == Some(d + offset),
                    "{name} impl"
                );
            }
            let undefined = find("__compat_es5_undefined").unwrap();
            assert_eq!(
                undefined,
                ir.functions.iter().map(|f| f.index).max().unwrap()
            );
            if measure {
                assert_eq!(undefined, d + 130);
            } else if decoder {
                assert_eq!(undefined, d + 129);
            }
            assert_eq!(
                json_emission_shape(ir, parse, d + 128).1,
                if decoder { 3 } else { 0 }
            );
            let quote = json_emission_shape(ir, "__compat_es5_json_stringify", d + 129);
            if measure {
                assert_eq!(quote.1, 9);
            } else {
                // The existing undefined helper may reuse the quote slot.
                // Check quote inlining independently of calls to that index,
                // with the same writer layout on both sides of the comparison.
                let shared_quote_loops = if decoder {
                    shared_quote_loops
                } else {
                    shared_measure_inline_render_loops
                };
                assert_eq!(quote.0, shared_quote_loops + 9);
                if undefined != d + 129 {
                    assert_eq!(quote.1, 0);
                }
            }
        };
        check(&ir, true, true, true);
        for (offset, decimal, decoder, measure) in [
            (127, false, true, true),
            (128, false, false, false),
            (129, true, true, false),
        ] {
            let inline = JSON_TEST_OCCUPANCY
                .with(|cell| with_override(cell, None, Some(d + offset), json_ir));
            check(&inline, decimal, decoder, measure);
            let count = loops(&inline);
            match offset {
                127 => {
                    assert_eq!(count, baseline + 16, "four original four-loop scanners");
                    record_decimal_fallback_binding(&inline);
                }
                128 => assert!(count > baseline + 16, "decimal and decoder both inline"),
                129 => assert_eq!(count, baseline, "only quote measure is inline"),
                _ => unreachable!(),
            }
        }
        let no_pool = DISABLE_TEST_POOL.with(|cell| with_override(cell, false, true, json_ir));
        assert!(
            no_pool
                .functions
                .iter()
                .all(|f| !f.name.starts_with(NAME_PREFIX))
        );
        check(&no_pool, true, true, true);
    }

    fn scanner_loops_in_expression(expr: &Expr) -> usize {
        match expr {
            Expr::Block { stmts, expr } => scanner_loops(stmts) + scanner_loops_in_expression(expr),
            Expr::IfElse {
                then_expr,
                else_expr,
                ..
            } => scanner_loops_in_expression(then_expr) + scanner_loops_in_expression(else_expr),
            _ => 0,
        }
    }

    fn scanner_loops(stmts: &[Stmt]) -> usize {
        stmts
            .iter()
            .map(|stmt| match stmt {
                Stmt::While { body, .. } => 1 + scanner_loops(body),
                Stmt::IfElse {
                    then_branch,
                    else_branch,
                    ..
                } => scanner_loops(then_branch) + scanner_loops(else_branch),
                Stmt::Assign { expr, .. } | Stmt::Let { expr, .. } => {
                    scanner_loops_in_expression(expr)
                }
                _ => 0,
            })
            .sum()
    }

    // The lease runner compares this full projection with the frozen parent.
    // It normalizes unordered Object schemas without reordering IR operands.
    fn record_decimal_fallback_binding(ir: &FrontendIr) {
        if let Some(path) = std::env::var_os("COMPAT_JSON_DECIMAL_FALLBACK_BINDING_OUT") {
            use std::io::Write;
            std::fs::File::create_new(path)
                .and_then(|mut file| file.write_all(binding(ir).as_bytes()))
                .expect("record decimal fallback IR binding");
        }
    }

    fn binding(ir: &vm::FrontendIr) -> String {
        use std::collections::BTreeMap;
        // Sort only unordered tables; retain the order of all statements,
        // declarations, arguments, local bindings and metadata candidates.
        format!(
            "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n",
            ir.locals,
            ir.local_bindings,
            ir.stmts,
            ir.stmt_sources,
            ir.functions,
            ir.function_impls.iter().collect::<BTreeMap<_, _>>(),
            ir.function_sources.iter().collect::<BTreeMap<_, _>>(),
            ir.struct_schemas.iter().collect::<BTreeMap<_, _>>(),
            ir.unknown_type_spans,
            ir.use_declarations,
            ir.implicit_extern_names,
            ir.host_api_metadata,
            ir.lexer_tokens,
        )
    }

    fn add_occupancy(
        ir: &mut FrontendIr,
        table: u8,
        index: u16,
        template: &vm::FunctionDecl,
        source: &FrontendIr,
    ) {
        match table {
            0 => {
                let mut decl = template.clone();
                decl.index = index;
                ir.functions.push(decl);
            }
            1 => {
                ir.function_impls
                    .insert(index, source.function_impls[&template.index].clone());
            }
            2 => {
                ir.function_sources
                    .insert(index, "test occupancy".to_owned());
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn json_render_reservation_keeps_existing_json_layout() {
        use super::super::object::{
            JSON_DECIMAL_SCAN, JSON_DECODE, JSON_QUOTE_MEASURE, JSON_QUOTE_RENDER,
            json_decimal_candidate, json_decode_candidate, json_measure_candidate,
            json_render_candidate,
        };
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        let ir = json_ir();
        let find = |ir: &FrontendIr, name: &str| {
            ir.functions
                .iter()
                .find(|f| f.name == name)
                .map(|f| f.index)
        };
        let dispatch = "__compat_es5_dispatch";
        let d = find(&ir, dispatch).unwrap();
        let template = ir.functions.iter().find(|f| f.index == d).unwrap();
        for (d, expected) in [
            (
                Some(0xFF09),
                [Some(0xFF87), Some(0xFF88), Some(0xFF89), Some(0xFF8A)],
            ),
            (
                Some(0xFF0A),
                [Some(0xFF88), Some(0xFF89), Some(0xFF8A), None],
            ),
            (Some(0xFF0B), [None; 4]),
            (Some(u16::MAX), [None; 4]),
            (None, [None; 4]),
        ] {
            assert_eq!(
                [
                    json_render_candidate(true, d, &empty),
                    json_decimal_candidate(true, d, &empty),
                    json_decode_candidate(true, d, &empty),
                    json_measure_candidate(true, d, &empty),
                ],
                expected
            );
            assert_eq!(json_render_candidate(false, d, &empty), None);
        }
        for table in 0..3 {
            for offset in [125, 126, 127, 128, 129, 130] {
                let mut occupied = empty.clone();
                add_occupancy(&mut occupied, table, d + offset, template, &ir);
                assert_eq!(
                    json_render_candidate(true, Some(d), &occupied),
                    (offset < 126).then_some(d + 126)
                );
            }
        }

        let stringify = "__compat_es5_json_stringify";
        let render = d + 126;
        let shape = json_emission_shape(&ir, stringify, render);
        assert_eq!(shape.1, 9);
        let check = |ir: &FrontendIr, present: [bool; 4], expected_undefined| {
            for (i, name) in [
                JSON_QUOTE_RENDER,
                JSON_DECIMAL_SCAN,
                JSON_DECODE,
                JSON_QUOTE_MEASURE,
            ]
            .into_iter()
            .enumerate()
            {
                let slot = render + i as u16;
                assert_eq!(find(ir, name), present[i].then_some(slot), "{name}");
                assert_eq!(
                    ir.function_impls.contains_key(&slot),
                    present[i] || expected_undefined == Some(slot)
                );
            }
            assert_eq!(find(ir, "__compat_es5_undefined"), expected_undefined);
            assert_eq!(
                ir.functions.iter().map(|f| f.index).max(),
                expected_undefined
            );
        };
        check(&ir, [true; 4], Some(d + 130));
        for (offset, present, expected_undefined) in [
            (126, [false, true, true, true], Some(d + 130)),
            (127, [true, false, true, true], Some(d + 130)),
            (128, [false; 4], None),
            (129, [true, true, true, false], Some(d + 129)),
        ] {
            let forced = JSON_TEST_OCCUPANCY
                .with(|cell| with_override(cell, None, Some(d + offset), json_ir));
            let actual_undefined = if offset == 128 {
                let slot = find(&forced, "__compat_es5_undefined").unwrap();
                assert!(slot < render);
                Some(slot)
            } else {
                expected_undefined
            };
            check(&forced, present, actual_undefined);
            let calls = json_emission_shape(&forced, stringify, render);
            assert_eq!(calls.1, if present[0] { 9 } else { 0 });
            if offset == 126 {
                assert_eq!(calls.0, shape.0 + 9);
                if let Some(path) = std::env::var_os("COMPAT_JSON_RENDER_FALLBACK_BINDING_OUT") {
                    use std::io::Write;
                    std::fs::File::create_new(path)
                        .and_then(|mut file| file.write_all(binding(&forced).as_bytes()))
                        .expect("record full render fallback IR binding");
                }
            }
        }
        let no_pool = DISABLE_TEST_POOL.with(|cell| with_override(cell, false, true, json_ir));
        assert_eq!(find(&no_pool, JSON_QUOTE_RENDER), Some(d + 126));
        assert!(
            !no_pool
                .functions
                .iter()
                .any(|f| f.name.starts_with(NAME_PREFIX))
        );

        let lower = |source: &str| {
            let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
            let context = vm::SourceFrontendContext {
                source_id: 0,
                original_path: None,
                phase: vm::ParsePhase::Standalone,
                host_api_catalog: Some(&catalog),
                imports: &[],
            };
            vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, source, &context).unwrap()
        };
        let adapters = "function f(x){return String(x);} f(1); String.fromCharCode(65); (2).toString(16); new Array(1);";
        let off = lower(adapters);
        assert_eq!(find(&off, JSON_QUOTE_RENDER), None);
        let ascii = lower(&format!("{adapters} JSON;"));
        let dispatch_id = find(&ascii, dispatch).unwrap();
        for (offset, name) in [
            (65, "__compat_es5_string_repeat"),
            (66, "__compat_es5_string_from_code"),
            (67, "__compat_es5_string_call"),
            (68, "__compat_es5_number_proto_to_string"),
            (69, "__compat_es5_array_constructor"),
            (126, JSON_QUOTE_RENDER),
        ] {
            assert_eq!(find(&ascii, name), Some(dispatch_id + offset));
        }
        assert!(ascii.function_impls.contains_key(&(dispatch_id - 1)));
        let pool = |ir: &FrontendIr| {
            ir.functions
                .iter()
                .filter(|f| f.name.starts_with(NAME_PREFIX))
                .map(|f| f.index)
                .collect::<Vec<_>>()
        };
        let ascii_count = pool(&ascii).len();
        for count in [1_u16, 63, 64, 65] {
            let mut source = format!("{adapters} JSON;");
            for i in 0..count {
                source.push_str(&format!("var s{i}='abc\\u{:04x}';", 0x300 + i));
            }
            let found = lower(&source);
            let d = find(&found, dispatch).unwrap();
            let expected = (ascii_count + count as usize).min(64);
            assert_eq!(
                pool(&found),
                (d + 1..=d + expected as u16).collect::<Vec<_>>()
            );
            assert_eq!(find(&found, JSON_QUOTE_RENDER), Some(d + 126));
            assert_eq!(find(&found, "__compat_es5_string_repeat"), Some(d + 65));
        }
    }

    #[test]
    fn json_render_pin_rejects_inconsistent_reservation() {
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        let (origin, dispatch, decoder, index) = (Some(101), Some(100), Some(228), 226);
        for (o, d, r, i) in [
            (origin, dispatch, decoder, index),
            (Some(0xFF0A), Some(0xFF09), Some(0xFF89), 0xFF87),
            (Some(0xFF0B), Some(0xFF0A), Some(0xFF8A), 0xFF88),
        ] {
            assert_eq!(validate_json_render_pin(o, d, r, i, &empty), Ok(()));
        }
        let offset = "json render index is not the reserved offset above the utf16 pool";
        let predecessor = "json render dispatch differs from the armed utf16 pool predecessor";
        let reservation = "json render is missing its decoder reservation";
        for (o, d, r, i, reason) in [
            (
                None,
                dispatch,
                decoder,
                index,
                "json render reserved before the utf16 pool was armed",
            ),
            (
                Some(0),
                dispatch,
                decoder,
                index,
                "utf16 pool origin has no dispatch predecessor",
            ),
            (origin, None, decoder, index, predecessor),
            (origin, Some(99), decoder, index, predecessor),
            (origin, dispatch, decoder, 164, offset),
            (origin, dispatch, decoder, 227, offset),
            (Some(u16::MAX), Some(u16::MAX - 1), None, index, offset),
            (Some(0xFF81), Some(0xFF80), None, 0xFFFE, reservation),
            (origin, dispatch, None, index, reservation),
            (origin, dispatch, Some(229), index, reservation),
            (
                Some(0xFF0C),
                Some(0xFF0B),
                Some(0xFF8B),
                0xFF89,
                "json render and decoder must leave a guest successor",
            ),
        ] {
            assert_eq!(validate_json_render_pin(o, d, r, i, &empty), Err(reason));
        }
        let ir = json_ir();
        let template = ir
            .functions
            .iter()
            .find(|f| f.name == "__compat_es5_dispatch")
            .unwrap();
        for slot in [index - 1, index, index + 1] {
            for table in 0..3 {
                let mut occupied = empty.clone();
                add_occupancy(&mut occupied, table, slot, template, &ir);
                let expected = if slot < index {
                    Ok(())
                } else {
                    Err("json render index is not above every function declared before it")
                };
                assert_eq!(
                    validate_json_render_pin(origin, dispatch, decoder, index, &occupied),
                    expected
                );
            }
        }
    }

    #[test]
    fn json_decimal_pin_rejects_inconsistent_reservation() {
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        let (origin, dispatch, decoder, index) = (Some(101), Some(100), Some(228), 227);
        for (o, d, r, i) in [
            (origin, dispatch, decoder, index),
            (Some(0xFF0A), Some(0xFF09), Some(0xFF89), 0xFF88),
            (Some(0xFF0B), Some(0xFF0A), Some(0xFF8A), 0xFF89),
        ] {
            assert_eq!(validate_json_decimal_pin(o, d, r, i, &empty), Ok(()));
        }
        let missing_origin = "json decimal reserved before the utf16 pool was armed";
        let bad_dispatch = "json decimal dispatch differs from the armed utf16 pool predecessor";
        let bad_index = "json decimal index is not the reserved offset above the utf16 pool";
        let bad_decoder = "json decimal is missing its adjacent decoder reservation";
        for (o, d, r, i, reason) in [
            (None, dispatch, decoder, index, missing_origin),
            (
                Some(0),
                dispatch,
                decoder,
                index,
                "utf16 pool origin has no dispatch predecessor",
            ),
            (origin, None, decoder, index, bad_dispatch),
            (origin, Some(99), decoder, index, bad_dispatch),
            (origin, dispatch, Some(165), 164, bad_index),
            (origin, dispatch, Some(229), 228, bad_index),
            (Some(u16::MAX), Some(u16::MAX - 1), None, index, bad_index),
            (origin, dispatch, None, index, bad_decoder),
            (origin, dispatch, Some(229), index, bad_decoder),
            (
                Some(0xFF0C),
                Some(0xFF0B),
                Some(0xFF8B),
                0xFF8A,
                "json decimal and decoder must leave a guest successor",
            ),
        ] {
            assert_eq!(validate_json_decimal_pin(o, d, r, i, &empty), Err(reason));
        }
        let source = json_ir();
        let template = source
            .functions
            .iter()
            .find(|f| f.name == "__compat_es5_dispatch")
            .unwrap();
        for occupied in [index - 1, index, index + 1] {
            for table in 0..3 {
                let mut ir = empty.clone();
                add_occupancy(&mut ir, table, occupied, template, &source);
                let expected = if occupied < index {
                    Ok(())
                } else {
                    Err("json decimal index is not above every function declared before it")
                };
                assert_eq!(
                    validate_json_decimal_pin(origin, dispatch, decoder, index, &ir),
                    expected
                );
            }
        }
    }
    #[test]
    fn json_skip_space_reservation_keeps_existing_json_layout() {
        use super::super::object::{
            JSON_DECIMAL_SCAN, JSON_DECODE, JSON_QUOTE_MEASURE, JSON_QUOTE_RENDER, JSON_SKIP_SPACE,
            json_skip_space_candidate as candidate,
        };
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        for (dispatch, expected) in [
            (Some(0xFF09), Some(0xFF86)),
            (Some(0xFF0A), Some(0xFF87)),
            (Some(0xFF0B), None),
            (Some(0xFF7F), None),
            (Some(u16::MAX), None),
            (None, None),
        ] {
            assert_eq!(candidate(true, dispatch, &empty), expected);
            assert_eq!(candidate(false, dispatch, &empty), None);
        }
        let find = |ir: &FrontendIr, name: &str| {
            ir.functions
                .iter()
                .find(|f| f.name == name)
                .map(|f| f.index)
        };
        let ir = json_ir();
        let d = find(&ir, "__compat_es5_dispatch").unwrap();
        let template = ir.functions.iter().find(|f| f.index == d).unwrap();
        for table in 0..3 {
            for offset in [64, 124, 125, 126, 127, 128, 129, 130] {
                let mut occupied = empty.clone();
                add_occupancy(&mut occupied, table, d + offset, template, &ir);
                assert_eq!(
                    candidate(true, Some(d), &occupied),
                    (offset < 125).then_some(d + 125)
                );
            }
        }
        let parse = "__compat_es5_json_parse";
        let shape = json_emission_shape(&ir, parse, d + 125);
        assert_eq!(shape.1, 16);
        let names = [
            JSON_SKIP_SPACE,
            JSON_QUOTE_RENDER,
            JSON_DECIMAL_SCAN,
            JSON_DECODE,
            JSON_QUOTE_MEASURE,
        ];
        for forced in [None, Some(125), Some(126), Some(127), Some(128), Some(129)] {
            let got = JSON_TEST_OCCUPANCY
                .with(|cell| with_override(cell, None, forced.map(|o| d + o), json_ir));
            for (offset, name) in (125..=129).zip(names) {
                let active = forced != Some(128) && forced != Some(offset);
                assert_eq!(find(&got, name), active.then_some(d + offset));
                if active {
                    assert!(got.function_impls.contains_key(&(d + offset)));
                }
            }
            let undef = find(&got, "__compat_es5_undefined").expect("boxed Undefined helper");
            assert_eq!(got.functions.iter().map(|f| f.index).max(), Some(undef));
            match forced {
                Some(128) => assert!(undef < d + 125),
                Some(129) => assert_eq!(undef, d + 129),
                _ => assert_eq!(undef, d + 130),
            }
            let calls = json_emission_shape(&got, parse, d + 125);
            assert_eq!(
                calls.1,
                if matches!(forced, Some(125 | 128)) {
                    0
                } else {
                    16
                }
            );
            if forced == Some(125) {
                assert_eq!(calls.0, shape.0 + 16);
                if let Some(path) = std::env::var_os("COMPAT_JSON_SKIP_FALLBACK_BINDING_OUT") {
                    use std::io::Write;
                    std::fs::File::create_new(path)
                        .and_then(|mut f| f.write_all(binding(&got).as_bytes()))
                        .unwrap();
                }
            }
        }
        let no_pool = DISABLE_TEST_POOL.with(|cell| with_override(cell, false, true, json_ir));
        assert_eq!(find(&no_pool, JSON_SKIP_SPACE), Some(d + 125));
        assert!(
            !no_pool
                .functions
                .iter()
                .any(|f| f.name.starts_with(NAME_PREFIX))
        );
        let lower = |source: &str| {
            let catalog = crate::runtime::cli::reference_array_cli_effective_catalog();
            let context = vm::SourceFrontendContext {
                source_id: 0,
                original_path: None,
                phase: vm::ParsePhase::Standalone,
                host_api_catalog: Some(&catalog),
                imports: &[],
            };
            vm::SourcePlugin::parse_source(&crate::JAVASCRIPT_ES5_PLUGIN, source, &context).unwrap()
        };
        let adapters = "function f(x){return String(x);} f(1); String.fromCharCode(65); (2).toString(16); new Array(1);";
        assert_eq!(find(&lower(adapters), JSON_SKIP_SPACE), None);
        let src = format!("{adapters} JSON;");
        let initial = lower(&src)
            .functions
            .iter()
            .filter(|f| f.name.starts_with(NAME_PREFIX))
            .count();
        for count in [1_u16, 63, 64, 65] {
            let mut source = src.clone();
            for i in 0..count {
                source.push_str(&format!("var s{i}='abc\\u{:04x}';", 0x300 + i));
            }
            let found = lower(&source);
            let d = find(&found, "__compat_es5_dispatch").unwrap();
            assert_eq!(find(&found, JSON_SKIP_SPACE), Some(d + 125));
            for (offset, name) in (65..=69).zip([
                "__compat_es5_string_repeat",
                "__compat_es5_string_from_code",
                "__compat_es5_string_call",
                "__compat_es5_number_proto_to_string",
                "__compat_es5_array_constructor",
            ]) {
                assert_eq!(find(&found, name), Some(d + offset));
            }
            assert_eq!(
                found
                    .functions
                    .iter()
                    .filter(|f| f.name.starts_with(NAME_PREFIX))
                    .map(|f| f.index)
                    .collect::<Vec<_>>(),
                (1..=(initial + usize::from(count)).min(64) as u16)
                    .map(|i| d + i)
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn json_skip_space_pin_rejects_inconsistent_reservation() {
        let empty = vm::compiler::ir::LocalIrBuilder::new().finish(Vec::new());
        let (origin, dispatch, decoder, index) = (Some(101), Some(100), Some(228), 225);
        let check = |o, d, r, i| validate_json_skip_space_pin(o, d, r, i, &empty);
        assert_eq!(check(origin, dispatch, decoder, index), Ok(()));
        assert_eq!(
            check(None, dispatch, decoder, index),
            Err("json skip-space reserved before the utf16 pool was armed")
        );
        assert_eq!(
            check(Some(0), dispatch, decoder, index),
            Err("utf16 pool origin has no dispatch predecessor")
        );
        assert_eq!(
            check(origin, Some(99), decoder, index),
            Err("json skip-space dispatch differs from the armed utf16 pool predecessor")
        );
        for bad_index in [164, 224, 226] {
            assert_eq!(
                check(origin, dispatch, decoder, bad_index),
                Err("json skip-space index is not the reserved offset above the utf16 pool")
            );
        }
        for bad in [None, Some(227), Some(229)] {
            assert_eq!(
                check(origin, dispatch, bad, index),
                Err("json skip-space is missing its decoder reservation")
            );
        }
        assert_eq!(
            check(Some(0xFF0B), Some(0xFF0A), Some(0xFF8A), 0xFF87),
            Ok(())
        );
        assert_eq!(
            check(Some(0xFF0C), Some(0xFF0B), Some(0xFF8B), 0xFF88),
            Err("json skip-space is missing its decoder reservation")
        );
        assert_eq!(
            check(Some(0xFF0F), Some(0xFF0E), Some(0xFF8E), 0xFF8B),
            Err("json skip-space and its successor must fit below the builtin floor")
        );
        assert_eq!(
            check(Some(u16::MAX), Some(u16::MAX - 1), None, index),
            Err("json skip-space index is not the reserved offset above the utf16 pool")
        );
        let ir = json_ir();
        let template = ir
            .functions
            .iter()
            .find(|f| f.name == "__compat_es5_dispatch")
            .expect("declared dispatch implementation for occupation controls");
        for table in 0..3 {
            for (occupied, expected) in [
                (index - 1, Ok(())),
                (
                    index,
                    Err("json skip-space index is not above every function declared before it"),
                ),
                (
                    index + 1,
                    Err("json skip-space index is not above every function declared before it"),
                ),
            ] {
                let mut probe = empty.clone();
                add_occupancy(&mut probe, table, occupied, template, &ir);
                assert_eq!(
                    validate_json_skip_space_pin(origin, dispatch, decoder, index, &probe),
                    expected
                );
            }
        }
    }
}
