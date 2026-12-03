//! Narrow source seam from a parsed Lua chunk onto the binary64 number kernel.
//!
//! Only a grammar kind that is already binary64, or a local this walk just
//! bound from a classified value, enters the kernel. Hex integers and hex
//! floats share one conversion. `LL`, `ULL`, imaginary suffixes, and names
//! this walk did not prove stay outside it. Chains are hoisted with the
//! kernel's temps so a flat source spine does not become an unbounded Core
//! expression. Slot reuse stays with Core. Bitwise calls use the private
//! numeric imports resolved by the caller.

#[path = "hex_binary64.rs"]
mod hex_binary64;

use super::ast::{BinOp, Chunk, Expr, ExprList, LocalName, NumberKind, Span, Stmt, UnOp};
use super::number::{BitwiseBinary, ClassifiedNumber, NumberLowering};
use super::resolve::Resolution;
use vm::compiler::HostCallResolver;
use vm::{FrontendIr, LocalIrBuilder, ParseError, Stmt as CoreStmt};

pub(crate) struct LoweredNumberChunk {
    pub(crate) ir: FrontendIr,
    pub(crate) logical_slots: usize,
    pub(crate) binding_names: Vec<String>,
    /// `resolve_local_expr` calls made while naming this chunk's temps.
    pub(crate) name_probes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NumberSourceError {
    Syntax { message: String },
    CompileUnsupported { reason: UnsupportedReason },
    NotFloat { kind: NumberKind },
}

/// Why a parsed fragment does not enter the binary64 kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UnsupportedReason {
    Statement,
    Operator,
    Expression,
    LiteralForm,
    UnprovenName,
    NotSingle,
    LocalName,
    Kernel { message: String },
}

struct ProvenLocal {
    name: Vec<u8>,
    value: ClassifiedNumber,
}

struct NumberSource<'a> {
    locals: Vec<ProvenLocal>,
    resolver: HostCallResolver<'a>,
}

pub(crate) fn lower_proven_chunk(
    source: &str,
    chunk: &Chunk,
    resolution: &Resolution,
    resolver: HostCallResolver<'_>,
) -> Result<LoweredNumberChunk, NumberSourceError> {
    if let Some(error) = resolution.errors.first() {
        return Err(NumberSourceError::Syntax {
            message: format!("resolve: {error:?}"),
        });
    }
    let mut builder = LocalIrBuilder::new();
    let mut stmts = Vec::new();
    let name_probes = {
        let mut lowering = NumberLowering::new(&mut builder);
        let mut env = NumberSource {
            locals: Vec::new(),
            resolver,
        };
        for stmt in &chunk.body.stmts {
            lower_stmt(source, stmt, &mut lowering, &mut stmts, &mut env)?;
        }
        lowering.name_probes()
    };
    let ir = builder.finish(stmts);
    let binding_names = ir
        .local_bindings
        .iter()
        .map(|(name, _)| name.clone())
        .collect();
    let logical_slots = ir.locals;
    Ok(LoweredNumberChunk {
        ir,
        logical_slots,
        binding_names,
        name_probes,
    })
}

fn lower_stmt(
    source: &str,
    stmt: &Stmt,
    lowering: &mut NumberLowering<'_>,
    stmts: &mut Vec<CoreStmt>,
    env: &mut NumberSource<'_>,
) -> Result<(), NumberSourceError> {
    match stmt {
        Stmt::Empty { .. } => Ok(()),
        Stmt::Local {
            span,
            names,
            values,
        } => lower_local(source, *span, names, values, lowering, stmts, env),
        Stmt::Return { span, values } => {
            let value = single_proven(values)?;
            let lowered = lower_expr(source, value, lowering, stmts, env)?;
            stmts.push(CoreStmt::Expr {
                expr: lowered.into_expr(),
                line: line_of(source, *span),
            });
            Ok(())
        }
        _ => Err(unsupported(UnsupportedReason::Statement)),
    }
}

fn lower_local(
    source: &str,
    span: Span,
    names: &[LocalName],
    values: &ExprList,
    lowering: &mut NumberLowering<'_>,
    stmts: &mut Vec<CoreStmt>,
    env: &mut NumberSource<'_>,
) -> Result<(), NumberSourceError> {
    if names.len() != 1 || values.exprs.len() != 1 {
        return Err(unsupported(UnsupportedReason::NotSingle));
    }
    let lowered = lower_expr(source, &values.exprs[0], lowering, stmts, env)?;
    let name = &names[0].name;
    let text =
        std::str::from_utf8(&name.bytes).map_err(|_| unsupported(UnsupportedReason::LocalName))?;
    let bound = lowering
        .bind_named(text, lowered, line_of(source, span), stmts)
        .map_err(kernel_error)?;
    env.locals.push(ProvenLocal {
        name: name.bytes.clone(),
        value: bound,
    });
    Ok(())
}

