//! One managed value -> text conversion for the ES5 family guests.
//!
//! `load(path)` must convert an arbitrary guest actual to the String a path is
//! read from, and the family's next slice (`Function(…)`) needs the same
//! conversion for its parameters and body. Neither existing mechanism is a
//! ToString: the units bridge is a *format* step for an already-String value
//! (a non-String actual passes through unchanged), and the realm's own
//! `String(value)` helper refuses plain objects.
//!
//! Every arm reuses an accepted producer:
//!
//! * STRING passes through unchanged — no conversion and no allocation;
//! * NUMBER uses the managed Number-to-String producer (ES5 9.8.1);
//! * BOOLEAN/NULL/UNDEFINED use the fixed scalar producer;
//! * an OBJECT answers the literal `[object Object]`, published from 15 ASCII
//!   units through the UTF-16 bridge.
//!
//! Pin parity: plain objects and `Date` answer `[object Object]`; Arrays join
//! and Functions render their source text there. Those two stay recorded
//! divergences, because their `toString` is a separate dispatch feature a host
//! adapter cannot reach.
//!
//! The result is published into the caller's own root frame (`frame`,
//! `entry`), so it stays rooted exactly as long as the caller keeps the frame
//! open. No value beyond `(carrier, value, frame, entry)` is read.
use super::super::prelude::object::{Emit, assign, branch, call, declare, int, or, tag_is, var};
use super::*;
use vm::BuiltinFunction as B;

const HELPER: &str = "__compat_es5_managed_to_string";
/// `[object Object]`: the pin's ToString of an object that is neither an
/// Array nor a function.
const OBJECT_TEXT: &[u8] = b"[object Object]";

fn push_ascii(units: u16, token: &[u8], line: u32) -> Vec<Stmt> {
    token
        .iter()
        .map(|byte| {
            assign(
                units,
                call(
                    B::ArrayPush.call_index(),
                    vec![Expr::MoveVar(units), int(i64::from(*byte))],
                ),
                line,
            )
        })
        .collect()
}

impl Lowerer<'_> {
    /// Append (once) the private managed ToString helper and return its index.
    ///
    /// The caller supplies a creation site inside a `frame` trade; the helper
    /// takes the same `(carrier, value, frame, entry)` shape the accepted
    /// scalar and Number producers use, and republishes into that exact root
    /// entry.
    pub(in crate::javascript) fn managed_to_string_helper(
        &mut self,
        ir: &mut FrontendIr,
        carrier_schema: &TypeSchema,
        span: swc_common::Span,
        stmts: &mut Vec<Stmt>,
    ) -> Result<u16, ParseError> {
        if let Some(index) = self.helper_managed_to_string {
            return Ok(index);
        }
        self.ensure_number_string_prerequisites(ir, span)?;
        self.append_fixed_scalar_string_helper(ir, carrier_schema, span, stmts)?;
        let number = self.number_string_managed();
        let fixed = self.fixed_scalar_string();
        let publish = self
            .utf16_publish_helper()
            .ok_or_else(|| self.error(span, "managed ToString requires the UTF-16 bridge"))?;
        // A reused prerequisite may return without synchronizing reservations.
        // Both bounds must agree before the private kernel reserves slots.
        ir.locals = ir.locals.max(usize::from(self.next_slot));
        self.next_slot = u16::try_from(ir.locals)
            .map_err(|_| self.error(span, "managed ToString local slot space exhausted"))?;
        let index = heap_emitters::fresh_index(self, ir, span)?;
        let c = self.slot(span)?;
        let value = self.slot(span)?;
        let frame = self.slot(span)?;
        let entry = self.slot(span)?;
        let mut e = Emit::new(self, span, c)?;
        let line = e.line;
        let out = e.boxed()?;
        let units = e.temp(
            TypeSchema::Array(Box::new(TypeSchema::Int)),
            call(B::ArrayNew.call_index(), vec![]),
        )?;
        // Out-of-profile representations are impossible here: the dispatch
        // below is exact on the five managed tags, so no producer sees a value
        // it would have to refuse.
        let scalar = or(
            tag_is(var(value), value::BOOLEAN),
            or(
                tag_is(var(value), value::NULL),
                tag_is(var(value), value::UNDEFINED),
            ),
        );
        let mut object_arm = push_ascii(units, OBJECT_TEXT, line);
        object_arm.push(assign(
            out,
            call(
                publish,
                vec![var(c), Expr::MoveVar(units), var(frame), var(entry)],
            ),
            line,
        ));
        let body = vec![
            // The default arm is the String passthrough.
            assign(out, var(value), line),
            branch(
                tag_is(var(value), value::NUMBER),
                vec![assign(
                    out,
                    call(
                        number,
                        vec![
                            var(c),
                            Self::as_number(value::field(value, "number")),
                            var(frame),
                            var(entry),
                        ],
                    ),
                    line,
                )],
                vec![branch(
                    scalar,
                    vec![assign(
                        out,
                        call(fixed, vec![var(c), var(value), var(frame), var(entry)]),
                        line,
                    )],
                    vec![branch(
                        tag_is(var(value), value::STRING),
                        Vec::new(),
                        object_arm,
                        line,
                    )],
                    line,
                )],
                line,
            ),
        ];
        let body = e.finish(body);
        declare(
            ir,
            stmts,
            HELPER,
            index,
            vec![c, value, frame, entry],
            vec![
                carrier_schema.clone(),
                value::schema(),
                TypeSchema::Int,
                TypeSchema::Int,
            ],
            value::schema(),
            body,
            var(out),
            line,
        );
        self.helper_managed_to_string = Some(index);
        ir.locals = ir.locals.max(usize::from(self.next_slot));
        Ok(index)
    }
}