fn lower_expr(
    source: &str,
    expr: &Expr,
    lowering: &mut NumberLowering<'_>,
    stmts: &mut Vec<CoreStmt>,
    env: &NumberSource<'_>,
) -> Result<ClassifiedNumber, NumberSourceError> {
    match expr {
        Expr::Number { raw, kind, .. } => lower_number(raw, *kind),
        Expr::Name { name, .. } => lookup_proven(name.bytes.as_slice(), &env.locals),
        Expr::Paren { inner, .. } => lower_expr(source, inner, lowering, stmts, env),
        Expr::Unary { op, expr, .. } => lower_unary(*op, expr, source, lowering, stmts, env),
        Expr::Binary {
            op, left, right, ..
        } => {
            let lhs = lower_expr(source, left, lowering, stmts, env)?;
            // Finish the left value before emitting any right operand temps.
            let lhs = lowering.materialize(lhs, stmts).map_err(kernel_error)?;
            let rhs = lower_expr(source, right, lowering, stmts, env)?;
            apply(*op, lhs, rhs, lowering, stmts, &env.resolver)
        }
        Expr::BinaryChain { base, steps, .. } => {
            let mut acc = lower_expr(source, base, lowering, stmts, env)?;
            for step in steps {
                acc = lowering.materialize(acc, stmts).map_err(kernel_error)?;
                let rhs = lower_expr(source, &step.expr, lowering, stmts, env)?;
                acc = apply(step.op, acc, rhs, lowering, stmts, &env.resolver)?;
            }
            Ok(acc)
        }
        _ => Err(unsupported(UnsupportedReason::Expression)),
    }
}

fn lower_unary(
    op: UnOp,
    expr: &Expr,
    source: &str,
    lowering: &mut NumberLowering<'_>,
    stmts: &mut Vec<CoreStmt>,
    env: &NumberSource<'_>,
) -> Result<ClassifiedNumber, NumberSourceError> {
    if !matches!(op, UnOp::Neg | UnOp::BNot) {
        return Err(unsupported(UnsupportedReason::Operator));
    }
    let inner = lower_expr(source, expr, lowering, stmts, env)?;
    let inner = lowering.materialize(inner, stmts).map_err(kernel_error)?;
    if op == UnOp::Neg {
        Ok(inner.neg())
    } else {
        lowering
            .bitwise_not(&env.resolver, inner)
            .map_err(kernel_error)
    }
}

fn apply(
    op: BinOp,
    lhs: ClassifiedNumber,
    rhs: ClassifiedNumber,
    lowering: &mut NumberLowering<'_>,
    stmts: &mut Vec<CoreStmt>,
    resolver: &HostCallResolver<'_>,
) -> Result<ClassifiedNumber, NumberSourceError> {
    let rhs = lowering.materialize(rhs, stmts).map_err(kernel_error)?;
    let bitwise = match op {
        BinOp::Add => return Ok(lhs.add(rhs)),
        BinOp::Sub => return Ok(lhs.sub(rhs)),
        BinOp::Mul => return Ok(lhs.mul(rhs)),
        BinOp::Div => return Ok(lhs.div(rhs)),
        BinOp::Pow => return Ok(lhs.pow(rhs)),
        BinOp::Mod => return lowering.floor_mod(lhs, rhs).map_err(kernel_error),
        BinOp::Band => BitwiseBinary::And,
        BinOp::Bor => BitwiseBinary::Or,
        BinOp::BXor => BitwiseBinary::Xor,
        BinOp::Shl => BitwiseBinary::Shl,
        BinOp::Shr => BitwiseBinary::Shr,
        BinOp::Sar => BitwiseBinary::Sar,
        _ => return Err(unsupported(UnsupportedReason::Operator)),
    };
    lowering
        .bitwise_binary(resolver, bitwise, lhs, rhs)
        .map_err(kernel_error)
}

fn lower_number(raw: &str, kind: NumberKind) -> Result<ClassifiedNumber, NumberSourceError> {
    let value = match kind {
        NumberKind::Signed64 => return Err(not_float(NumberKind::Signed64)),
        NumberKind::Unsigned64 => return Err(not_float(NumberKind::Unsigned64)),
        NumberKind::Imaginary => return Err(not_float(NumberKind::Imaginary)),
        NumberKind::HexFloat | NumberKind::HexInteger => parse_hex_literal(raw)?,
        NumberKind::Integer | NumberKind::Float => parse_decimal(raw)?,
        NumberKind::Binary => parse_binary_literal(raw)?,
    };
    if value.is_nan() {
        return Err(unsupported(UnsupportedReason::LiteralForm));
    }
    Ok(ClassifiedNumber::literal(value))
}

fn parse_decimal(raw: &str) -> Result<f64, NumberSourceError> {
    let normalized = if raw.starts_with('.') {
        format!("0{raw}")
    } else if let Some(prefix) = raw.strip_suffix('.') {
        format!("{prefix}.0")
    } else {
        raw.to_string()
    };
    normalized
        .parse::<f64>()
        .map_err(|_| unsupported(UnsupportedReason::LiteralForm))
}

fn parse_binary_literal(raw: &str) -> Result<f64, NumberSourceError> {
    let digits = raw
        .get(2..)
        .filter(|digits| !digits.is_empty())
        .ok_or_else(|| unsupported(UnsupportedReason::LiteralForm))?;
    let marker = raw.as_bytes().get(1).copied().unwrap_or(0) | 0x20;
    if raw.len() < 3 || raw.as_bytes()[0] != b'0' || marker != b'b' {
        return Err(unsupported(UnsupportedReason::LiteralForm));
    }
    let mut magnitude: u64 = 0;
    for byte in digits.bytes() {
        let digit = match byte {
            b'0' | b'1' => byte - b'0',
            _ => return Err(unsupported(UnsupportedReason::LiteralForm)),
        };
        let scaled = magnitude
            .checked_mul(2)
            .ok_or_else(|| unsupported(UnsupportedReason::LiteralForm))?;
        magnitude = scaled
            .checked_add(u64::from(digit))
            .ok_or_else(|| unsupported(UnsupportedReason::LiteralForm))?;
    }
    Ok(magnitude as f64)
}

fn parse_hex_literal(raw: &str) -> Result<f64, NumberSourceError> {
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'0' || (bytes[1] | 0x20) != b'x' {
        return Err(unsupported(UnsupportedReason::LiteralForm));
    }
    let body = &bytes[2..];
    let exp_at = body.iter().position(|byte| (byte | 0x20) == b'p');
    let digits = match exp_at {
        Some(at) => &body[..at],
        None => body,
    };
    let bin_exp = match exp_at {
        Some(at) => parse_bin_exp(&body[at + 1..])?,
        None => 0,
    };
    hex_binary64::hex_digits_to_f64(digits, bin_exp)
        .ok_or_else(|| unsupported(UnsupportedReason::LiteralForm))
}

fn parse_bin_exp(text: &[u8]) -> Result<i64, NumberSourceError> {
    if text.is_empty() {
        return Err(unsupported(UnsupportedReason::LiteralForm));
    }
    let (negative, digits) = match text[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return Err(unsupported(UnsupportedReason::LiteralForm));
    }
    let mut magnitude: i64 = 0;
    for byte in digits {
        if !byte.is_ascii_digit() {
            return Err(unsupported(UnsupportedReason::LiteralForm));
        }
        let digit = i64::from(byte - b'0');
        magnitude = match magnitude
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
        {
            Some(value) => value,
            None => return Ok(if negative { i64::MIN } else { i64::MAX }),
        };
    }
    Ok(if negative { -magnitude } else { magnitude })
}

fn lookup_proven(name: &[u8], env: &[ProvenLocal]) -> Result<ClassifiedNumber, NumberSourceError> {
    env.iter()
        .rev()
        .find(|local| local.name == name)
        .map(|local| local.value.clone())
        .ok_or_else(|| unsupported(UnsupportedReason::UnprovenName))
}

fn single_proven(values: &ExprList) -> Result<&Expr, NumberSourceError> {
    if values.exprs.len() == 1 {
        Ok(&values.exprs[0])
    } else {
        Err(unsupported(UnsupportedReason::NotSingle))
    }
}

fn kernel_error(error: ParseError) -> NumberSourceError {
    NumberSourceError::CompileUnsupported {
        reason: UnsupportedReason::Kernel {
            message: error.message,
        },
    }
}

fn unsupported(reason: UnsupportedReason) -> NumberSourceError {
    NumberSourceError::CompileUnsupported { reason }
}

fn not_float(kind: NumberKind) -> NumberSourceError {
    NumberSourceError::NotFloat { kind }
}

fn line_of(source: &str, span: Span) -> u32 {
    let end = usize::try_from(span.start)
        .unwrap_or(source.len())
        .min(source.len());
    let line = source[..end].bytes().filter(|byte| *byte == b'\n').count() + 1;
    u32::try_from(line).unwrap_or(u32::MAX)
}
