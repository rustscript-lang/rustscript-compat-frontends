//! Plan-only emitter for the sealed strict weak-table plan.
//!
//! The emitter accepts exactly one type ([`PlannedUnit`]) and walks plan
//! nodes only. It never reparses, never looks up a catalog entry by source
//! spelling and never reclassifies a call target. Source bytes live only in
//! the analyzed unit used for diagnostics outside this module.

use std::collections::HashMap;

use vm::BuiltinFunction;
use vm::compiler::ir::{FunctionImpl, ResolvedHostCall, ResolvedHostParam};

use super::plan::allocation_safepoint::AllocationSafepoint;
use super::plan::lexical_table_result::LexicalTableResult;
use super::plan::parallel_assignment_gc as assignment;
use super::plan::pending_table_argument::PendingTableArgument;
use super::plan::producer::{Float, Located, Producer, Root, Terminal, Test};
use super::plan::running_call_gc::{Action, Operand, RunningCallGc, Slot};
use super::plan::userdata_callable::{
    CallableResult, Completion, FinalizerInstall, NormalResult, UserdataCallable, UserdataOperand,
};
use super::plan::zero_arg_collect::ZeroArgCollect;
use vm::{
    AssignmentKind, Expr, FrontendIr, HostImportSchema, HostTypeSchema, LocalIrBuilder, LocalSlot,
    Stmt, TypeSchema, ValueType,
};

use super::plan::{
    BindingId, BlockPlan, BuiltinOp, CallablePlan, ExprPlan, HostCallId, HostCallPlan,
    PlanErrorKind, PlanStmt, PlannedImport, PlannedUnit, ProductOp, SiteId, SitePlan, TargetPlan,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmitError {
    InvalidPosition(super::ast::Span),
    PlanInvalid(PlanErrorKind),
    Builder(String),
    DuplicateImport(String),
    UnknownBinding(BindingId),
    UnknownCall(HostCallId),
    UnknownSite(SiteId),
    TargetArityMismatch {
        site: SiteId,
        expected: usize,
        actual: usize,
    },
    GlobalCalleeEmitted(String),
    InvalidUserdataOperand,
    TargetShapeMismatch(&'static str),
    BudgetMismatch {
        counter: &'static str,
        planned: u32,
        actual: u32,
    },
}

impl std::fmt::Display for EmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "emit refusal: {self:?}")
    }
}

impl std::error::Error for EmitError {}

/// Build one real Core IR from one sealed plan.
pub fn emit(plan: &PlannedUnit) -> Result<FrontendIr, EmitError> {
    let imports = plan
        .project_imports()
        .map_err(|error| EmitError::PlanInvalid(error.kind))?;
    let mut emitter = Emitter::new(plan, imports)?;
    // The sealed allocation safepoint owns its whole suffix: the prefix is
    // emitted as an ordinary block, then the private constructor, the
    // immediate numeric write and the terminal return are emitted here with
    // the checked root packet. The generic block walk must not also emit the
    // tail's constructor with a zero-argument call.
    if let Some(CallablePlan::AllocationSafepoint(safepoint)) = plan.callable() {
        return emitter.emit_allocation_safepoint(safepoint);
    }
    emitter.emit_block(plan.chunk())?;
    match plan.callable() {
        Some(CallablePlan::ClosureQualification(plan)) => emitter.emit_closure_qualification(plan),
        Some(CallablePlan::SharedUpvalueQualification(plan)) => emitter.emit_shared_upvalue(plan),
        Some(CallablePlan::TableFieldCallable(plan)) => emitter.emit_table_field_callable(plan),
        Some(CallablePlan::MethodCall(plan)) => emitter.emit_method_call(plan),
        Some(CallablePlan::TableCall(plan)) => emitter.emit_table_call(plan),
        Some(CallablePlan::IndexFallback(plan)) => emitter.emit_index_fallback(plan),
        Some(CallablePlan::NewindexStore(plan)) => emitter.emit_newindex_store(plan),
        Some(CallablePlan::TableLength(plan)) => emitter.emit_table_length(plan),
        Some(CallablePlan::TableIteration(plan)) => emitter.emit_table_iteration(plan),
        Some(CallablePlan::NextTableSum(plan)) => emitter.emit_next_table_sum(plan),
        Some(CallablePlan::RecursiveSum(plan)) => emitter.emit_recursive_sum(plan),
        Some(CallablePlan::RecursiveAccumulator(plan)) => emitter.emit_recursive_accumulator(plan),
        Some(CallablePlan::TwoParamSum(plan)) => emitter.emit_two_param_sum(plan),
        Some(CallablePlan::TerminalBranch(plan)) => emitter.emit_terminal_branch(plan),
        Some(CallablePlan::TerminalEquality(plan)) => emitter.emit_terminal_equality(plan),
        Some(CallablePlan::TerminalLessThan(plan)) => emitter.emit_terminal_less_than(plan),
        Some(CallablePlan::TerminalNotEqual(plan)) => emitter.emit_terminal_not_equal(plan),
        Some(CallablePlan::TerminalLocalArms(plan)) => emitter.emit_terminal_local_arms(plan),
        Some(CallablePlan::TerminalLocalLiteral(plan)) => emitter.emit_terminal_local_literal(plan),
        Some(CallablePlan::TerminalLeLiteral(plan)) => emitter.emit_terminal_le_literal(plan),
        Some(CallablePlan::TerminalMixedArms(plan)) => emitter.emit_terminal_mixed_arms(plan),
        Some(CallablePlan::TerminalTwoNameEquality(plan)) => {
            emitter.emit_terminal_two_name_equality(plan)
        }
        Some(CallablePlan::TerminalTwoNameInequality(plan)) => {
            emitter.emit_terminal_two_name_inequality(plan)
        }
        Some(CallablePlan::TerminalEqNameThen(plan)) => emitter.emit_terminal_eq_name_then(plan),
        Some(CallablePlan::TerminalTwoNameLe(plan)) => emitter.emit_terminal_two_name_le(plan),
        Some(CallablePlan::TerminalNotEqualLiteral(plan)) => {
            emitter.emit_terminal_not_equal_literal(plan)
        }
        Some(CallablePlan::TerminalTwoNameLeLiteral(plan)) => {
            emitter.emit_terminal_two_name_le_literal(plan)
        }
        Some(CallablePlan::TerminalTwoNameLtMixed(plan)) => {
            emitter.emit_terminal_two_name_lt_mixed(plan)
        }
        Some(CallablePlan::TerminalTwoNameNeMixed(plan)) => {
            emitter.emit_terminal_two_name_ne_mixed(plan)
        }
        Some(CallablePlan::TerminalTwoNameEqMixed(plan)) => {
            emitter.emit_terminal_two_name_eq_mixed(plan)
        }
        Some(CallablePlan::TerminalTwoNameEqArms(plan)) => {
            emitter.emit_terminal_two_name_eq_arms(plan)
        }
        Some(CallablePlan::TerminalTwoNameLeMixed(plan)) => {
            emitter.emit_terminal_two_name_le_mixed(plan)
        }
        Some(CallablePlan::TerminalLeNameThen(plan)) => emitter.emit_terminal_le_name_then(plan),
        Some(CallablePlan::TerminalNeNameThen(plan)) => emitter.emit_terminal_ne_name_then(plan),
        Some(CallablePlan::TerminalGuardReturn(plan)) => emitter.emit_terminal_guard_return(plan),
        Some(CallablePlan::TwoNameLocal(plan)) => emitter.emit_two_name_local(plan),
        Some(CallablePlan::LocalSwap(plan)) => emitter.emit_local_swap(plan),
        Some(CallablePlan::ReturnLocalAdd(plan)) => emitter.emit_return_local_add(plan),
        Some(CallablePlan::ReturnLocalSub(plan)) => emitter.emit_return_local_sub(plan),
        Some(CallablePlan::ReturnLocalProduct(plan)) => emitter.emit_return_local_product(plan),
        Some(CallablePlan::ReturnTwoLocalSum(plan)) => emitter.emit_return_two_local_sum(plan),
        Some(CallablePlan::ReturnLocalMinusLiteral(plan)) => {
            emitter.emit_return_local_minus_literal(plan)
        }
        Some(CallablePlan::TerminalLocalMulAssign(plan)) => {
            emitter.emit_terminal_local_mul_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSelfAddAssign(plan)) => {
            emitter.emit_terminal_local_self_add_assign(plan)
        }
        Some(CallablePlan::TerminalLocalAddAssign(plan)) => {
            emitter.emit_terminal_local_add_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalAddAssign(plan)) => {
            emitter.emit_terminal_two_local_add_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSubAssign(plan)) => {
            emitter.emit_terminal_local_sub_assign(plan)
        }
        Some(CallablePlan::ReturnLocalTimesLiteral(plan)) => {
            emitter.emit_return_local_times_literal(plan)
        }
        Some(CallablePlan::ReturnLocalDivLiteral(plan)) => {
            emitter.emit_return_local_div_literal(plan)
        }
        Some(CallablePlan::ReturnLocalModLiteral(plan)) => {
            emitter.emit_return_local_mod_literal(plan)
        }
        Some(CallablePlan::ReturnLocalSelfSum(plan)) => emitter.emit_return_local_self_sum(plan),
        Some(CallablePlan::ReturnLocalSelfDiff(plan)) => emitter.emit_return_local_self_diff(plan),
        Some(CallablePlan::ReturnLocalSelfProduct(plan)) => {
            emitter.emit_return_local_self_product(plan)
        }
        Some(CallablePlan::ReturnLocalSelfQuotient(plan)) => {
            emitter.emit_return_local_self_quotient(plan)
        }
        Some(CallablePlan::ReturnLocalSelfRemainder(plan)) => {
            emitter.emit_return_local_self_remainder(plan)
        }
        Some(CallablePlan::TerminalLocalSelfMulAssign(plan)) => {
            emitter.emit_terminal_local_self_mul_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSelfSubAssign(plan)) => {
            emitter.emit_terminal_local_self_sub_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSelfDivAssign(plan)) => {
            emitter.emit_terminal_local_self_div_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSelfRemAssign(plan)) => {
            emitter.emit_terminal_local_self_rem_assign(plan)
        }
        Some(CallablePlan::TerminalLocalModAssign(plan)) => {
            emitter.emit_terminal_local_mod_assign(plan)
        }
        Some(CallablePlan::TerminalLocalDivAssign(plan)) => {
            emitter.emit_terminal_local_div_assign(plan)
        }
        Some(CallablePlan::ReturnTwoLocalMod(plan)) => emitter.emit_return_two_local_mod(plan),
        Some(CallablePlan::TerminalTwoLocalModAssign(plan)) => {
            emitter.emit_terminal_two_local_mod_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalDivAssign(plan)) => {
            emitter.emit_terminal_two_local_div_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalMulAssign(plan)) => {
            emitter.emit_terminal_two_local_mul_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalSubAssign(plan)) => {
            emitter.emit_terminal_two_local_sub_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalCmpAssign(plan)) => {
            emitter.emit_terminal_two_local_cmp_assign(plan)
        }
        Some(CallablePlan::ReturnParenthesisedSelf(plan)) => {
            emitter.emit_return_parenthesised_self(plan)
        }
        Some(CallablePlan::ReturnNegatedLocal(plan)) => emitter.emit_return_negated_local(plan),
        Some(CallablePlan::ReturnDoubleParenthesisedSelf(plan)) => {
            emitter.emit_return_double_parenthesised_self(plan)
        }
        Some(CallablePlan::ReturnNegatedParenthesisedLocal(plan)) => {
            emitter.emit_return_negated_parenthesised_local(plan)
        }
        Some(CallablePlan::TerminalLocalNegAssign(plan)) => {
            emitter.emit_terminal_local_neg_assign(plan)
        }
        Some(CallablePlan::TerminalLocalParenAssign(plan)) => {
            emitter.emit_terminal_local_paren_assign(plan)
        }
        Some(CallablePlan::TerminalLocalSelfConcatAssign(plan)) => {
            emitter.emit_terminal_local_self_concat_assign(plan)
        }
        Some(CallablePlan::TerminalLocalConcatAssign(plan)) => {
            emitter.emit_terminal_local_concat_assign(plan)
        }
        Some(CallablePlan::TerminalTwoLocalConcatAssign(plan)) => {
            emitter.emit_terminal_two_local_concat_assign(plan)
        }
        Some(CallablePlan::NestedTableFieldChain(plan)) => {
            emitter.emit_nested_table_field_chain(plan)
        }
        Some(CallablePlan::DetachedInnerCapture(plan)) => emitter.emit_detached_inner_capture(plan),
        Some(CallablePlan::MutableNumberUpvalue(plan)) => emitter.emit_mutable_number_upvalue(plan),
        Some(CallablePlan::DynamicCall(plan)) => emitter.emit_dynamic_call(plan),
        Some(CallablePlan::DynamicCallMissingArgument(plan)) => {
            emitter.emit_dynamic_call_missing_argument(plan)
        }
        Some(CallablePlan::DynamicCallParenthesized(plan)) => {
            emitter.emit_dynamic_call_parenthesized(plan)
        }
        Some(CallablePlan::DynamicCallTailCollect(plan)) => {
            emitter.emit_dynamic_call_tail_collect(plan)
        }
        Some(CallablePlan::FloatProducer(plan)) => emitter.emit_producer(plan),
        Some(CallablePlan::UserdataBool(plan, finish)) => {
            emitter.emit_userdata_callable(plan, UserdataExit::Bool(*finish))
        }
        Some(CallablePlan::UserdataCompletion(plan, result)) => {
            emitter.emit_userdata_callable(plan, UserdataExit::Normal(result))
        }
        Some(CallablePlan::UserdataResult(plan, result)) => {
            emitter.emit_userdata_callable(plan, UserdataExit::Protected(result))
        }
        Some(CallablePlan::UserdataFinalizer(plan, result, install)) => {
            emitter.emit_userdata_callable(plan, UserdataExit::Finalizer(result, install))
        }
        Some(CallablePlan::ZeroArgCollect(plan)) => emitter.emit_zero_arg_collect(plan),
        Some(CallablePlan::LexicalTableResult(plan)) => emitter.emit_lexical_table_result(plan),
        Some(CallablePlan::RunningCallGc(plan)) => emitter.emit_running_call_gc(plan),
        Some(CallablePlan::ParallelAssignmentGc(plan)) => emitter.emit_parallel_assignment(plan),
        Some(CallablePlan::AllocationSafepoint(_)) => Err(EmitError::TargetShapeMismatch(
            "the allocation safepoint is emitted with its prefix",
        )),
        Some(CallablePlan::PendingTableArgument(plan)) => emitter.emit_pending_table_argument(plan),
        Some(CallablePlan::ReturnLiteralQuotient(plan)) => {
            emitter.emit_return_literal_quotient(plan)
        }
        Some(CallablePlan::ReturnLiteralConcatChain(plan)) => {
            emitter.emit_return_literal_concat_chain(plan)
        }
        Some(CallablePlan::ReturnNegatedLiteralMod(plan)) => {
            emitter.emit_return_negated_literal_mod(plan)
        }
        Some(CallablePlan::ReturnNegatedPower(plan)) => emitter.emit_return_negated_power(plan),
        Some(CallablePlan::ReturnRightPower(plan)) => emitter.emit_return_right_power(plan),
        Some(CallablePlan::ReturnTwoLiteralPower(plan)) => {
            emitter.emit_return_two_literal_power(plan)
        }
        Some(CallablePlan::ReturnZeroAndString(plan)) => emitter.emit_return_zero_and_string(plan),
        Some(CallablePlan::ReturnNilOrString(plan)) => emitter.emit_return_nil_or_string(plan),
        Some(CallablePlan::ReturnFalseOrString(plan)) => emitter.emit_return_false_or_string(plan),
        Some(CallablePlan::ReturnTrueOrString(plan)) => emitter.emit_return_true_or_string(plan),
        Some(CallablePlan::ReturnZeroOrString(plan)) => emitter.emit_return_zero_or_string(plan),
        Some(CallablePlan::ReturnTrueAndString(plan)) => emitter.emit_return_true_and_string(plan),
        Some(CallablePlan::ReturnFalseAndString(plan)) => {
            emitter.emit_return_false_and_string(plan)
        }
        Some(CallablePlan::ReturnNotFalse(plan)) => emitter.emit_return_not_false(plan),
        Some(CallablePlan::ReturnNotTrue(plan)) => emitter.emit_return_not_true(plan),
        Some(CallablePlan::ReturnOneLtTwo(plan)) => emitter.emit_return_one_lt_two(plan),
        Some(CallablePlan::ReturnTwoLtOne(plan)) => emitter.emit_return_two_lt_one(plan),
        Some(CallablePlan::ReturnOneGtTwo(plan)) => emitter.emit_return_one_gt_two(plan),
        Some(CallablePlan::ReturnTwoGtOne(plan)) => emitter.emit_return_two_gt_one(plan),
        Some(CallablePlan::ReturnOneGeTwo(plan)) => emitter.emit_return_one_ge_two(plan),
        Some(CallablePlan::ReturnTwoGeOne(plan)) => emitter.emit_return_two_ge_one(plan),
        Some(CallablePlan::ReturnOneLeTwo(plan)) => emitter.emit_return_one_le_two(plan),
        Some(CallablePlan::ReturnTwoLeOne(plan)) => emitter.emit_return_two_le_one(plan),
        Some(CallablePlan::ReturnOneEqTwo(plan)) => emitter.emit_return_one_eq_two(plan),
        Some(CallablePlan::ReturnListIndex(plan)) => emitter.emit_return_list_index(plan),
        Some(CallablePlan::ReturnAliasWrite(plan)) => emitter.emit_return_alias_write(plan),
        Some(CallablePlan::ObjectKeyAlias(plan)) => emitter.emit_object_key_alias(plan),
        Some(CallablePlan::ReturnParallelIndexSwap(plan)) => {
            emitter.emit_return_parallel_index_swap(plan)
        }
        Some(CallablePlan::ParallelIndexValueSwap(plan)) => {
            emitter.emit_parallel_index_value_swap(plan)
        }
        Some(CallablePlan::ParallelIndexSavedIndex(plan)) => {
            emitter.emit_parallel_index_saved_index(plan)
        }
        Some(CallablePlan::MissingKeyRead(plan)) => emitter.emit_missing_key_read(plan),
        Some(CallablePlan::ReturnLocalIndex(plan)) => emitter.emit_return_local_index(plan),
        Some(CallablePlan::ExecCalls(plan)) => emitter.emit_exec_calls(plan),
        Some(CallablePlan::ProtectedCall(plan)) => emitter.emit_protected_call(plan),
        Some(CallablePlan::ShortCircuit(plan)) => emitter.emit_short_circuit(plan),
        None => emitter.finish(),
    }
}

#[derive(Clone, Copy)]
enum UserdataExit<'a> {
    Bool(HostCallId),
    Normal(&'a NormalResult),
    Protected(&'a CallableResult),
    Finalizer(&'a CallableResult, &'a FinalizerInstall),
}

#[derive(Clone, Copy)]
enum CompletionStatus {
    Normal = 0,
    Error = 1,
}

impl CompletionStatus {
    fn pair(self, len: u8, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![self as u8, 2, len, 0];
        bytes.extend_from_slice(payload);
        bytes
    }
}

enum CompletionDecoder {
    Zero,
    Pair { status: CompletionStatus, len: u8 },
}

struct Emitter<'a> {
    plan: &'a PlannedUnit,
    builder: LocalIrBuilder,
    imports: Vec<PlannedImport>,
    slots: HashMap<BindingId, LocalSlot>,
    ignored: Option<LocalSlot>,
    ignored_initialized: bool,
    stmts: Vec<Stmt>,
    instructions: u32,
    producer_temps: u32,
    /// Depth of the source numeric `for` body being emitted. Only the source
    /// loop (never a generated Core loop) raises it.
    source_for_depth: u32,
    /// Depth of every Core `For`/`While` body being emitted, source or
    /// generated. A `break` may only land on the innermost loop when both
    /// depths are exactly one, i.e. the nearest Core loop is this source loop.
    core_loop_depth: u32,
}

fn assignment_lookup(
    slots: &std::collections::HashMap<assignment::Slot, LocalSlot>,
    slot: assignment::Slot,
) -> Result<LocalSlot, EmitError> {
    slots
        .get(&slot)
        .copied()
        .ok_or_else(|| EmitError::Builder(format!("missing assignment slot {slot:?}")))
}

impl<'a> Emitter<'a> {
    fn emit_table_iteration(
        mut self,
        w: &super::plan::table_iteration::Witness,
    ) -> Result<FrontendIr, EmitError> {
        use super::plan::table_iteration::Number;
        use vm::compiler::ir::ClosureExpr;

        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|e| EmitError::Builder(e.message))
        };
        let step_state = local("$iteration_step_state")?;
        let step_control = local("$iteration_step_control")?;
        let capture = local("$iteration_capture")?;
        let hook_self = local("$iteration_hook_self")?;
        let step = local("$iteration_lexical_step")?;
        let hook = local("$iteration_lexical_hook")?;
        let t = local("$iteration_receiver")?;
        let m = local("$iteration_metatable")?;
        let setup = local("$iteration_setup")?;
        let state = local("$iteration_state")?;
        let control = local("$iteration_control")?;
        let sum = local("$iteration_sum")?;
        let pair = local("$iteration_pair")?;
        let [
            t_line,
            step_line,
            hook_line,
            m_line,
            store,
            attach,
            collect,
            loop_line,
            output,
        ] = w
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .expect("iteration source locations");
        let write_lines = w
            .writes
            .iter()
            .map(|(_, _, span)| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let mut id = 0;
        let mut host = |args| {
            let call = self.call(id)?;
            id += 1;
            self.call_expr(call, args, None)
        };
        let v = Expr::Var;
        let n = |bits| Expr::Float(f64::from_bits(bits));
        let float = Some(TypeSchema::Float);
        let array = || Some(TypeSchema::Array(Box::new(TypeSchema::Unknown)));
        let iterator_ty = || {
            Some(TypeSchema::Callable {
                params: vec![array().unwrap(), TypeSchema::Float],
                result: Box::new(array().unwrap()),
            })
        };
        let hook_ty = || {
            Some(TypeSchema::Callable {
                params: vec![array().unwrap()],
                result: Box::new(array().unwrap()),
            })
        };
        let field = || Expr::String(w.kind.field().into());
        let clear = |index, line| Stmt::Drop { index, line };
        let set = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };

        let mut cases = Vec::new();
        for clause in &w.clauses {
            let value = match clause.value {
                Number::Literal(bits) => n(bits),
                Number::Read(key) => host(vec![v(step_state), n(key)])?,
            };
            cases.push((clause.control, pack_array(vec![n(clause.next), value])));
        }
        let step_body = cases.into_iter().rev().fold(
            pack_array(vec![Expr::Null, n(w.terminal)]),
            |otherwise, (test, yielded)| Expr::IfElse {
                condition: Box::new(Expr::Eq(Box::new(v(step_control)), Box::new(n(test)))),
                then_expr: Box::new(yielded),
                else_expr: Box::new(otherwise),
            },
        );
        let mut stmts = vec![bind(t, array(), host(vec![])?, t_line)];
        for ((key, value, _), line) in w.writes.iter().zip(write_lines) {
            stmts.push(set(
                t,
                host(vec![v(t), n(*key), value.map_or(Expr::Null, n)])?,
                line,
            ));
        }
        stmts.extend([
            bind(
                step,
                iterator_ty(),
                Expr::Closure(ClosureExpr {
                    param_slots: vec![step_state, step_control],
                    capture_copies: vec![],
                    body: Box::new(step_body),
                }),
                step_line,
            ),
            bind(
                hook,
                hook_ty(),
                Expr::Closure(ClosureExpr {
                    param_slots: vec![hook_self],
                    capture_copies: vec![(step, capture)],
                    body: Box::new(pack_array(vec![v(capture), v(hook_self), n(w.initial)])),
                }),
                hook_line,
            ),
            bind(m, array(), host(vec![])?, m_line),
            set(m, host(vec![v(t), v(m), field(), v(hook), v(step)])?, store),
            set(t, host(vec![v(t), v(m)])?, attach),
        ]);
        let end_scope = vec![
            clear(step, collect),
            clear(hook, collect),
            clear(m, collect),
        ];
        let lookup = if w.collect {
            // Consume the ignored numeric result without allocating a
            // local that Core can coalesce with a callable binding.
            stmts.push(Stmt::IfElse {
                condition: Expr::Block {
                    stmts: end_scope,
                    expr: Box::new(Expr::Eq(
                        Box::new(host(vec![pack_array(vec![v(t)])])?),
                        Box::new(Expr::Float(0.0)),
                    )),
                },
                then_branch: vec![],
                else_branch: vec![],
                line: collect,
            });
            host(vec![v(t), field()])?
        } else {
            Expr::Block {
                stmts: end_scope,
                expr: Box::new(host(vec![v(t), field()])?),
            }
        };
        stmts.extend([
            set(hook, lookup, loop_line),
            bind(
                setup,
                array(),
                Expr::LocalCall(hook, vec![], vec![v(t)], None),
                loop_line,
            ),
            set(
                step,
                host(vec![v(setup), v(t), field(), v(hook)])?,
                loop_line,
            ),
            bind(state, array(), host(vec![v(setup)])?, loop_line),
            bind(
                control,
                float.clone(),
                host(vec![v(setup), Expr::Int(2)])?,
                loop_line,
            ),
            clear(hook, loop_line),
            clear(setup, loop_line),
            bind(sum, float, n(w.sum), loop_line),
        ]);
        let halt = host(vec![v(pair)])?;
        let next = host(vec![v(pair), Expr::Int(0)])?;
        let yielded = if w.sum_keys {
            v(control)
        } else {
            host(vec![v(pair), Expr::Int(1)])?
        };
        let body = vec![
            bind(
                pair,
                array(),
                Expr::LocalCall(step, vec![], vec![v(state), v(control)], None),
                loop_line,
            ),
            Stmt::IfElse {
                condition: halt,
                then_branch: vec![Stmt::Break { line: loop_line }],
                else_branch: vec![],
                line: loop_line,
            },
            set(control, next, loop_line),
            set(
                sum,
                Expr::Add(Box::new(v(sum)), Box::new(yielded)),
                loop_line,
            ),
        ];
        self.instructions += body.len() as u32 + 4 + w.clauses.len() as u32;
        stmts.extend([
            Stmt::While {
                condition: Expr::Bool(true),
                body,
                line: loop_line,
            },
            clear(pair, loop_line),
            clear(step, loop_line),
            clear(state, loop_line),
            Stmt::Expr {
                expr: v(sum),
                line: output,
            },
        ]);
        self.instructions += stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_table_length(
        mut self,
        witness: &super::plan::table_length::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|e| EmitError::Builder(e.message))
        };
        let first = local("$length_first")?;
        let second = local("$length_second")?;
        let f = local("$length_callback")?;
        let t = local("$length_receiver")?;
        let m = local("$length_metatable")?;
        let installed = local("$length_written")?;
        let collected = local("$length_collected")?;
        let callee = (!witness.raw)
            .then(|| local("$length_callee"))
            .transpose()?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![table(), table()],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let add = |left, right| Expr::Add(Box::new(left), Box::new(right));
        let mut child = add(
            host(0, vec![v(first), n(f64::from(witness.keys[0]))])?,
            host(1, vec![v(second), n(f64::from(witness.keys[1]))])?,
        );
        if let Some(offset) = witness.offset {
            child = add(child, n(f64::from_bits(offset)));
        }
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let mut stmts = vec![
            bind(
                f,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![first, second],
                    capture_copies: vec![],
                    body: Box::new(child),
                }),
                l[0],
            ),
            bind(t, Some(table()), host(2, vec![])?, l[1]),
            assign(
                t,
                host(3, vec![v(t), n(1.0), n(f64::from_bits(witness.items[0]))])?,
                l[1],
            ),
            assign(
                t,
                host(4, vec![v(t), n(2.0), n(f64::from_bits(witness.items[1]))])?,
                l[1],
            ),
            bind(m, Some(table()), host(5, vec![])?, l[2]),
            bind(
                installed,
                Some(TypeSchema::Null),
                host(6, vec![v(t), v(m), v(f)])?,
                l[3],
            ),
            assign(t, host(7, vec![v(t), v(m)])?, l[4]),
            bind(
                collected,
                Some(TypeSchema::Float),
                Expr::Block {
                    stmts: vec![
                        Stmt::Drop {
                            index: f,
                            line: l[5],
                        },
                        Stmt::Drop {
                            index: m,
                            line: l[5],
                        },
                    ],
                    expr: Box::new(host(8, vec![pack_array(vec![v(t)])])?),
                },
                l[5],
            ),
        ];
        let lookup = host(9, vec![v(t)])?;
        let result = if let Some(callee) = callee {
            stmts.push(bind(callee, Some(callable()), lookup, l[6]));
            Expr::LocalCall(callee, vec![], vec![v(t), v(t)], None)
        } else {
            lookup
        };
        stmts.push(Stmt::Expr {
            expr: result,
            line: l[6],
        });
        self.instructions += stmts.len() as u32 + 2;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// The sealed `next`-table sum. The fresh private table carries exactly one
    /// live literal entry, so a `next` traversal has exactly one step: the
    /// stored value at that key. The emitted program therefore reads that one
    /// slot through the ordinary numeric read and adds it to the accumulator;
    /// the loop variables, the iterator triple and the previous-key state are
    /// dead after the proof and get no slot and no host step.
    fn emit_next_table_sum(
        mut self,
        witness: &super::plan::next_table_sum::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let table = local("$next.sum.table")?;
        let total = local("$next.sum.total")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table_type = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let v = Expr::Var;
        let n = Expr::Float;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let key = f64::from_bits(witness.key);
        let stmts = vec![
            bind(table, Some(table_type()), host(0, Vec::new())?, l[0]),
            assign(
                table,
                host(1, vec![v(table), n(key), n(f64::from_bits(witness.value))])?,
                l[1],
            ),
            bind(
                total,
                Some(TypeSchema::Float),
                n(f64::from_bits(witness.initial)),
                l[2],
            ),
            assign(
                total,
                Expr::Add(
                    Box::new(v(total)),
                    Box::new(host(2, vec![v(table), n(key)])?),
                ),
                l[3],
            ),
        ];
        let result = host(3, vec![v(total)])?;
        self.instructions = self.instructions.saturating_add(stmts.len() as u32 + 1);
        self.stmts.extend(stmts);
        self.stmts.push(Stmt::Expr {
            expr: result,
            line: l[4],
        });
        self.finish()
    }

    /// Emit the sealed recursive sum.
    ///
    /// Slot 0 is the function binding. The closure captures that slot into
    /// slot 2, so codegen records slot 2 as the prototype self slot: the
    /// capture source is the `Let` index. Slot 1 is the single parameter. The
    /// recursive call and the terminal call each pass one argument. The
    /// instruction count is the number of statements pushed here, not a copy
    /// of the planned budget.
    fn emit_recursive_sum(
        mut self,
        witness: &super::plan::recursive_sum::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let function = local("$recursive.function")?;
        let param = local("$recursive.param")?;
        let self_slot = local("$recursive.self")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let number = |bits| Expr::Float(f64::from_bits(bits));
        let value = Expr::Var;
        let callable = TypeSchema::Callable {
            params: vec![TypeSchema::Float],
            result: Box::new(TypeSchema::Float),
        };
        let recursive = Expr::LocalCall(
            self_slot,
            vec![],
            vec![Expr::Sub(
                Box::new(value(param)),
                Box::new(number(witness.step)),
            )],
            None,
        );
        let base = number(witness.base);
        let body = Expr::IfElse {
            condition: Box::new(Expr::Or(
                Box::new(Expr::Lt(Box::new(value(param)), Box::new(base.clone()))),
                Box::new(Expr::Eq(Box::new(value(param)), Box::new(base.clone()))),
            )),
            then_expr: Box::new(base),
            else_expr: Box::new(Expr::Add(Box::new(value(param)), Box::new(recursive))),
        };
        // The capture source is the binding this `Let` assigns. Codegen turns
        // that identity into the prototype self slot; the body calls that slot
        // with the one decremented argument.
        let closure = Expr::Closure(vm::compiler::ir::ClosureExpr {
            param_slots: vec![param],
            capture_copies: vec![(function, self_slot)],
            body: Box::new(body),
        });
        let stmts = vec![bind(function, Some(callable), closure, lines[0])];
        let terminal = Expr::LocalCall(function, vec![], vec![number(witness.argument)], None);
        self.instructions = self.instructions.saturating_add(stmts.len() as u32 + 1);
        self.stmts.extend(stmts);
        self.stmts.push(Stmt::Expr {
            expr: terminal,
            line: lines[4],
        });
        self.finish()
    }

    /// Emit the sealed recursive accumulator.
    ///
    /// Slot 0 is the function binding. The closure captures that slot into
    /// slot 3, so codegen records slot 3 as the prototype self slot: the
    /// capture source is the `Let` index. Slots 1 and 2 are the two
    /// parameters. The recursive call and the terminal call each pass two
    /// arguments. The instruction count is the number of statements pushed
    /// here, not a copy of the planned budget.
    fn emit_recursive_accumulator(
        mut self,
        witness: &super::plan::recursive_accumulator::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let function = local("$accumulator.function")?;
        let first = local("$accumulator.first")?;
        let second = local("$accumulator.second")?;
        let self_slot = local("$accumulator.self")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let number = |bits| Expr::Float(f64::from_bits(bits));
        let value = Expr::Var;
        let callable = TypeSchema::Callable {
            params: vec![TypeSchema::Float, TypeSchema::Float],
            result: Box::new(TypeSchema::Float),
        };
        let recursive = Expr::LocalCall(
            self_slot,
            vec![],
            vec![
                Expr::Sub(Box::new(value(first)), Box::new(number(witness.step))),
                Expr::Add(Box::new(value(second)), Box::new(value(first))),
            ],
            None,
        );
        let base = number(witness.base);
        let body = Expr::IfElse {
            condition: Box::new(Expr::Or(
                Box::new(Expr::Lt(Box::new(value(first)), Box::new(base.clone()))),
                Box::new(Expr::Eq(Box::new(value(first)), Box::new(base))),
            )),
            then_expr: Box::new(value(second)),
            else_expr: Box::new(recursive),
        };
        // The capture source is the binding this `Let` assigns. Codegen turns
        // that identity into the prototype self slot; the body calls that slot
        // with the decremented counter and the updated accumulator.
        let closure = Expr::Closure(vm::compiler::ir::ClosureExpr {
            param_slots: vec![first, second],
            capture_copies: vec![(function, self_slot)],
            body: Box::new(body),
        });
        let stmts = vec![bind(function, Some(callable), closure, lines[0])];
        let terminal = Expr::LocalCall(
            function,
            vec![],
            vec![number(witness.argument), number(witness.seed)],
            None,
        );
        self.instructions = self.instructions.saturating_add(stmts.len() as u32 + 1);
        self.stmts.extend(stmts);
        self.stmts.push(Stmt::Expr {
            expr: terminal,
            line: lines[4],
        });
        self.finish()
    }

    /// Emit the sealed two-parameter sum.
    ///
    /// Slot 0 is the function binding. Slots 1 and 2 are the parameters. The
    /// closure captures nothing: the body does not call itself, so there is
    /// no self slot. The body is the dynamic-call closure shape, an empty
    /// statement list and one expression, and that expression is the existing
    /// numeric add of the two parameter slots. The terminal call is the same
    /// `LocalCall` those seals already emit, passing the two literal
    /// arguments. The instruction count is the number of statements pushed
    /// here, not a copy of the planned budget.
    fn emit_two_param_sum(
        mut self,
        witness: &super::plan::two_param_sum::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let function = local("$sum.function")?;
        let first = local("$sum.first")?;
        let second = local("$sum.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let number = |bits| Expr::Float(f64::from_bits(bits));
        let value = Expr::Var;
        let callable = TypeSchema::Callable {
            params: vec![TypeSchema::Float, TypeSchema::Float],
            result: Box::new(TypeSchema::Float),
        };
        let body = Expr::Block {
            stmts: vec![],
            expr: Box::new(Expr::Add(Box::new(value(first)), Box::new(value(second)))),
        };
        let closure = Expr::Closure(vm::compiler::ir::ClosureExpr {
            param_slots: vec![first, second],
            capture_copies: vec![],
            body: Box::new(body),
        });
        let stmts = vec![bind(function, Some(callable), closure, lines[0])];
        let terminal = Expr::LocalCall(
            function,
            vec![],
            vec![number(witness.arguments[0]), number(witness.arguments[1])],
            None,
        );
        self.instructions = self.instructions.saturating_add(stmts.len() as u32 + 1);
        self.stmts.extend(stmts);
        self.stmts.push(Stmt::Expr {
            expr: terminal,
            line: lines[2],
        });
        self.finish()
    }

    /// Emit the sealed terminal branch.
    ///
    /// One slot holds the local. The if is one comparison (`n > 0` negated,
    /// so `<=` is a single `cgt`) and one branch. Each arm is a scalar
    /// return: the literal 0, or the local. The instruction count is the
    /// number of statements built here, and the local count is the slot
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_terminal_branch(
        mut self,
        witness: &super::plan::terminal_branch::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$terminal.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let zero = Expr::Float(0.0);
        let comparison = Expr::Not(Box::new(Expr::Gt(
            Box::new(local.clone()),
            Box::new(zero.clone()),
        )));
        let branch = Stmt::IfElse {
            condition: comparison,
            then_branch: vec![Stmt::Expr {
                expr: zero,
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: local,
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_branch_instructions(&stmts, allocated, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal equality.
    ///
    /// One slot holds the local. The if is one equality comparison of that
    /// slot and the pinned literal, in the source operand order, and one
    /// branch. Each arm is a scalar return: the then literal, and either the
    /// else literal or the local. The comparison reads the slot; it does not
    /// fold the initialiser into the literal. The instruction count is the
    /// number of statements built here, and the local count is the slot
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_terminal_equality(
        mut self,
        witness: &super::plan::terminal_equality::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$terminal.equal")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local.clone())
        } else {
            (local.clone(), compared)
        };
        let else_expr = match witness.else_value {
            super::plan::terminal_equality::ElseValue::Literal(bits) => {
                Expr::Float(f64::from_bits(bits))
            }
            super::plan::terminal_equality::ElseValue::Local => local,
        };
        let branch = Stmt::IfElse {
            condition: Expr::Eq(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.then_value)),
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions =
            terminal_equality_instructions(&stmts, allocated, slot, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// less-than comparison of those slots, in the source operand order, and
    /// one branch. Each arm is a scalar return of the pinned literal. The
    /// comparison reads the slots; it does not fold the initialisers. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slots allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_less_than(
        mut self,
        witness: &super::plan::terminal_less_than::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$less.left")?;
        let second = slot("$less.right")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: literal(witness.then_value),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: literal(witness.else_value),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_less_than_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal not-equal.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// not-equal comparison of those slots, in the source operand order, and
    /// one branch. Existing IR has no not-equal node, so the comparison is
    /// `Not(Eq(left, right))`. Each arm is a scalar return of the pinned
    /// literal. The comparison reads the slots; it does not fold the
    /// initialisers. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_not_equal(
        mut self,
        witness: &super::plan::terminal_not_equal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$unequal.first")?;
        let second = slot("$unequal.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: literal(witness.then_value),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: literal(witness.else_value),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_not_equal_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal two-name equality.
    ///
    /// Two slots hold the locals, in declaration order. The if is one equality
    /// comparison of those slots, in the source operand order, and one branch.
    /// Each arm is a scalar return of the pinned literal. The comparison reads
    /// the slots; it does not fold the initialisers. The instruction count is
    /// the number of statements built here, and the local count is the slots
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_terminal_two_name_equality(
        mut self,
        witness: &super::plan::terminal_two_name_equality::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$equal.first")?;
        let second = slot("$equal.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let branch = Stmt::IfElse {
            condition: Expr::Eq(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: literal(witness.then_value),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: literal(witness.else_value),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_equality_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal two-name inequality.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// not-equal comparison of those slots, in the source operand order, and
    /// one branch. Existing IR has no not-equal node, so the comparison is
    /// `Not(Eq(left, right))`. Each arm is a scalar return of the named slot.
    /// The comparison and the arms read the slots; they do not fold the
    /// initialisers. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_two_name_inequality(
        mut self,
        witness: &super::plan::terminal_two_name_inequality::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$inequal.first")?;
        let second = slot("$inequal.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let returned = |returns_first| Expr::Var(if returns_first { first } else { second });
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: returned(witness.then_returns_first),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: returned(witness.else_returns_first),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_inequality_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal two-name equality whose arms return the locals.
    ///
    /// Two slots hold the locals, in declaration order. The if is one equality
    /// of those slots, in the source operand order, and one branch. Each arm is
    /// a scalar return of the named slot. The comparison and the arms read the
    /// slots; they do not fold the initialisers. The instruction count is the
    /// number of statements built here, and the local count is the slots
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_terminal_two_name_eq_arms(
        mut self,
        witness: &super::plan::terminal_two_name_eq_arms::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$eq_arms.first")?;
        let second = slot("$eq_arms.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let returned = |returns_first| Expr::Var(if returns_first { first } else { second });
        let branch = Stmt::IfElse {
            condition: Expr::Eq(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: returned(witness.then_returns_first),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: returned(witness.else_returns_first),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_eq_arms_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than whose arms return the locals.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// less-than comparison of those slots, in the source operand order, and
    /// one branch. Each arm is a scalar return of the named slot. The
    /// comparison and the arms read the slots; they do not fold the
    /// initialisers. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_local_arms(
        mut self,
        witness: &super::plan::terminal_local_arms::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$arms.first")?;
        let second = slot("$arms.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let returned = |returns_first| Expr::Var(if returns_first { first } else { second });
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: returned(witness.then_returns_first),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: returned(witness.else_returns_first),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_local_arms_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than of one local and one literal.
    ///
    /// One slot holds the local. The if is one less-than comparison of that
    /// slot and the pinned literal, in the source operand order, and one
    /// branch. Each arm is a scalar return of the pinned literal. The
    /// comparison reads the slot; it does not fold the initialiser. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slot allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_local_literal(
        mut self,
        witness: &super::plan::terminal_local_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$lt.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local)
        } else {
            (local, compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.then_value)),
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_local_literal_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-or-equal of one local and one literal.
    ///
    /// One slot holds the local. The if is one less-or-equal of that slot and
    /// the pinned literal, in the source operand order, and one branch. Each
    /// arm returns its pinned literal. Existing IR has no less-or-equal node,
    /// so the comparison is `Not(Gt(left, right))` with the operands left in
    /// source order. That is the same node form the at-most-zero seal uses;
    /// this function does not call that emitter, and that emitter still
    /// compares the local against zero. The comparison reads the slot; it
    /// does not fold the initialiser. The instruction count is the number of
    /// statements built here, and the local count is the slot allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_le_literal(
        mut self,
        witness: &super::plan::terminal_le_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$le.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local)
        } else {
            (local, compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Gt(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.then_value)),
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions =
            terminal_le_literal_instructions(&stmts, allocated, slot, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit one source-order equality, negate it, then branch to two literal returns.
    ///
    /// One slot holds the local. The if is one equality of that slot and the
    /// pinned literal, in the source operand order, and one branch. Each arm
    /// returns its pinned literal. Existing IR has no not-equal node, so the
    /// comparison is `Not(Eq(left, right))` with the operands left in source
    /// order. That is the same node form the two-local not-equal seal uses;
    /// this function does not call that emitter, and that emitter still
    /// compares two slots. The comparison reads the slot; it does not fold the
    /// initialiser. The instruction count is the number of statements built
    /// here, and the local count is the slot allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_not_equal_literal(
        mut self,
        witness: &super::plan::terminal_not_equal_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$neqlit.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local)
        } else {
            (local, compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.then_value)),
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_not_equal_literal_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-or-equal whose arms return literals.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// less-or-equal of those slots, in the source operand order, and one
    /// branch. Each arm is a scalar return of the pinned literal. Existing IR
    /// has no less-or-equal node, so the comparison is `Not(Gt(left, right))`
    /// with the operands left in source order. That is the same node form the
    /// two-name less-or-equal seal uses; this function does not call that
    /// emitter, and that emitter still returns the named slots. The comparison
    /// reads the slots; it does not fold the initialisers. The instruction
    /// count is the number of statements built here, and the local count is
    /// the slots allocated here. Both are checked against the pinned budget
    /// before `finish` checks them again.
    fn emit_terminal_two_name_le_literal(
        mut self,
        witness: &super::plan::terminal_two_name_le_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$leqlit.first")?;
        let second = slot("$leqlit.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Gt(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: literal(witness.then_value),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: literal(witness.else_value),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_le_literal_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than whose arms mix one binding and one integer.
    ///
    /// Two slots hold the locals, in declaration order. The if is one less-than
    /// of those slots, in the source operand order, and one branch. One arm
    /// returns the pinned slot. The other returns the pinned integer. The
    /// comparison reads the slots; it does not fold the initialisers. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slots allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_two_name_lt_mixed(
        mut self,
        witness: &super::plan::terminal_two_name_lt_mixed::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$ltmixed.first")?;
        let second = slot("$ltmixed.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let named = Expr::Var(if witness.named_returns_first {
            first
        } else {
            second
        });
        let arm_literal = literal(witness.arm_literal);
        let (then_expr, else_expr) = if witness.then_returns_named {
            (named, arm_literal)
        } else {
            (arm_literal, named)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_lt_mixed_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal not-equal whose arms mix one binding and one integer.
    ///
    /// Two slots hold the locals, in declaration order. The if is one not-equal
    /// of those slots, in the source operand order, and one branch. One arm
    /// returns the pinned slot. The other returns the pinned integer. Existing
    /// IR has no not-equal node, so the comparison is `Not(Eq(left, right))`
    /// with the operands left in source order. That is the same node form the
    /// not-equal seal uses; this function does not call that emitter, and that
    /// emitter still returns a literal from each arm. The comparison and the
    /// named return read the slots; neither folds an initialiser. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slots allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_two_name_ne_mixed(
        mut self,
        witness: &super::plan::terminal_two_name_ne_mixed::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$nemixed.first")?;
        let second = slot("$nemixed.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let named = Expr::Var(if witness.named_returns_first {
            first
        } else {
            second
        });
        let arm_literal = literal(witness.arm_literal);
        let (then_expr, else_expr) = if witness.then_returns_named {
            (named, arm_literal)
        } else {
            (arm_literal, named)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_ne_mixed_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal equality whose arms mix one binding and one integer.
    ///
    /// Two slots hold the locals, in declaration order. The if is one equality
    /// of those slots, in the source operand order, and one branch. One arm
    /// returns the pinned slot. The other returns the pinned integer. The
    /// comparison and the named return read the slots; neither folds an
    /// initialiser. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_two_name_eq_mixed(
        mut self,
        witness: &super::plan::terminal_two_name_eq_mixed::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$eqmixed.first")?;
        let second = slot("$eqmixed.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let named = Expr::Var(if witness.named_returns_first {
            first
        } else {
            second
        });
        let arm_literal = literal(witness.arm_literal);
        let (then_expr, else_expr) = if witness.then_returns_named {
            (named, arm_literal)
        } else {
            (arm_literal, named)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Eq(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_eq_mixed_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-or-equal whose arms mix one binding and one integer.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// greater-than of those slots, in the source operand order, negated, and
    /// one branch. There is no less-or-equal node, so the negation is the
    /// comparison. One arm returns the pinned slot. The other returns the
    /// pinned integer. The comparison and the named return read the slots;
    /// neither folds an initialiser. The instruction count is the number of
    /// statements built here, and the local count is the slots allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_two_name_le_mixed(
        mut self,
        witness: &super::plan::terminal_two_name_le_mixed::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$lemixed.first")?;
        let second = slot("$lemixed.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let named = Expr::Var(if witness.named_returns_first {
            first
        } else {
            second
        });
        let arm_literal = literal(witness.arm_literal);
        let (then_expr, else_expr) = if witness.then_returns_named {
            (named, arm_literal)
        } else {
            (arm_literal, named)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Gt(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_le_mixed_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal equality whose then arm returns the local.
    ///
    /// One slot holds the local. The if is one equality of that slot and the
    /// pinned literal, in the source operand order, and one branch. The then
    /// arm returns that slot. The else arm returns the pinned integer. The
    /// comparison and the named return read the slot; neither folds the
    /// initialiser. The instruction count is the number of statements built
    /// here, and the local count is the slot allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_eq_name_then(
        mut self,
        witness: &super::plan::terminal_eq_name_then::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$eqthen.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local.clone())
        } else {
            (local.clone(), compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Eq(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: local,
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_eq_name_then_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-or-equal whose then arm returns the local.
    ///
    /// One slot holds the local. The if is one less-or-equal of that slot and
    /// the pinned literal, in the source operand order, and one branch. The
    /// then arm returns that slot. The else arm returns the pinned integer.
    /// Existing IR has no less-or-equal node, so the comparison is
    /// `Not(Gt(left, right))` with the operands left in source order. That is
    /// the same node form the less-or-equal literal seal uses; this function
    /// does not call that emitter, and that emitter still returns a literal
    /// from each arm. The comparison and the named return read the slot;
    /// neither folds the initialiser. The instruction count is the number of
    /// statements built here, and the local count is the slot allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_le_name_then(
        mut self,
        witness: &super::plan::terminal_le_name_then::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$lethen.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local.clone())
        } else {
            (local.clone(), compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Gt(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: local,
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_le_name_then_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal not-equal whose then arm returns the local.
    ///
    /// One slot holds the local. The if is one not-equal of that slot and the
    /// pinned literal, in the source operand order, and one branch. The then
    /// arm returns that slot. The else arm returns the pinned integer.
    /// Existing IR has no not-equal node, so the comparison is
    /// `Not(Eq(left, right))` with the operands left in source order. That is
    /// the same node form the not-equal literal seal uses; this function does
    /// not call that emitter, and that emitter still returns a literal from
    /// each arm. The equality name-then emitter returns the slot from the then
    /// arm but does not negate; this function does not call it. The comparison
    /// and the named return read the slot; neither folds the initialiser. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slot allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_ne_name_then(
        mut self,
        witness: &super::plan::terminal_ne_name_then::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$nethen.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local.clone())
        } else {
            (local.clone(), compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Eq(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: local,
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.else_value)),
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_ne_name_then_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than whose sole arm returns a literal.
    ///
    /// One slot holds the local. The if is one less-than of that slot and the
    /// pinned literal, in the source operand order, and one branch. The then
    /// arm returns the pinned integer. The else arm is empty, so the false
    /// path is the branch to the end of the chunk: nothing is built after the
    /// if. The comparison reads the slot; it does not fold the initialiser.
    /// The instruction count is the number of statements built here, and the
    /// local count is the slot allocated here. Both are checked against the
    /// pinned budget before `finish` checks them again. The checker also
    /// requires the empty else, so the other path reaches that chunk end.
    fn emit_terminal_guard_return(
        mut self,
        witness: &super::plan::terminal_guard_return::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$guard.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let local = Expr::Var(slot);
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let (left, right) = if witness.literal_on_left {
            (compared, local)
        } else {
            (local, compared)
        };
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: Expr::Float(f64::from_bits(witness.then_value)),
                line: lines[2],
            }],
            else_branch: vec![],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions = terminal_guard_return_instructions(
            &stmts,
            allocated,
            slot,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-or-equal whose arms return the locals.
    ///
    /// Two slots hold the locals, in declaration order. The if is one
    /// less-or-equal of those slots, in the source operand order, and one
    /// branch. Each arm is a scalar return of the named slot. Existing IR has
    /// no less-or-equal node, so the comparison is `Not(Gt(left, right))` with
    /// the operands left in source order. That is the same node form the
    /// less-or-equal literal seal uses; this function does not call that
    /// emitter, and that emitter still compares one local against a literal.
    /// The comparison and the arms read the slots; they do not fold the
    /// initialisers. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_two_name_le(
        mut self,
        witness: &super::plan::terminal_two_name_le::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$lepair.first")?;
        let second = slot("$lepair.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let (left, right) = if witness.first_on_left {
            (Expr::Var(first), Expr::Var(second))
        } else {
            (Expr::Var(second), Expr::Var(first))
        };
        let returned = |returns_first| Expr::Var(if returns_first { first } else { second });
        let branch = Stmt::IfElse {
            condition: Expr::Not(Box::new(Expr::Gt(Box::new(left), Box::new(right)))),
            then_branch: vec![Stmt::Expr {
                expr: returned(witness.then_returns_first),
                line: lines[3],
            }],
            else_branch: vec![Stmt::Expr {
                expr: returned(witness.else_returns_first),
                line: lines[4],
            }],
            line: lines[2],
        };
        let stmts = vec![
            bind(
                first,
                float.clone(),
                literal(witness.initialisers[0]),
                lines[0],
            ),
            bind(second, float, literal(witness.initialisers[1]), lines[1]),
            branch,
        ];
        let instructions = terminal_two_name_le_instructions(
            &stmts,
            allocated,
            first,
            second,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed terminal less-than whose arms mix one local and one literal.
    ///
    /// One slot holds the local. The if is one less-than comparison of that
    /// slot and the pinned literal, in the source operand order, and one
    /// branch. One arm returns that slot. The other returns the pinned
    /// literal. The comparison and the named return read the slot; neither
    /// folds the initialiser. The instruction count is the number of
    /// statements built here, and the local count is the slot allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_mixed_arms(
        mut self,
        witness: &super::plan::terminal_mixed_arms::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$mixed.local")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let initialiser = Expr::Float(f64::from_bits(witness.initialiser));
        let compared = Expr::Float(f64::from_bits(witness.compared));
        let slot_read = || Expr::Var(slot);
        let (left, right) = if witness.literal_on_left {
            (compared, slot_read())
        } else {
            (slot_read(), compared)
        };
        let literal = Expr::Float(f64::from_bits(witness.arm_literal));
        let (then_expr, else_expr) = if witness.then_returns_local {
            (slot_read(), literal)
        } else {
            (literal, slot_read())
        };
        let branch = Stmt::IfElse {
            condition: Expr::Lt(Box::new(left), Box::new(right)),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line: lines[2],
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line: lines[3],
            }],
            line: lines[1],
        };
        let stmts = vec![
            bind(slot, Some(TypeSchema::Float), initialiser, lines[0]),
            branch,
        ];
        let instructions =
            terminal_mixed_arms_instructions(&stmts, allocated, slot, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed two-name numeric local.
    ///
    /// Two slots hold the literal initialisers. A third slot holds their sum.
    /// The add reads those two slots; it does not fold the literals. The
    /// chunk result is that sum slot. The instruction count is the number of
    /// statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish`
    /// checks them again.
    fn emit_two_name_local(
        mut self,
        witness: &super::plan::two_name_local::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$two.left")?;
        let second = slot("$two.right")?;
        let total = slot("$two.total")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let stmts = vec![
            bind(first, float.clone(), literal(witness.literals[0]), lines[0]),
            bind(
                second,
                float.clone(),
                literal(witness.literals[1]),
                lines[0],
            ),
            bind(
                total,
                float,
                Expr::Add(Box::new(Expr::Var(first)), Box::new(Expr::Var(second))),
                lines[1],
            ),
            Stmt::Expr {
                expr: Expr::Var(total),
                line: lines[2],
            },
        ];
        let instructions =
            two_name_local_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the exchange as four slots and no host call.
    ///
    /// `$swap.held.first` and `$swap.held.second` are the temporaries. Each is
    /// a `Let` of `Var` of one declared slot, and both of those lets are
    /// placed before either `Assign` that writes a declared slot. The first
    /// write-back therefore cannot collapse the value the second write-back
    /// still has to read. Both copies are ordinary local slots; no extra
    /// stack temporary is allocated. The compiler may store Null into a
    /// declared slot after that copy, once the slot's live range has ended.
    /// That clear is not the exchange: the write-backs load the held slots.
    fn emit_local_swap(
        mut self,
        witness: &super::plan::local_swap::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let first = slot("$swap.first")?;
        let second = slot("$swap.second")?;
        let held_first = slot("$swap.held.first")?;
        let held_second = slot("$swap.held.second")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let literal = |bits| Expr::Float(f64::from_bits(bits));
        let stmts = [
            bind(first, float.clone(), literal(witness.literals[0]), lines[0]),
            bind(
                second,
                float.clone(),
                literal(witness.literals[1]),
                lines[1],
            ),
            // Both declared slots are copied into the held slots before either
            // write-back. Those two lets are what keeps the exchange from
            // collapsing into `a = b; b = a`.
            bind(held_first, float.clone(), Expr::Var(first), lines[2]),
            bind(held_second, float, Expr::Var(second), lines[2]),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: first,
                expr: Expr::Var(held_second),
                line: lines[2],
            },
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: second,
                expr: Expr::Var(held_first),
                line: lines[2],
            },
            Stmt::Expr {
                expr: Expr::Var(first),
                line: lines[3],
            },
        ];
        let instructions =
            local_swap_instructions(&stmts, allocated, witness, &self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of a local plus a literal.
    ///
    /// One slot holds each declared literal. A further slot, the return slot,
    /// holds the add of the returned local and the literal. The add reads that
    /// slot; it does not fold the literal into the initialiser. The chunk
    /// result loads the return slot. The instruction count is the number of
    /// statements built here, and the local count is the slots allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_return_local_add(
        mut self,
        witness: &super::plan::return_local_add::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let mut declared = Vec::with_capacity(witness.initialisers.len());
        for index in 0..witness.initialisers.len() {
            let name = if index == witness.returned {
                "$add.returned"
            } else {
                "$add.other"
            };
            declared.push(slot(name)?);
        }
        let result = slot("$add.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let mut stmts = Vec::with_capacity(witness.initialisers.len() + 2);
        for (index, bits) in witness.initialisers.iter().enumerate() {
            let line = lines
                .get(index)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local add is missing a declaration line",
                ))?;
            stmts.push(bind(
                declared[index],
                float.clone(),
                Expr::Float(f64::from_bits(*bits)),
                line,
            ));
        }
        let local = Expr::Var(*declared.get(witness.returned).ok_or(
            EmitError::TargetShapeMismatch("return local add has no returned slot"),
        )?);
        let literal = Expr::Float(f64::from_bits(witness.addend));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local add is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Add(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_add_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local minus another.
    ///
    /// One slot holds each declared literal. A further slot, the return slot,
    /// holds the subtraction of the two local slots. The subtraction reads
    /// those slots in source order; it does not fold the difference into
    /// either initialiser. The chunk result loads the return slot. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slots allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_return_local_sub(
        mut self,
        witness: &super::plan::return_local_sub::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2
            || witness.left == witness.right
            || witness.left >= witness.initialisers.len()
            || witness.right >= witness.initialisers.len()
        {
            return Err(EmitError::TargetShapeMismatch(
                "return local sub must subtract two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let mut declared = Vec::with_capacity(witness.initialisers.len());
        for index in 0..witness.initialisers.len() {
            let name = if index == witness.left {
                "$sub.left"
            } else {
                "$sub.right"
            };
            declared.push(slot(name)?);
        }
        let result = slot("$sub.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let mut stmts = Vec::with_capacity(witness.initialisers.len() + 2);
        for (index, bits) in witness.initialisers.iter().enumerate() {
            let line = lines
                .get(index)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local sub is missing a declaration line",
                ))?;
            stmts.push(bind(
                declared[index],
                float.clone(),
                Expr::Float(f64::from_bits(*bits)),
                line,
            ));
        }
        let left = Expr::Var(
            *declared
                .get(witness.left)
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local sub has no left slot",
                ))?,
        );
        let right = Expr::Var(*declared.get(witness.right).ok_or(
            EmitError::TargetShapeMismatch("return local sub has no right slot"),
        )?);
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local sub is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Sub(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_sub_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local times or divided by another.
    ///
    /// One slot holds each declared literal. A further slot, the return slot,
    /// holds the product of the two local slots. The product reads those slots
    /// in source order; it does not fold the result into either initialiser.
    /// The chunk result loads the return slot. The instruction count is the
    /// number of statements built here, and the local count is the slots
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_return_local_product(
        mut self,
        witness: &super::plan::return_local_product::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2
            || witness.left == witness.right
            || witness.left >= witness.initialisers.len()
            || witness.right >= witness.initialisers.len()
        {
            return Err(EmitError::TargetShapeMismatch(
                "return local product must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let mut declared = Vec::with_capacity(witness.initialisers.len());
        for index in 0..witness.initialisers.len() {
            let name = if index == witness.left {
                "$product.left"
            } else {
                "$product.right"
            };
            declared.push(slot(name)?);
        }
        let result = slot("$product.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let mut stmts = Vec::with_capacity(witness.initialisers.len() + 2);
        for (index, bits) in witness.initialisers.iter().enumerate() {
            let line = lines
                .get(index)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local product is missing a declaration line",
                ))?;
            stmts.push(bind(
                declared[index],
                float.clone(),
                Expr::Float(f64::from_bits(*bits)),
                line,
            ));
        }
        let left = Expr::Var(
            *declared
                .get(witness.left)
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local product has no left slot",
                ))?,
        );
        let right = Expr::Var(*declared.get(witness.right).ok_or(
            EmitError::TargetShapeMismatch("return local product has no right slot"),
        )?);
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local product is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            product_expr(witness.operator, left, right),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_product_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local plus another.
    ///
    /// One slot holds each declared literal. A further slot, the return slot,
    /// holds the sum of the two local slots. The add reads those slots in
    /// source order; it does not fold the sum into either initialiser. The
    /// chunk result loads the return slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_two_local_sum(
        mut self,
        witness: &super::plan::return_two_local_sum::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2
            || witness.left == witness.right
            || witness.left >= witness.initialisers.len()
            || witness.right >= witness.initialisers.len()
        {
            return Err(EmitError::TargetShapeMismatch(
                "return two local sum must add two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let mut declared = Vec::with_capacity(witness.initialisers.len());
        for index in 0..witness.initialisers.len() {
            let name = if index == witness.left {
                "$sum.left"
            } else {
                "$sum.right"
            };
            declared.push(slot(name)?);
        }
        let result = slot("$sum.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let mut stmts = Vec::with_capacity(witness.initialisers.len() + 2);
        for (index, bits) in witness.initialisers.iter().enumerate() {
            let line = lines
                .get(index)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return two local sum is missing a declaration line",
                ))?;
            stmts.push(bind(
                declared[index],
                float.clone(),
                Expr::Float(f64::from_bits(*bits)),
                line,
            ));
        }
        let left = Expr::Var(
            *declared
                .get(witness.left)
                .ok_or(EmitError::TargetShapeMismatch(
                    "return two local sum has no left slot",
                ))?,
        );
        let right = Expr::Var(*declared.get(witness.right).ok_or(
            EmitError::TargetShapeMismatch("return two local sum has no right slot"),
        )?);
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return two local sum is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Add(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_two_local_sum_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of a local minus a literal, or a literal minus a local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the subtraction of that slot and the literal in source order. The
    /// subtraction reads those operands; it does not fold the difference into
    /// the initialiser. The chunk result loads the return slot. The instruction
    /// count is the number of statements built here, and the local count is the
    /// slots allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_return_local_minus_literal(
        mut self,
        witness: &super::plan::return_local_minus_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$diff.local")?;
        let result = slot("$diff.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local minus literal is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local minus literal is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Sub(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions = return_local_minus_literal_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of a local times a literal, or a literal times a local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the product of that slot and the literal in source order. The
    /// product reads those operands; it does not fold the product into the
    /// initialiser. The chunk result loads the return slot. The instruction
    /// count is the number of statements built here, and the local count is the
    /// slots allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_return_local_times_literal(
        mut self,
        witness: &super::plan::return_local_times_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$times.local")?;
        let result = slot("$times.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local times literal is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local times literal is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Mul(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions = return_local_times_literal_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of a local divided by a literal, or a literal divided by a local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the quotient of that slot and the literal in source order. The
    /// quotient reads those operands; it does not fold the quotient into the
    /// initialiser. The chunk result loads the return slot. The instruction
    /// count is the number of statements built here, and the local count is the
    /// slots allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_return_local_div_literal(
        mut self,
        witness: &super::plan::return_local_div_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$div.local")?;
        let result = slot("$div.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local div literal is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local div literal is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Div(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_div_literal_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of a local modulo a literal, or a literal modulo a local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the remainder of that slot and the literal in source order. The
    /// remainder reads those operands; it does not fold the remainder into the
    /// initialiser. The chunk result loads the return slot. The instruction
    /// count is the number of statements built here, and the local count is the
    /// slots allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_return_local_mod_literal(
        mut self,
        witness: &super::plan::return_local_mod_literal::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$mod.local")?;
        let result = slot("$mod.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local mod literal is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local mod literal is missing the return line",
        ))?;
        stmts.push(bind(
            result,
            float,
            Expr::Mod(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_mod_literal_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local added to itself.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the sum of two loads of that same slot. The add reads the slot
    /// twice; it does not fold the sum into the initialiser and does not
    /// reuse one load for both operands. The chunk result loads the return
    /// slot. The instruction count is the number of statements built here, and
    /// the local count is the slots allocated here. Both are checked against
    /// the pinned budget before `finish` checks them again.
    fn emit_return_local_self_sum(
        mut self,
        witness: &super::plan::return_local_self_sum::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$self.local")?;
        let result = slot("$self.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local self sum is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local self sum is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice.
        stmts.push(bind(
            result,
            float,
            Expr::Add(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_self_sum_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local subtracted from itself.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the difference of two loads of that same slot. The subtraction
    /// reads the slot twice, first load minus second; it does not fold the
    /// difference into zero and does not reuse one load for both operands. The
    /// chunk result loads the return slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_local_self_diff(
        mut self,
        witness: &super::plan::return_local_self_diff::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$selfdiff.local")?;
        let result = slot("$selfdiff.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local self diff is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local self diff is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice. Source order is first
        // load minus second load.
        stmts.push(bind(
            result,
            float,
            Expr::Sub(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_self_diff_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local multiplied by itself.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the product of two loads of that same slot. The multiply reads
    /// the slot twice; it does not fold the product into the initialiser and
    /// does not reuse one load for both operands. The chunk result loads the
    /// return slot. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_return_local_self_product(
        mut self,
        witness: &super::plan::return_local_self_product::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$selfprod.local")?;
        let result = slot("$selfprod.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local self product is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local self product is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice.
        stmts.push(bind(
            result,
            float,
            Expr::Mul(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_local_self_product_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local divided by itself.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the quotient of two loads of that same slot. The divide reads
    /// the slot twice, first load divided by the second; it does not fold the
    /// quotient into one and does not reuse one load for both operands. The
    /// chunk result loads the return slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_local_self_quotient(
        mut self,
        witness: &super::plan::return_local_self_quotient::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$selfquot.local")?;
        let result = slot("$selfquot.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local self quotient is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local self quotient is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice. The first load is the
        // dividend and the second is the divisor.
        stmts.push(bind(
            result,
            float,
            Expr::Div(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions = return_local_self_quotient_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local modulo itself.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds the remainder of two loads of that same slot. The modulo reads
    /// the slot twice, first load modulo the second; it does not fold the
    /// remainder into zero and does not reuse one load for both operands. The
    /// chunk result loads the return slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_local_self_remainder(
        mut self,
        witness: &super::plan::return_local_self_remainder::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$selfrem.local")?;
        let result = slot("$selfrem.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local self remainder is missing the declaration line",
            ))?;
        let mut stmts = vec![bind(
            declared,
            float.clone(),
            Expr::Float(f64::from_bits(witness.initialiser)),
            declaration_line,
        )];
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return local self remainder is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice. The first load is the
        // dividend and the second is the divisor.
        stmts.push(bind(
            result,
            float,
            Expr::Mod(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions = return_local_self_remainder_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed self-addition, storing the result into the declared slot.
    fn emit_terminal_local_self_add_assign(
        mut self,
        witness: &super::plan::terminal_local_self_add_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let slot = self
                .builder
                .alloc_local_named("$selfadd.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local self add assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Add(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_add_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit one local-plus-integer addition in source order, storing back to
    /// the local slot and making the terminal result read that slot.
    fn emit_terminal_local_add_assign(
        mut self,
        witness: &super::plan::terminal_local_add_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let slot = self
                .builder
                .alloc_local_named("$add.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local add assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Add(
                    Box::new(Expr::Var(declared)),
                    Box::new(Expr::Float(f64::from_bits(witness.literal))),
                ),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_add_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the ordered sum of two locals, storing back into the left slot.
    fn emit_terminal_two_local_add_assign(
        mut self,
        witness: &super::plan::terminal_two_local_add_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local add assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let left = slot("$twoadd.left")?;
        let right = slot("$twoadd.right")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [left_line, right_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local add assign must have two declarations, an assignment and a return",
            ));
        };
        let left_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local add assign has no left literal",
                ))?;
        let right_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local add assign has no right literal",
                ))?;
        let float = Some(TypeSchema::Float);
        let stmts = [
            bind(
                left,
                float.clone(),
                Expr::Float(f64::from_bits(left_bits)),
                *left_line,
            ),
            bind(
                right,
                float,
                Expr::Float(f64::from_bits(right_bits)),
                *right_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: left,
                expr: Expr::Add(Box::new(Expr::Var(left)), Box::new(Expr::Var(right))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(left),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_add_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed square of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot
    /// twice, multiplies the two loads, and stores the product back into the
    /// same slot. It does not fold the product into the initialiser and does
    /// not allocate a second slot. The chunk result loads that same slot. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slot allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_local_self_mul_assign(
        mut self,
        witness: &super::plan::terminal_local_self_mul_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$selfmul.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local self mul assign must have a declaration, an assignment and a return",
            ));
        };
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice.
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Mul(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_mul_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed subtraction of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot
    /// twice, subtracts the two loads in source order, and stores the difference back into the
    /// same slot. It does not fold the difference into the initialiser and does
    /// not allocate a second slot. The chunk result loads that same slot. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slot allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_local_self_sub_assign(
        mut self,
        witness: &super::plan::terminal_local_self_sub_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$selfsub.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local self sub assign must have a declaration, an assignment and a return",
            ));
        };
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice.
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Sub(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_sub_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed self-quotient of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot
    /// twice, divides the first load by the second, and stores the quotient
    /// back into the same slot. It does not fold the quotient into one and
    /// does not allocate a second slot. The chunk result loads that same slot.
    /// The instruction count is the number of statements built here, and the
    /// local count is the slot allocated here. Both are checked against the
    /// pinned budget before `finish` checks them again.
    fn emit_terminal_local_self_div_assign(
        mut self,
        witness: &super::plan::terminal_local_self_div_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$selfdiv.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local self div assign must have a declaration, an assignment and a return",
            ));
        };
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice. The first load is the
        // dividend and the second is the divisor.
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Div(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_div_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed self-remainder of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot
    /// twice, applies modulo of the first load over the second, and stores the
    /// remainder back into the same slot. It does not fold the remainder into
    /// zero and does not allocate a second slot. The chunk result loads that
    /// same slot. The instruction count is the number of statements built here,
    /// and the local count is the slot allocated here. Both are checked against
    /// the pinned budget before `finish` checks them again.
    fn emit_terminal_local_self_rem_assign(
        mut self,
        witness: &super::plan::terminal_local_self_rem_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$selfremassign.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local self rem assign must have a declaration, an assignment and a return",
            ));
        };
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node, so the same slot is loaded twice. The first load is the
        // dividend and the second is the divisor.
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Mod(Box::new(Expr::Var(declared)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_rem_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed remainder of a local over a literal, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot and
    /// then the literal, applies modulo of the first load over the second, and
    /// stores the remainder back into the same slot. It does not fold the
    /// remainder into the initialiser and does not allocate a second slot. The
    /// chunk result loads that same slot. The instruction count is the number
    /// of statements built here, and the local count is the slot allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_terminal_local_mod_assign(
        mut self,
        witness: &super::plan::terminal_local_mod_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$modassign.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local mod assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Mod(
                    Box::new(Expr::Var(declared)),
                    Box::new(Expr::Float(f64::from_bits(witness.literal))),
                ),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_mod_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed quotient of a local over a literal, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot and
    /// then the literal, divides the first load by the second, and stores the
    /// quotient back into the same slot. It does not fold the quotient into
    /// the initialiser and does not allocate a second slot. The chunk result
    /// loads that same slot. The instruction count is the number of statements
    /// built here, and the local count is the slot allocated here. Both are
    /// checked against the pinned budget before `finish` checks them again.
    fn emit_terminal_local_div_assign(
        mut self,
        witness: &super::plan::terminal_local_div_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$divassign.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local div assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Div(
                    Box::new(Expr::Var(declared)),
                    Box::new(Expr::Float(f64::from_bits(witness.literal))),
                ),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_div_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one local modulo another.
    ///
    /// One slot holds each declared literal. A further slot, the return slot,
    /// holds the remainder of the two local slots. The modulo reads those slots
    /// in source order, first load modulo the second; it does not fold the
    /// remainder into either initialiser. The chunk result loads the return
    /// slot. The instruction count is the number of statements built here, and
    /// the local count is the slots allocated here. Both are checked against
    /// the pinned budget before `finish` checks them again.
    fn emit_return_two_local_mod(
        mut self,
        witness: &super::plan::return_two_local_mod::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2
            || witness.left == witness.right
            || witness.left >= witness.initialisers.len()
            || witness.right >= witness.initialisers.len()
        {
            return Err(EmitError::TargetShapeMismatch(
                "return two local mod must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let mut declared = Vec::with_capacity(witness.initialisers.len());
        for index in 0..witness.initialisers.len() {
            let name = if index == witness.left {
                "$twomod.left"
            } else {
                "$twomod.right"
            };
            declared.push(slot(name)?);
        }
        let result = slot("$twomod.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let mut stmts = Vec::with_capacity(witness.initialisers.len() + 2);
        for (index, bits) in witness.initialisers.iter().enumerate() {
            let line = lines
                .get(index)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return two local mod is missing a declaration line",
                ))?;
            stmts.push(bind(
                declared[index],
                float.clone(),
                Expr::Float(f64::from_bits(*bits)),
                line,
            ));
        }
        let left = Expr::Var(
            *declared
                .get(witness.left)
                .ok_or(EmitError::TargetShapeMismatch(
                    "return two local mod has no left slot",
                ))?,
        );
        let right = Expr::Var(*declared.get(witness.right).ok_or(
            EmitError::TargetShapeMismatch("return two local mod has no right slot"),
        )?);
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return two local mod is missing the return line",
        ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the dividend and the second is the divisor.
        stmts.push(bind(
            result,
            float,
            Expr::Mod(Box::new(left), Box::new(right)),
            return_line,
        ));
        stmts.push(Stmt::Expr {
            expr: Expr::Var(result),
            line: return_line,
        });
        let instructions =
            return_two_local_mod_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed remainder of one local over another, stored back into the dividend.
    ///
    /// One slot holds each declared literal. The assignment loads the dividend
    /// slot and then the divisor slot, applies modulo of the first load over
    /// the second, and stores the remainder back into the dividend slot. It
    /// does not fold the remainder and does not allocate a third slot. The
    /// chunk result loads that same dividend slot. The instruction count is
    /// the number of statements built here, and the local count is the slots
    /// allocated here. Both are checked against the pinned budget before
    /// `finish` checks them again.
    fn emit_terminal_two_local_mod_assign(
        mut self,
        witness: &super::plan::terminal_two_local_mod_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local mod assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let dividend = slot("$twomodassign.dividend")?;
        let divisor = slot("$twomodassign.divisor")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [dividend_line, divisor_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local mod assign must have two declarations, an assignment and a return",
            ));
        };
        let dividend_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local mod assign has no dividend literal",
                ))?;
        let divisor_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local mod assign has no divisor literal",
                ))?;
        let float = Some(TypeSchema::Float);
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the dividend and the second is the divisor.
        let stmts = [
            bind(
                dividend,
                float.clone(),
                Expr::Float(f64::from_bits(dividend_bits)),
                *dividend_line,
            ),
            bind(
                divisor,
                float,
                Expr::Float(f64::from_bits(divisor_bits)),
                *divisor_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: dividend,
                expr: Expr::Mod(Box::new(Expr::Var(dividend)), Box::new(Expr::Var(divisor))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(dividend),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_mod_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed quotient of one local by another, stored back into the dividend.
    ///
    /// One slot holds each declared literal. The assignment loads the dividend
    /// slot and then the divisor slot, divides the first load by the second,
    /// and stores the quotient back into the dividend slot. It does not fold
    /// the quotient and does not allocate a third slot. The chunk result loads
    /// that same dividend slot. The instruction count is the number of
    /// statements built here, and the local count is the slots allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_two_local_div_assign(
        mut self,
        witness: &super::plan::terminal_two_local_div_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local div assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let dividend = slot("$twodivassign.dividend")?;
        let divisor = slot("$twodivassign.divisor")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [dividend_line, divisor_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local div assign must have two declarations, an assignment and a return",
            ));
        };
        let dividend_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local div assign has no dividend literal",
                ))?;
        let divisor_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local div assign has no divisor literal",
                ))?;
        let float = Some(TypeSchema::Float);
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the dividend and the second is the divisor.
        let stmts = [
            bind(
                dividend,
                float.clone(),
                Expr::Float(f64::from_bits(dividend_bits)),
                *dividend_line,
            ),
            bind(
                divisor,
                float,
                Expr::Float(f64::from_bits(divisor_bits)),
                *divisor_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: dividend,
                expr: Expr::Div(Box::new(Expr::Var(dividend)), Box::new(Expr::Var(divisor))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(dividend),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_div_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed product of one local and another, stored back into the left slot.
    ///
    /// One slot holds each declared literal. The assignment loads the left
    /// slot and then the right slot, multiplies the first load by the second,
    /// and stores the product back into the left slot. It does not fold the
    /// product and does not allocate a third slot. The chunk result loads that
    /// same left slot. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_two_local_mul_assign(
        mut self,
        witness: &super::plan::terminal_two_local_mul_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local mul assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let left = slot("$twomulassign.left")?;
        let right = slot("$twomulassign.right")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [left_line, right_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local mul assign must have two declarations, an assignment and a return",
            ));
        };
        let left_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local mul assign has no left literal",
                ))?;
        let right_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local mul assign has no right literal",
                ))?;
        let float = Some(TypeSchema::Float);
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the left operand and the second is the
        // right operand.
        let stmts = [
            bind(
                left,
                float.clone(),
                Expr::Float(f64::from_bits(left_bits)),
                *left_line,
            ),
            bind(
                right,
                float,
                Expr::Float(f64::from_bits(right_bits)),
                *right_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: left,
                expr: Expr::Mul(Box::new(Expr::Var(left)), Box::new(Expr::Var(right))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(left),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_mul_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed difference of one local and another, stored back into the left slot.
    ///
    /// One slot holds each declared literal. The assignment loads the left
    /// slot and then the right slot, subtracts the second load from the first,
    /// and stores the difference back into the left slot. It does not fold the
    /// difference and does not allocate a third slot. The chunk result loads that
    /// same left slot. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_two_local_sub_assign(
        mut self,
        witness: &super::plan::terminal_two_local_sub_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local sub assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let left = slot("$twosubassign.left")?;
        let right = slot("$twosubassign.right")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [left_line, right_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local sub assign must have two declarations, an assignment and a return",
            ));
        };
        let left_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local sub assign has no left literal",
                ))?;
        let right_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local sub assign has no right literal",
                ))?;
        let float = Some(TypeSchema::Float);
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the left operand and the second is the
        // right operand.
        let stmts = [
            bind(
                left,
                float.clone(),
                Expr::Float(f64::from_bits(left_bits)),
                *left_line,
            ),
            bind(
                right,
                float,
                Expr::Float(f64::from_bits(right_bits)),
                *right_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: left,
                expr: Expr::Sub(Box::new(Expr::Var(left)), Box::new(Expr::Var(right))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(left),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_sub_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed assignment of one comparison of two numeric locals.
    ///
    /// The left slot is declared without a schema. Core re-infers a slot with
    /// no declared schema from the stored value, so the boolean comparison can
    /// overwrite the initial float. A float schema would reject that store.
    /// The comparison is not folded into `1` or `0`. `<=` is `Not(Gt(left,
    /// right))`, `~=` is `Not(Eq(left, right))`, and `>=` is `Not(Lt(left,
    /// right))`, all in source order. IR has no `Le`, `Ne` or `Ge`. The
    /// instruction count is the number of statements built here, and the local
    /// count is the slots allocated here. Both are checked against the pinned
    /// budget before `finish` checks them again.
    fn emit_terminal_two_local_cmp_assign(
        mut self,
        witness: &super::plan::terminal_two_local_cmp_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.initialisers.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local cmp assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let left = slot("$twocmpassign.left")?;
        let right = slot("$twocmpassign.right")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [left_line, right_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local cmp assign must have two declarations, an assignment and a return",
            ));
        };
        let left_bits =
            witness
                .initialisers
                .first()
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local cmp assign has no left literal",
                ))?;
        let right_bits =
            witness
                .initialisers
                .get(1)
                .copied()
                .ok_or(EmitError::TargetShapeMismatch(
                    "terminal two local cmp assign has no right literal",
                ))?;
        // Two `Var` nodes, not one shared load. The lowering emits one Ldloc
        // per node. The first load is the left operand and the second is the
        // right operand. The left slot has no declared schema so the boolean
        // store is not rejected as a float-schema mismatch, and it is not
        // folded into 1.
        let stmts = [
            bind(
                left,
                None,
                Expr::Float(f64::from_bits(left_bits)),
                *left_line,
            ),
            bind(
                right,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(right_bits)),
                *right_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: left,
                expr: compare_expr(witness.op, Expr::Var(left), Expr::Var(right)),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(left),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_cmp_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one parenthesised numeric local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds one load of that slot. `Expr::MoveVar` lowers to `Ldloc` plus a
    /// `DetachLocal` call, so it is not a move of a number; the copy is
    /// `Expr::Var`. The parentheses are not a call, and the loaded value is
    /// not folded into the initialiser. The chunk result loads the return
    /// slot, which is not the local slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_parenthesised_self(
        mut self,
        witness: &super::plan::return_parenthesised_self::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$paren.local")?;
        let result = slot("$paren.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return parenthesised self is missing the declaration line",
            ))?;
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return parenthesised self is missing the return line",
        ))?;
        let stmts = [
            bind(
                declared,
                float.clone(),
                Expr::Float(f64::from_bits(witness.initialiser)),
                declaration_line,
            ),
            bind(result, float, Expr::Var(declared), return_line),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: return_line,
            },
        ];
        let instructions =
            return_parenthesised_self_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one doubly parenthesised numeric local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds one load of that slot. `Expr::MoveVar` lowers to `Ldloc` plus a
    /// `DetachLocal` call, so it is not a move of a number; the copy is
    /// `Expr::Var`. The parentheses are not a call, and the loaded value is
    /// not folded into the initialiser. The chunk result loads the return
    /// slot, which is not the local slot. The instruction count is the number
    /// of statements built here, and the local count is the slots allocated
    /// here. Both are checked against the pinned budget before `finish` checks
    /// them again.
    fn emit_return_double_parenthesised_self(
        mut self,
        witness: &super::plan::return_double_parenthesised_self::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$dblparen.local")?;
        let result = slot("$dblparen.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return double parenthesised self is missing the declaration line",
            ))?;
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return double parenthesised self is missing the return line",
        ))?;
        let stmts = [
            bind(
                declared,
                float.clone(),
                Expr::Float(f64::from_bits(witness.initialiser)),
                declaration_line,
            ),
            bind(result, float, Expr::Var(declared), return_line),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: return_line,
            },
        ];
        let instructions = return_double_parenthesised_self_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one negated parenthesised numeric local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds `0.0` minus one load of that slot. The sealed strict emitter has
    /// no negate path, so it subtracts from `0.0` instead of emitting `Neg`.
    /// The unary minus is this subtract: first operand `0.0`, second the
    /// loaded slot. It does not fold the difference into the negation of the
    /// initialiser. The chunk result loads the return slot, which is not the
    /// local slot. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_return_negated_parenthesised_local(
        mut self,
        witness: &super::plan::return_negated_parenthesised_local::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$negparen.local")?;
        let result = slot("$negparen.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return negated parenthesised local is missing the declaration line",
            ))?;
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return negated parenthesised local is missing the return line",
        ))?;
        let stmts = [
            bind(
                declared,
                float.clone(),
                Expr::Float(f64::from_bits(witness.initialiser)),
                declaration_line,
            ),
            bind(
                result,
                float,
                Expr::Sub(Box::new(Expr::Float(0.0)), Box::new(Expr::Var(declared))),
                return_line,
            ),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: return_line,
            },
        ];
        let instructions = return_negated_parenthesised_local_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed negation of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment subtracts one load
    /// of that slot from `0.0` and stores the difference back into the same
    /// slot. The sealed strict emitter has no negate path, so the unary minus
    /// is this subtract: first operand `0.0`, second the loaded slot. It does
    /// not fold the difference and does not allocate a second slot. The chunk
    /// result loads that same slot. The instruction count is the number of
    /// statements built here, and the local count is the slot allocated here.
    /// Both are checked against the pinned budget before `finish` checks them
    /// again.
    fn emit_terminal_local_neg_assign(
        mut self,
        witness: &super::plan::terminal_local_neg_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$negassign.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local neg assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Sub(Box::new(Expr::Float(0.0)), Box::new(Expr::Var(declared))),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_neg_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed parenthesised copy of a local, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment loads that slot once
    /// and stores the load back into the same slot. `Expr::MoveVar` lowers to
    /// `Ldloc` plus a `DetachLocal` call, so it is not a move of a number; the
    /// copy is `Expr::Var`. The parentheses are not a call. It does not fold
    /// the load and does not allocate a second slot. The chunk result loads
    /// that same slot. The instruction count is the number of statements built
    /// here, and the local count is the slot allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_terminal_local_paren_assign(
        mut self,
        witness: &super::plan::terminal_local_paren_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$parenassign.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local paren assign must have a declaration, an assignment and a return",
            ));
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Var(declared),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_paren_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed return of one negated numeric local.
    ///
    /// One slot holds the declared literal. A further slot, the return slot,
    /// holds `0.0` minus one load of that slot. The sealed strict emitter has no
    /// negate path, so it subtracts from `0.0` instead of emitting `Neg`.
    /// The unary minus is this subtract: first operand `0.0`, second the
    /// loaded slot. It does not fold the difference into the negation of the
    /// initialiser. The chunk result loads the return slot, which is not the
    /// local slot. The instruction count is the number of statements built
    /// here, and the local count is the slots allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    fn emit_return_negated_local(
        mut self,
        witness: &super::plan::return_negated_local::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let declared = slot("$neg.local")?;
        let result = slot("$neg.return")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let float = Some(TypeSchema::Float);
        let declaration_line = lines
            .first()
            .copied()
            .ok_or(EmitError::TargetShapeMismatch(
                "return negated local is missing the declaration line",
            ))?;
        let return_line = lines.last().copied().ok_or(EmitError::TargetShapeMismatch(
            "return negated local is missing the return line",
        ))?;
        let stmts = [
            bind(
                declared,
                float.clone(),
                Expr::Float(f64::from_bits(witness.initialiser)),
                declaration_line,
            ),
            bind(
                result,
                float,
                Expr::Sub(Box::new(Expr::Float(0.0)), Box::new(Expr::Var(declared))),
                return_line,
            ),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: return_line,
            },
        ];
        let instructions =
            return_negated_local_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit the sealed multiply of a local by a literal, stored back into that slot.
    ///
    /// One slot holds the declared literal. The assignment reads that slot and
    /// the literal in source order, multiplies them, and stores the product
    /// back into the same slot. It does not fold the product into the
    /// initialiser and does not allocate a second slot. The chunk result loads
    /// that same slot. The instruction count is the number of statements built
    /// here, and the local count is the slot allocated here. Both are checked
    /// against the pinned budget before `finish` checks them again.
    /// Emit one self-concatenation stored back into the declared string slot.
    ///
    /// Two `Var` nodes, not one shared load. The lowering emits one `Ldloc`
    /// per node. The call is the only host call. The result is stored back
    /// into the declared slot, and the last statement reads that slot. Neither
    /// is folded into the initialiser.
    fn emit_terminal_local_self_concat_assign(
        mut self,
        witness: &super::plan::terminal_local_self_concat_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$selfconcat.slot")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declare_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal self concat assign must have a declaration, an assignment and a return",
            ));
        };
        let concat = self.call(0)?;
        let stmts = [
            bind(
                slot,
                Some(TypeSchema::String),
                Expr::String(witness.text.clone()),
                *declare_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: slot,
                expr: self.call_expr(concat, vec![Expr::Var(slot), Expr::Var(slot)], None)?,
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(slot),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_self_concat_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit one concatenation of the declared slot and a literal, stored back
    /// into that slot. The literal is the right operand, not a folded result.
    fn emit_terminal_local_concat_assign(
        mut self,
        witness: &super::plan::terminal_local_concat_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let slot = self
            .builder
            .alloc_local_named("$litconcat.slot")
            .map_err(|error| EmitError::Builder(error.message))?;
        allocated = allocated.saturating_add(1);
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declare_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal literal concat assign must have a declaration, an assignment and a return",
            ));
        };
        let concat = self.call(0)?;
        let stmts = [
            bind(
                slot,
                Some(TypeSchema::String),
                Expr::String(witness.left.clone()),
                *declare_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: slot,
                expr: self.call_expr(
                    concat,
                    vec![Expr::Var(slot), Expr::String(witness.right.clone())],
                    None,
                )?,
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(slot),
                line: *return_line,
            },
        ];
        let instructions = terminal_local_concat_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Emit one concatenation of the left slot and the right slot, stored back
    /// into the left slot. The loads stay in source order. The result is not
    /// folded, and the last statement reads the left slot.
    fn emit_terminal_two_local_concat_assign(
        mut self,
        witness: &super::plan::terminal_two_local_concat_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        if witness.texts.len() != 2 {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local concat assign must combine two distinct declared slots",
            ));
        }
        let mut allocated = 0u32;
        let mut slot = |name: &str| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let left = slot("$twoconcat.left")?;
        let right = slot("$twoconcat.right")?;
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [left_line, right_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal two local concat assign must have two declarations, an assignment and a return",
            ));
        };
        let left_text = witness
            .texts
            .first()
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "terminal two local concat assign has no left literal",
            ))?;
        let right_text = witness
            .texts
            .get(1)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "terminal two local concat assign has no right literal",
            ))?;
        let concat = self.call(0)?;
        let string = Some(TypeSchema::String);
        let stmts = [
            bind(left, string.clone(), Expr::String(left_text), *left_line),
            bind(right, string, Expr::String(right_text), *right_line),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: left,
                expr: self.call_expr(concat, vec![Expr::Var(left), Expr::Var(right)], None)?,
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(left),
                line: *return_line,
            },
        ];
        let instructions = terminal_two_local_concat_assign_instructions(
            &stmts,
            allocated,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_terminal_local_mul_assign(
        mut self,
        witness: &super::plan::terminal_local_mul_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$mul.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local mul assign must have a declaration, an assignment and a return",
            ));
        };
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let (left, right) = if witness.literal_on_left {
            (literal, local)
        } else {
            (local, literal)
        };
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Mul(Box::new(left), Box::new(right)),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_mul_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_terminal_local_sub_assign(
        mut self,
        witness: &super::plan::terminal_local_sub_assign::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let declared = {
            let allocated_slot = self
                .builder
                .alloc_local_named("$sub.local")
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            allocated_slot
        };
        let lines = witness
            .lines
            .iter()
            .map(|span| self.line(*span))
            .collect::<Result<Vec<_>, _>>()?;
        let [declaration_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "terminal local sub assign must have a declaration, an assignment and a return",
            ));
        };
        let local = Expr::Var(declared);
        let literal = Expr::Float(f64::from_bits(witness.literal));
        let stmts = [
            bind(
                declared,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.initialiser)),
                *declaration_line,
            ),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: declared,
                expr: Expr::Sub(Box::new(local), Box::new(literal)),
                line: *assign_line,
            },
            Stmt::Expr {
                expr: Expr::Var(declared),
                line: *return_line,
            },
        ];
        let instructions =
            terminal_local_sub_assign_instructions(&stmts, allocated, witness, self.plan.budget())?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// The receiver name is copied once. Lookup and `self` both use that slot.
    /// The definition local is dropped before the call, so the callee is the
    /// field that was stored, not the closure that defined it.
    fn emit_method_call(
        mut self,
        witness: &super::plan::method_call::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let obj = local("$method.obj")?;
        let method = local("$method.fn")?;
        let self_slot = local("$method.self")?;
        let param = local("$method.param")?;
        let installed = local("$method.installed")?;
        let receiver = local("$method.receiver")?;
        let callee = local("$method.callee")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![
                TypeSchema::Array(Box::new(TypeSchema::Unknown)),
                TypeSchema::Float,
            ],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let field = || Expr::String(witness.field.clone());
        let method_name = || Expr::String(witness.method.clone());
        let init = Expr::Float(f64::from_bits(witness.init));
        let argument = Expr::Float(f64::from_bits(witness.argument));
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let body = Expr::Add(
            Box::new(host(3, vec![v(self_slot), field()])?),
            Box::new(v(param)),
        );
        let stmts = vec![
            bind(obj, Some(table()), host(0, vec![])?, lines[0]),
            Stmt::Assign {
                index: obj,
                expr: host(1, vec![v(obj), field(), init])?,
                line: lines[1],
                kind: AssignmentKind::Set,
            },
            bind(
                method,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![self_slot, param],
                    capture_copies: vec![],
                    body: Box::new(body),
                }),
                lines[2],
            ),
            bind(
                installed,
                Some(TypeSchema::Null),
                host(2, vec![v(obj), method_name(), v(method)])?,
                lines[2],
            ),
            Stmt::Drop {
                index: method,
                line: lines[2],
            },
            bind(receiver, Some(table()), v(obj), lines[4]),
            bind(
                callee,
                Some(callable()),
                host(4, vec![v(receiver), method_name()])?,
                lines[4],
            ),
            Stmt::Expr {
                expr: Expr::LocalCall(callee, vec![], vec![v(receiver), argument], None),
                line: lines[4],
            },
        ];
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_table_call(
        mut self,
        witness: &super::plan::table_call::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let obj = local("$call.obj")?;
        let mt = local("$call.mt")?;
        let method = local("$call.fn")?;
        let self_slot = local("$call.self")?;
        let param = local("$call.param")?;
        let callee = local("$call.callee")?;
        let discard = local("$call.discard")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![
                TypeSchema::Array(Box::new(TypeSchema::Unknown)),
                TypeSchema::Float,
            ],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let addend = Expr::Float(f64::from_bits(witness.addend));
        let argument = Expr::Float(f64::from_bits(witness.argument));
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let body = Expr::Add(Box::new(v(param)), Box::new(addend));
        let stmts = vec![
            bind(obj, Some(table()), host(0, vec![])?, lines[0]),
            bind(mt, Some(table()), host(1, vec![])?, lines[1]),
            bind(
                method,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![self_slot, param],
                    capture_copies: vec![],
                    body: Box::new(body),
                }),
                lines[2],
            ),
            bind(discard, None, host(2, vec![v(mt), v(method)])?, lines[2]),
            Stmt::Drop {
                index: method,
                line: lines[2],
            },
            Stmt::Assign {
                index: discard,
                expr: host(3, vec![v(obj), v(mt)])?,
                line: lines[3],
                kind: AssignmentKind::Set,
            },
            bind(callee, Some(callable()), host(4, vec![v(obj)])?, lines[4]),
            Stmt::Expr {
                expr: Expr::LocalCall(callee, vec![], vec![v(obj), argument], None),
                line: lines[4],
            },
        ];
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_index_fallback(
        mut self,
        witness: &super::plan::index_fallback::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let fallback = local("$index.fallback")?;
        let obj = local("$index.obj")?;
        let mt = local("$index.mt")?;
        let discard = local("$index.discard")?;
        let result = local("$index.result")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let v = Expr::Var;
        let stored = Expr::Float(f64::from_bits(witness.stored));
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let stmts = vec![
            bind(fallback, Some(table()), host(0, vec![])?, lines[0]),
            bind(
                discard,
                None,
                host(1, vec![v(fallback), Expr::String("n".into()), stored])?,
                lines[1],
            ),
            bind(obj, Some(table()), host(2, vec![])?, lines[2]),
            bind(mt, Some(table()), host(3, vec![])?, lines[3]),
            Stmt::Assign {
                index: discard,
                expr: host(4, vec![v(mt), Expr::String("__index".into()), v(fallback)])?,
                line: lines[4],
                kind: AssignmentKind::Set,
            },
            Stmt::Assign {
                index: discard,
                expr: host(5, vec![v(obj), v(mt)])?,
                line: lines[5],
                kind: AssignmentKind::Set,
            },
            bind(
                result,
                Some(TypeSchema::Float),
                host(6, vec![v(obj), Expr::String("n".into())])?,
                lines[6],
            ),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: lines[6],
            },
        ];
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_newindex_store(
        mut self,
        witness: &super::plan::newindex_store::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let obj = local("$newindex.obj")?;
        let store = local("$newindex.store")?;
        let mt = local("$newindex.mt")?;
        let discard = local("$newindex.discard")?;
        let result = local("$newindex.result")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let v = Expr::Var;
        let stored = Expr::Float(f64::from_bits(witness.stored));
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let stmts = vec![
            bind(obj, Some(table()), host(0, vec![])?, lines[0]),
            bind(store, Some(table()), host(1, vec![])?, lines[1]),
            bind(mt, Some(table()), host(2, vec![])?, lines[2]),
            bind(
                discard,
                None,
                host(3, vec![v(mt), Expr::String("__newindex".into()), v(store)])?,
                lines[3],
            ),
            Stmt::Assign {
                index: discard,
                expr: host(4, vec![v(obj), v(mt)])?,
                line: lines[4],
                kind: AssignmentKind::Set,
            },
            Stmt::Assign {
                index: discard,
                expr: host(5, vec![v(obj), Expr::String("n".into()), stored])?,
                line: lines[5],
                kind: AssignmentKind::Set,
            },
            bind(
                result,
                Some(TypeSchema::Float),
                host(6, vec![v(store), Expr::String("n".into())])?,
                lines[6],
            ),
            Stmt::Expr {
                expr: Expr::Var(result),
                line: lines[6],
            },
        ];
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_table_field_callable(
        mut self,
        witness: &super::plan::table_field_callable::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let receiver = local("$box")?;
        let captured = local("$v")?;
        let f = local("$f")?;
        let child_capture = local("$capture")?;
        let orphan = local("$orphan")?;
        let installed = local("$installed")?;
        let held = local("$held")?;
        let callee = local("$callee")?;
        let answer = local("$answer")?;
        let retired = local("$retired")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let key = || Expr::String("run".into());
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let clear = |index, line| Stmt::Drop { index, line };
        let stmts = vec![
            bind(receiver, Some(table()), host(0, vec![])?, l[0]),
            bind(captured, Some(table()), host(1, vec![])?, l[1]),
            assign(captured, host(2, vec![v(captured), n(1.0), n(42.0)])?, l[2]),
            bind(
                f,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![(captured, child_capture)],
                    body: Box::new(host(3, vec![v(child_capture), n(1.0)])?),
                }),
                l[3],
            ),
            bind(
                installed,
                Some(TypeSchema::Null),
                host(4, vec![v(receiver), key(), v(f), v(captured)])?,
                l[5],
            ),
            bind(orphan, Some(table()), host(5, vec![])?, l[7]),
            assign(
                orphan,
                host(6, vec![v(orphan), Expr::String("self".into()), v(orphan)])?,
                l[8],
            ),
            bind(
                held,
                Some(TypeSchema::Float),
                Expr::Block {
                    stmts: vec![clear(f, l[6]), clear(captured, l[6]), clear(orphan, l[9])],
                    expr: Box::new(host(7, vec![v(receiver)])?),
                },
                l[10],
            ),
            bind(
                callee,
                Some(callable()),
                host(8, vec![v(receiver), key()])?,
                l[11],
            ),
            bind(
                answer,
                Some(TypeSchema::Float),
                Expr::LocalCall(callee, vec![], vec![], None),
                l[11],
            ),
            clear(callee, l[11]),
            clear(receiver, l[12]),
            bind(retired, Some(TypeSchema::Float), host(9, vec![])?, l[13]),
            Stmt::Expr {
                expr: v(answer),
                line: l[13],
            },
        ];
        self.instructions += stmts.len() as u32 + 3;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_nested_table_field_chain(
        mut self,
        witness: &super::plan::nested_table_field_chain::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let receiver = local("$outer")?;
        let captured = local("$inner")?;
        let f = local("$f")?;
        let child_capture = local("$capture")?;
        let orphan = local("$orphan")?;
        let installed = local("$installed")?;
        let held = local("$held")?;
        let callee = local("$callee")?;
        let answer = local("$answer")?;
        let retired = local("$retired")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let outer_key = || Expr::String("inner".into());
        let inner_key = || Expr::String("run".into());
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let clear = |index, line| Stmt::Drop { index, line };
        let stmts = vec![
            bind(receiver, Some(table()), host(0, vec![])?, l[0]),
            bind(captured, Some(table()), host(1, vec![])?, l[1]),
            assign(captured, host(2, vec![v(captured), n(1.0), n(42.0)])?, l[2]),
            bind(
                f,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![(captured, child_capture)],
                    body: Box::new(host(3, vec![v(child_capture), n(1.0)])?),
                }),
                l[3],
            ),
            bind(
                installed,
                Some(TypeSchema::Null),
                host(
                    4,
                    vec![v(receiver), outer_key(), v(captured), inner_key(), v(f)],
                )?,
                l[6],
            ),
            bind(orphan, Some(table()), host(5, vec![])?, l[8]),
            assign(
                orphan,
                host(6, vec![v(orphan), Expr::String("self".into()), v(orphan)])?,
                l[9],
            ),
            bind(
                held,
                Some(TypeSchema::Float),
                Expr::Block {
                    stmts: vec![clear(f, l[7]), clear(captured, l[7]), clear(orphan, l[10])],
                    expr: Box::new(host(7, vec![v(receiver)])?),
                },
                l[11],
            ),
            bind(
                callee,
                Some(callable()),
                host(8, vec![v(receiver), outer_key(), inner_key()])?,
                l[12],
            ),
            bind(
                answer,
                Some(TypeSchema::Float),
                Expr::LocalCall(callee, vec![], vec![], None),
                l[12],
            ),
            clear(callee, l[12]),
            clear(receiver, l[13]),
            bind(retired, Some(TypeSchema::Float), host(9, vec![])?, l[14]),
            Stmt::Expr {
                expr: v(answer),
                line: l[15],
            },
        ];
        self.instructions += stmts.len() as u32 + 3;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_mutable_number_upvalue(
        mut self,
        witness: &super::plan::mutable_number_upvalue::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|e| EmitError::Builder(e.message))
        };
        let n = local("$n")?;
        let f = local("$f")?;
        let a = local("$a")?;
        let b = local("$b")?;
        let discard = local("$discard")?;
        let capture = local("$capture")?;
        let sample = local("$sample")?;
        let child_discard = local("$child_discard")?;
        let [
            init,
            function,
            write,
            _read,
            first,
            g1,
            second,
            clear,
            g2,
            result,
        ] = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .expect("ten sealed spans");
        let v = Expr::Var;
        let plus = |x, y| Expr::Add(Box::new(x), Box::new(y));
        let float = Some(TypeSchema::Float);
        let callable = TypeSchema::Callable {
            params: vec![],
            result: Box::new(TypeSchema::Float),
        };
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let child = Expr::Block {
            stmts: vec![
                bind(
                    sample,
                    float.clone(),
                    Expr::BorrowMut(Box::new(v(capture))),
                    write,
                ),
                bind(
                    child_discard,
                    Some(TypeSchema::Null),
                    host(0, vec![v(sample), plus(v(sample), Expr::Float(1.0))])?,
                    write,
                ),
            ],
            expr: Box::new(host(1, vec![v(capture)])?),
        };
        let closure = Expr::Closure(vm::compiler::ir::ClosureExpr {
            param_slots: vec![],
            capture_copies: vec![(n, capture)],
            body: Box::new(child),
        });
        let invoke = || Expr::LocalCall(f, vec![], vec![], None);
        let stmts = vec![
            bind(n, float.clone(), Expr::Float(1.0), init),
            bind(f, Some(callable), closure, function),
            bind(
                discard,
                Some(TypeSchema::Null),
                host(2, vec![v(f), Expr::MoveVar(n)])?,
                function,
            ),
            bind(a, float.clone(), invoke(), first),
            bind(discard, float.clone(), host(3, vec![v(f)])?, g1),
            bind(b, float.clone(), invoke(), second),
            Stmt::Drop {
                index: f,
                line: clear,
            },
            bind(discard, float, host(4, vec![])?, g2),
            Stmt::Expr {
                expr: plus(v(a), v(b)),
                line: result,
            },
        ];
        self.instructions += stmts.len() as u32 + 2;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_short_circuit(
        mut self,
        witness: &super::plan::short_circuit::Witness,
    ) -> Result<FrontendIr, EmitError> {
        use super::plan::short_circuit::Gate;
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        // Root slots first, then the child frame, so the allocated count
        // matches the sealed budget exactly.
        let observed = local("$observed")?;
        let bump = local("$bump")?;
        let gate = local("$gate")?;
        let init_discard = local("$init_discard")?;
        let call_discard = local("$call_discard")?;
        let capture = local("$capture")?;
        let child_discard = local("$child_discard")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let bump_schema = TypeSchema::Callable {
            params: vec![],
            result: Box::new(TypeSchema::Null),
        };
        let gate_schema = match witness.gate {
            Gate::FalseAnd | Gate::TrueOr => TypeSchema::Bool,
            Gate::ZeroAnd => TypeSchema::Float,
            Gate::NilOr => TypeSchema::Null,
        };
        let left = match witness.gate {
            Gate::FalseAnd => Expr::Bool(false),
            Gate::TrueOr => Expr::Bool(true),
            Gate::ZeroAnd => Expr::Float(0.0),
            Gate::NilOr => Expr::Null,
        };
        let v = Expr::Var;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let read = host(2, vec![v(capture), Expr::Float(1.0)])?;
        let written = Expr::Add(Box::new(read), Box::new(Expr::Float(1.0)));
        let write = host(3, vec![v(capture), Expr::Float(1.0), written])?;
        let body = Expr::Block {
            stmts: vec![bind(child_discard, None, write, l[3])],
            expr: Box::new(Expr::Null),
        };
        // The left literal is loaded once. Both comparisons read that slot,
        // so the test is not a bare bool and codegen cannot fold the branch.
        // The call lives in exactly one branch.
        let loaded = v(gate);
        let truthy = Expr::Not(Box::new(Expr::Or(
            Box::new(Expr::Eq(Box::new(loaded.clone()), Box::new(Expr::Null))),
            Box::new(Expr::Eq(Box::new(loaded), Box::new(Expr::Bool(false)))),
        )));
        let run = Stmt::Assign {
            kind: AssignmentKind::Set,
            index: call_discard,
            expr: Expr::LocalCall(bump, vec![], vec![], None),
            line: l[5],
        };
        let (then_branch, else_branch) = if witness.gate.runs_when_truthy() {
            (vec![run], vec![])
        } else {
            (vec![], vec![run])
        };
        let root = vec![
            bind(observed, Some(table), host(0, vec![])?, l[0]),
            bind(
                init_discard,
                None,
                host(1, vec![v(observed), Expr::Float(1.0), Expr::Float(0.0)])?,
                l[1],
            ),
            bind(
                bump,
                Some(bump_schema),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![(observed, capture)],
                    body: Box::new(body),
                }),
                l[2],
            ),
            bind(gate, Some(gate_schema), left, l[5]),
            bind(call_discard, Some(TypeSchema::Null), Expr::Null, l[5]),
            Stmt::IfElse {
                condition: truthy,
                then_branch,
                else_branch,
                line: l[5],
            },
            Stmt::Expr {
                expr: host(4, vec![v(observed), Expr::Float(1.0)])?,
                line: l[6],
            },
        ];
        // Root statements, the closure's increment, and the one taken call.
        self.instructions += root.len() as u32 + 2;
        self.stmts.extend(root);
        self.finish()
    }

    fn emit_dynamic_call(
        mut self,
        witness: &super::plan::dynamic_call::Witness,
    ) -> Result<FrontendIr, EmitError> {
        use super::plan::dynamic_call::Terminal;
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        // Root slots first, then the two child frames' slots, so the
        // allocated count matches the sealed budget exactly.
        let observed = local("$observed")?;
        let callee = local("$callee")?;
        let first = local("$first_argument")?;
        let side_effect = local("$side_effect")?;
        let extra = local("$extra_argument")?;
        let kept = local("$kept")?;
        let value = local("$value")?;
        let capture = local("$capture")?;
        let child_discard = local("$child_discard")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let float = TypeSchema::Float;
        let callee_schema = TypeSchema::Callable {
            params: vec![float.clone()],
            result: Box::new(float.clone()),
        };
        let side_schema = TypeSchema::Callable {
            params: vec![],
            result: Box::new(float.clone()),
        };
        let v = Expr::Var;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let callee_body = Expr::Block {
            stmts: vec![],
            expr: Box::new(v(value)),
        };
        // The captured table write and the callee's literal return.
        let side_body = Expr::Block {
            stmts: vec![bind(
                child_discard,
                None,
                host(
                    1,
                    vec![
                        v(capture),
                        Expr::Float(f64::from_bits(witness.values[1])),
                        Expr::Float(f64::from_bits(witness.values[2])),
                    ],
                )?,
                l[3],
            )],
            expr: Box::new(Expr::Float(f64::from_bits(witness.values[3]))),
        };
        // The extra argument is evaluated before the exact one-argument
        // call, so its side effect runs while the callee reads only `value`.
        // The pinned Core frame entry requires argc == the prototype's
        // parameter count, so the unused argument is never passed.
        let mut root = vec![
            bind(observed, Some(table), host(0, vec![])?, l[0]),
            bind(
                callee,
                Some(callee_schema),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![value],
                    capture_copies: vec![],
                    body: Box::new(callee_body),
                }),
                l[1],
            ),
            bind(
                side_effect,
                Some(side_schema),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![(observed, capture)],
                    body: Box::new(side_body),
                }),
                l[2],
            ),
            bind(
                first,
                Some(float.clone()),
                Expr::Float(f64::from_bits(witness.values[0])),
                l[4],
            ),
            bind(
                extra,
                Some(float.clone()),
                Expr::LocalCall(side_effect, vec![], vec![], None),
                l[4],
            ),
            bind(
                kept,
                Some(float.clone()),
                Expr::LocalCall(callee, vec![], vec![v(first)], None),
                l[5],
            ),
        ];
        let terminal = match witness.terminal {
            Terminal::Kept => v(kept),
            Terminal::KeptPlusObserved => {
                let read = host(
                    2,
                    vec![v(observed), Expr::Float(f64::from_bits(witness.values[1]))],
                )?;
                Expr::Add(Box::new(v(kept)), Box::new(read))
            }
        };
        root.push(Stmt::Expr {
            expr: terminal,
            line: l[6],
        });
        // One static plan entry per emitted statement, including the
        // side-effect body's captured write.
        self.instructions += root.len() as u32 + 1;
        self.stmts.extend(root);
        self.finish()
    }

    /// The missing-argument variant: a two-parameter callee invoked with one
    /// argument. The pinned Core frame entry requires argc == the prototype's
    /// parameter count, so the seal supplies the missing parameter as the IR
    /// nil value, which is exactly the binding Lua performs; the callee then
    /// returns that parameter unchanged.
    fn emit_dynamic_call_missing_argument(
        mut self,
        witness: &super::plan::dynamic_call::MissingArgument,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        // Root slots first, then the callee frame's slots, so the allocated
        // count matches the sealed budget exactly.
        let observed = local("$observed")?;
        let callee = local("$callee")?;
        let first = local("$first_argument")?;
        let kept = local("$kept")?;
        let value = local("$value")?;
        let second = local("$second")?;
        let [table_line, callee_line, call_line, kept_line, return_line] = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .expect("five sealed spans");
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let null = TypeSchema::Null;
        // The callee takes both parameters; the missing one is declared nil
        // and receives the nil argument below.
        let callee_schema = TypeSchema::Callable {
            params: vec![TypeSchema::Float, null.clone()],
            result: Box::new(null.clone()),
        };
        let v = Expr::Var;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let callee_body = Expr::Block {
            stmts: vec![],
            expr: Box::new(v(second)),
        };
        let mut root = vec![
            bind(observed, Some(table), host(0, vec![])?, table_line),
            bind(
                callee,
                Some(callee_schema),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![value, second],
                    capture_copies: vec![],
                    body: Box::new(callee_body),
                }),
                callee_line,
            ),
            bind(
                first,
                Some(TypeSchema::Float),
                Expr::Float(f64::from_bits(witness.argument)),
                call_line,
            ),
            bind(
                kept,
                Some(null),
                // Two operands for two parameters: the source passes one, and
                // the unpassed parameter binds to nil, exactly as Lua does.
                Expr::LocalCall(callee, vec![], vec![v(first), Expr::Null], None),
                kept_line,
            ),
        ];
        root.push(Stmt::Expr {
            expr: v(kept),
            line: return_line,
        });
        // One static plan entry per emitted statement; the callee body is a
        // single variable read, not a statement.
        self.instructions += root.len() as u32;
        self.stmts.extend(root);
        self.finish()
    }

    /// The parenthesized-call variant: a zero-parameter callee whose body
    /// returns two literals, called inside one `Paren` and bound to two
    /// destinations. The packed array is the frontend's representation of a
    /// Lua multi-value result, so both results exist at runtime; parentheses
    /// truncate the call to one value, so the call site reads only index 0 and
    /// binds the second destination to nil directly, exactly as Lua does.
    fn emit_dynamic_call_parenthesized(
        mut self,
        witness: &super::plan::dynamic_call::ParenthesizedSingleValue,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        // Root slots first, then the callee frame's slots: the callee has no
        // parameters, so the allocated count matches the sealed budget exactly.
        let observed = local("$observed")?;
        let callee = local("$callee")?;
        let packed = local("$pair_result")?;
        let first = local("$first")?;
        let second = local("$second")?;
        let [table_line, callee_line, call_line, kept_line, return_line] = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .expect("five sealed spans");
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let array = TypeSchema::Array(Box::new(TypeSchema::Float));
        // The callee produces both results: a packed two-element array with a
        // matching callable result schema.
        let callee_schema = TypeSchema::Callable {
            params: vec![],
            result: Box::new(array.clone()),
        };
        let v = Expr::Var;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let callee_body = Expr::Block {
            stmts: vec![],
            expr: Box::new(pack_array(vec![
                Expr::Float(f64::from_bits(witness.values[0])),
                Expr::Float(f64::from_bits(witness.values[1])),
            ])),
        };
        let mut root = vec![
            bind(observed, Some(table), host(0, vec![])?, table_line),
            bind(
                callee,
                Some(callee_schema),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![],
                    body: Box::new(callee_body),
                }),
                callee_line,
            ),
            bind(
                packed,
                Some(array),
                Expr::LocalCall(callee, vec![], vec![], None),
                call_line,
            ),
            // The parenthesized call yields exactly one value: only index 0
            // is read, and the second destination keeps the nil Lua binds.
            bind(
                first,
                Some(TypeSchema::Float),
                builtin(BuiltinFunction::Get, vec![v(packed), Expr::Int(0)]),
                call_line,
            ),
            bind(second, Some(TypeSchema::Null), Expr::Null, kept_line),
        ];
        root.push(Stmt::Expr {
            expr: v(first),
            line: return_line,
        });
        // One static plan entry per emitted statement; the callee body is a
        // packed array construction, not a statement.
        self.instructions += root.len() as u32;
        self.stmts.extend(root);
        self.finish()
    }

    /// The tail-forwarding variant: `tail` returns `pair()` in tail position,
    /// which forwards every result of `pair`. The packed array is the
    /// frontend's representation of a Lua multi-value result, so `pair`'s body
    /// builds the same two-element array the parenthesized shape uses; `tail`'s
    /// body calls the captured `pair` slot and returns that array unchanged, so
    /// the two values cross the second frame without being re-packed, and the
    /// call site reads index 0 for `first` and index 1 for `second`.
    fn emit_dynamic_call_tail_collect(
        mut self,
        witness: &super::plan::dynamic_call::TailCollect,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        // Root slots first, then the tail frame's capture slot, so the
        // allocated count matches the sealed budget exactly.
        let observed = local("$observed")?;
        let pair = local("$pair")?;
        let tail = local("$tail")?;
        let packed = local("$pair_result")?;
        let first = local("$first")?;
        let second = local("$second")?;
        let pair_capture = local("$pair_capture")?;
        let [
            table_line,
            pair_line,
            tail_line,
            call_line,
            kept_line,
            return_line,
        ] = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .expect("six sealed spans");
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let array = TypeSchema::Array(Box::new(TypeSchema::Float));
        // Both callees produce the packed two-element array: `pair` builds it,
        // and `tail` forwards it unchanged from its own frame.
        let callable = TypeSchema::Callable {
            params: vec![],
            result: Box::new(array.clone()),
        };
        let v = Expr::Var;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let pair_body = Expr::Block {
            stmts: vec![],
            expr: Box::new(pack_array(vec![
                Expr::Float(f64::from_bits(witness.values[0])),
                Expr::Float(f64::from_bits(witness.values[1])),
            ])),
        };
        let tail_body = Expr::Block {
            stmts: vec![],
            expr: Box::new(Expr::LocalCall(pair_capture, vec![], vec![], None)),
        };
        let mut root = vec![
            bind(observed, Some(table), host(0, vec![])?, table_line),
            bind(
                pair,
                Some(callable.clone()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![],
                    body: Box::new(pair_body),
                }),
                pair_line,
            ),
            bind(
                tail,
                Some(callable),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    // `tail` reads `pair` from its own frame, exactly the
                    // lexical upvalue the source declares.
                    capture_copies: vec![(pair, pair_capture)],
                    body: Box::new(tail_body),
                }),
                tail_line,
            ),
            bind(
                packed,
                Some(array),
                Expr::LocalCall(tail, vec![], vec![], None),
                call_line,
            ),
            // The unparenthesized call expands to every result, so both
            // indices of the packed array bind destinations.
            bind(
                first,
                Some(TypeSchema::Float),
                builtin(BuiltinFunction::Get, vec![v(packed), Expr::Int(0)]),
                call_line,
            ),
            bind(
                second,
                Some(TypeSchema::Float),
                builtin(BuiltinFunction::Get, vec![v(packed), Expr::Int(1)]),
                kept_line,
            ),
        ];
        root.push(Stmt::Expr {
            expr: Expr::Add(Box::new(v(first)), Box::new(v(second))),
            line: return_line,
        });
        // One static plan entry per emitted statement; both callee bodies are
        // expressions, not statements.
        self.instructions += root.len() as u32;
        self.stmts.extend(root);
        self.finish()
    }

    fn emit_detached_inner_capture(
        mut self,
        witness: &super::plan::nested_table_field_chain::detached_inner_capture::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let receiver = local("$outer")?;
        let captured = local("$inner")?;
        let f = local("$f")?;
        let child_capture = local("$capture")?;
        let orphan = local("$orphan")?;
        // Reuse one explicit discard local. Eight logical slots keep the
        // pinned Core allocator from coalescing the graph carrier slots.
        let discard = local("$discard")?;
        let callee = local("$callee")?;
        let answer = local("$answer")?;
        let l = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = || TypeSchema::Callable {
            params: vec![],
            result: Box::new(TypeSchema::Float),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let outer_key = || Expr::String("inner".into());
        let inner_key = || Expr::String("run".into());
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let clear = |index, line| Stmt::Drop { index, line };
        let stmts = vec![
            bind(receiver, Some(table()), host(0, vec![])?, l[0]),
            bind(captured, Some(table()), host(1, vec![])?, l[1]),
            assign(captured, host(2, vec![v(captured), n(1.0), n(42.0)])?, l[2]),
            bind(
                f,
                Some(callable()),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![],
                    capture_copies: vec![(captured, child_capture)],
                    body: Box::new(host(3, vec![v(child_capture), n(1.0)])?),
                }),
                l[3],
            ),
            bind(
                discard,
                None,
                host(
                    4,
                    vec![v(receiver), outer_key(), v(captured), inner_key(), v(f)],
                )?,
                l[6],
            ),
            bind(orphan, Some(table()), host(5, vec![])?, l[8]),
            assign(
                orphan,
                host(6, vec![v(orphan), Expr::String("self".into()), v(orphan)])?,
                l[9],
            ),
            bind(
                callee,
                Some(callable()),
                host(7, vec![v(receiver), outer_key(), inner_key()])?,
                l[11],
            ),
            assign(
                receiver,
                host(8, vec![v(receiver), outer_key(), Expr::Null])?,
                l[12],
            ),
            bind(
                discard,
                None,
                Expr::Block {
                    stmts: vec![
                        clear(f, l[7]),
                        clear(captured, l[7]),
                        clear(orphan, l[10]),
                        clear(receiver, l[13]),
                    ],
                    expr: Box::new(host(9, vec![v(callee)])?),
                },
                l[14],
            ),
            bind(
                answer,
                Some(TypeSchema::Float),
                Expr::LocalCall(callee, vec![], vec![], None),
                l[15],
            ),
            clear(callee, l[16]),
            bind(discard, None, host(10, vec![])?, l[17]),
            Stmt::Expr {
                expr: v(answer),
                line: l[18],
            },
        ];
        self.instructions += stmts.len() as u32 + 4;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn emit_shared_upvalue(
        mut self,
        witness: &super::plan::shared_upvalue_gc::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let keep = local("$keep")?;
        let observed = local("$observed")?;
        let held = local("$held")?;
        let get = local("$get")?;
        let set = local("$set")?;
        let k = local("$keep_arg")?;
        let get_cap = local("$get_capture")?;
        let incoming = local("$replacement_arg")?;
        let set_cap = local("$set_capture")?;
        let old = local("$sampled_old")?;
        let junk = local("$junk")?;
        let orphan = local("$orphan")?;
        let next = local("$next")?;
        let result = local("$result")?;
        let control = local("$control")?;
        // Core expression statements leave their results on the operand
        // stack; only the final scalar belongs there at root return.
        let issued = local("$issued")?;
        let pair_count = local("$pair_count")?;
        let written = local("$written")?;
        let closed_count = local("$closed_count")?;
        let active_count = local("$active_count")?;
        let retired_count = local("$retired_count")?;
        let line = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let table = || TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = |result| TypeSchema::Callable {
            params: vec![table()],
            result: Box::new(result),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let put = |slot, value| vec![v(slot), n(1.0), n(value)];
        let edge = |slot| vec![v(slot), Expr::String("self".into()), v(slot)];
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let drop = |index, line| Stmt::Drop { index, line };
        let closure = |param, cap, body| {
            Expr::Closure(vm::compiler::ir::ClosureExpr {
                param_slots: vec![param],
                capture_copies: vec![(held, cap)],
                body: Box::new(body),
            })
        };
        let getter = closure(
            k,
            get_cap,
            Expr::Block {
                stmts: vec![
                    bind(junk, Some(table()), host(5, vec![])?, line[26]),
                    assign(junk, host(6, edge(junk))?, line[27]),
                    drop(junk, line[27]),
                    bind(
                        active_count,
                        Some(TypeSchema::Float),
                        host(7, vec![v(get_cap), v(k)])?,
                        line[28],
                    ),
                ],
                expr: Box::new(Expr::Borrow(Box::new(v(get_cap)))),
            },
        );
        let setter = closure(
            incoming,
            set_cap,
            Expr::Block {
                stmts: vec![bind(
                    old,
                    Some(table()),
                    Expr::BorrowMut(Box::new(v(set_cap))),
                    line[29],
                )],
                expr: Box::new(host(8, vec![v(old), v(incoming)])?),
            },
        );
        let root = vec![
            bind(keep, Some(table()), host(0, vec![])?, line[0]),
            assign(keep, host(1, put(keep, 7.0))?, line[1]),
            bind(observed, Some(TypeSchema::Float), n(0.0), line[2]),
            bind(held, Some(table()), host(2, vec![])?, line[3]),
            assign(held, host(3, put(held, 11.0))?, line[4]),
            assign(held, host(4, edge(held))?, line[5]),
            bind(get, Some(callable(table())), getter, line[6]),
            bind(set, Some(callable(TypeSchema::Null)), setter, line[7]),
            bind(
                issued,
                Some(TypeSchema::Null),
                Expr::Block {
                    stmts: vec![],
                    expr: Box::new(host(9, vec![v(get), v(set), Expr::MoveVar(held), v(keep)])?),
                },
                line[8],
            ),
            bind(orphan, Some(table()), host(10, vec![])?, line[9]),
            assign(orphan, host(11, edge(orphan))?, line[10]),
            drop(orphan, line[11]),
            bind(
                pair_count,
                Some(TypeSchema::Float),
                host(12, vec![v(keep), v(get), v(set)])?,
                line[12],
            ),
            bind(next, Some(table()), host(13, vec![])?, line[13]),
            assign(next, host(14, put(next, 35.0))?, line[14]),
            assign(next, host(15, edge(next))?, line[15]),
            bind(
                written,
                Some(TypeSchema::Null),
                Expr::LocalCall(set, vec![], vec![v(next)], None),
                line[16],
            ),
            drop(next, line[17]),
            drop(set, line[18]),
            bind(
                closed_count,
                Some(TypeSchema::Float),
                host(16, vec![v(keep), v(get)])?,
                line[19],
            ),
            bind(
                result,
                Some(table()),
                Expr::LocalCall(
                    get,
                    vec![],
                    vec![Expr::Block {
                        stmts: vec![drop(get, line[20])],
                        expr: Box::new(v(keep)),
                    }],
                    None,
                ),
                line[20],
            ),
            assign(observed, host(17, vec![v(result), n(1.0)])?, line[21]),
            drop(result, line[22]),
            bind(
                retired_count,
                Some(TypeSchema::Float),
                host(18, vec![v(keep)])?,
                line[23],
            ),
            bind(
                control,
                Some(TypeSchema::Float),
                host(19, vec![v(keep), n(1.0)])?,
                line[24],
            ),
            Stmt::Expr {
                expr: Expr::Add(Box::new(v(observed)), Box::new(v(control))),
                line: line[25],
            },
        ];
        self.instructions += root.len() as u32 + 4 + 1 + 1; // Getter, setter, and argument block statements.
        self.stmts.extend(root);
        self.finish()
    }

    fn emit_closure_qualification(
        mut self,
        witness: &super::plan::closure_capture_gc::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|err| EmitError::Builder(err.message))
        };
        let keep = local("$keep")?;
        let observed = local("$observed")?;
        let f = local("$f")?;
        let t = local("$t")?;
        let orphan = local("$orphan")?;
        let k = local("$k")?;
        let result = local("$result")?;
        let control = local("$control")?;
        let cap_t = local("$cap_t")?;
        let issue = local("$issue")?;
        let g1 = local("$g1")?;
        let g2 = local("$g2")?;
        let g3 = local("$g3")?;
        let line = witness
            .lines
            .iter()
            .map(|&span| self.line(span))
            .collect::<Result<Vec<_>, _>>()?;
        let table = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = TypeSchema::Callable {
            params: vec![table.clone()],
            result: Box::new(table.clone()),
        };
        let v = Expr::Var;
        let n = Expr::Float;
        let mut host = |id, args| self.call_expr(self.call(id)?, args, None);
        let assign = |index, expr, line| Stmt::Assign {
            index,
            expr,
            line,
            kind: AssignmentKind::Set,
        };
        let drop = |index, line| Stmt::Drop { index, line };
        let child = Expr::Block {
            stmts: vec![bind(g2, None, host(8, vec![v(cap_t), v(k)])?, line[19])],
            expr: Box::new(v(cap_t)),
        };
        let mut root = vec![
            bind(keep, Some(table.clone()), host(0, vec![])?, line[0]),
            assign(keep, host(1, vec![v(keep), n(1.0), n(7.0)])?, line[1]),
            bind(observed, Some(TypeSchema::Float), n(0.0), line[2]),
            bind(t, Some(table.clone()), host(2, vec![])?, line[3]),
            assign(t, host(3, vec![v(t), n(1.0), n(42.0)])?, line[4]),
            bind(orphan, Some(table.clone()), host(4, vec![])?, line[5]),
            assign(
                orphan,
                host(5, vec![v(orphan), Expr::String("self".into()), v(orphan)])?,
                line[6],
            ),
            bind(
                f,
                Some(callable),
                Expr::Closure(vm::compiler::ir::ClosureExpr {
                    param_slots: vec![k],
                    capture_copies: vec![(t, cap_t)],
                    body: Box::new(child),
                }),
                line[7],
            ),
            bind(issue, None, host(6, vec![v(f), v(t)])?, line[8]),
            // Keep the typing state change local to this initializer: the
            // pinned compiler rechecks the closure body at the later call.
            bind(
                g1,
                None,
                Expr::Block {
                    stmts: vec![drop(t, line[9]), drop(orphan, line[10])],
                    expr: Box::new(host(7, vec![v(f), v(keep)])?),
                },
                line[11],
            ),
            bind(
                result,
                Some(table),
                Expr::LocalCall(f, vec![], vec![v(keep)], None),
                line[12],
            ),
            assign(observed, host(9, vec![v(result), n(1.0)])?, line[13]),
            drop(f, line[14]),
            drop(result, line[15]),
            bind(
                g3,
                None,
                host(10, vec![pack_array(vec![v(keep)])])?,
                line[16],
            ),
            bind(
                control,
                Some(TypeSchema::Float),
                host(11, vec![v(keep), n(1.0)])?,
                line[17],
            ),
            Stmt::Expr {
                expr: Expr::Add(Box::new(v(observed)), Box::new(v(control))),
                line: line[18],
            },
        ];
        self.instructions += root.len() as u32 + 2 + 2; // G1 block drops and child actions.
        self.stmts.append(&mut root);
        self.finish()
    }

    fn new(plan: &'a PlannedUnit, imports: Vec<PlannedImport>) -> Result<Self, EmitError> {
        let mut builder = LocalIrBuilder::new();
        let mut seen = HashMap::new();
        for import in &imports {
            if seen.insert(import.name.clone(), ()).is_some() {
                return Err(EmitError::DuplicateImport(import.name.clone()));
            }
            builder
                .declare_function(&import.name, Some(import.arity))
                .map_err(|error| EmitError::Builder(error.message))?;
        }
        Ok(Self {
            plan,
            builder,
            imports,
            slots: HashMap::new(),
            ignored: None,
            ignored_initialized: false,
            stmts: Vec::new(),
            instructions: 0,
            producer_temps: 0,
            source_for_depth: 0,
            core_loop_depth: 0,
        })
    }

    /// Emit one scalar expression as the chunk result. The expression is the
    /// only statement. A folded constant would fail the shape check the caller
    /// already made.
    fn emit_scalar(mut self, line: u32, expr: Expr) -> Result<FrontendIr, EmitError> {
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = 1;
        self.finish()
    }

    fn emit_return_literal_quotient(
        self,
        witness: &super::plan::return_literal_quotient::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Div(
            Box::new(Expr::Float(f64::from_bits(witness.dividend))),
            Box::new(Expr::Float(f64::from_bits(witness.divisor))),
        );
        self.emit_scalar(line, expr)
    }

    /// Emit `"a" .. ("b" .. "c")`. Call 0 is the inner concatenation and is the
    /// right operand, so it runs first. The three literals stay separate.
    fn emit_return_literal_concat_chain(
        mut self,
        witness: &super::plan::return_literal_concat_chain::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let inner = self.call(super::plan::return_literal_concat_chain::INNER_CALL)?;
        let outer = self.call(super::plan::return_literal_concat_chain::OUTER_CALL)?;
        let inner_expr = self.call_expr(
            inner,
            vec![
                Expr::String(witness.mid.clone()),
                Expr::String(witness.right.clone()),
            ],
            None,
        )?;
        let expr = self.call_expr(
            outer,
            vec![Expr::String(witness.left.clone()), inner_expr],
            None,
        )?;
        return_literal_concat_chain_shape(&expr, witness)?;
        self.emit_scalar(line, expr)
    }

    fn emit_return_negated_literal_mod(
        self,
        witness: &super::plan::return_negated_literal_mod::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let lhs = || Expr::Neg(Box::new(Expr::Float(f64::from_bits(witness.dividend))));
        let rhs = || Expr::Float(f64::from_bits(witness.divisor));
        let quotient = Expr::Div(Box::new(lhs()), Box::new(rhs()));
        let floored = builtin(BuiltinFunction::MathFloor, vec![quotient]);
        let expr = Expr::Sub(
            Box::new(lhs()),
            Box::new(Expr::Mul(Box::new(floored), Box::new(rhs()))),
        );
        self.emit_scalar(line, expr)
    }

    fn emit_return_negated_power(
        self,
        witness: &super::plan::return_negated_power::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let power = builtin(
            BuiltinFunction::MathPowF,
            vec![
                Expr::Float(f64::from_bits(witness.base)),
                Expr::Float(f64::from_bits(witness.exponent)),
            ],
        );
        self.emit_scalar(line, Expr::Neg(Box::new(power)))
    }

    fn emit_return_right_power(
        self,
        witness: &super::plan::return_right_power::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let inner = builtin(
            BuiltinFunction::MathPowF,
            vec![
                Expr::Float(f64::from_bits(witness.exponent_base)),
                Expr::Float(f64::from_bits(witness.exponent_exp)),
            ],
        );
        let expr = builtin(
            BuiltinFunction::MathPowF,
            vec![Expr::Float(f64::from_bits(witness.base)), inner],
        );
        self.emit_scalar(line, expr)
    }

    fn emit_return_two_literal_power(
        self,
        witness: &super::plan::return_two_literal_power::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = builtin(
            BuiltinFunction::MathPowF,
            vec![
                Expr::Float(f64::from_bits(witness.base)),
                Expr::Float(f64::from_bits(witness.exponent)),
            ],
        );
        self.emit_scalar(line, expr)
    }

    fn emit_return_zero_and_string(
        mut self,
        witness: &super::plan::return_zero_and_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "zero and string is missing the scalar return call",
            ))?;
        let condition = Expr::Not(Box::new(Expr::Or(
            Box::new(Expr::Eq(Box::new(Expr::Float(0.0)), Box::new(Expr::Null))),
            Box::new(Expr::Eq(
                Box::new(Expr::Float(0.0)),
                Box::new(Expr::Bool(false)),
            )),
        )));
        let then_expr = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let else_expr = self.call_expr(&call, vec![Expr::Float(0.0)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(condition),
            then_expr: Box::new(then_expr),
            else_expr: Box::new(else_expr),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left nil with nil, then with false. A match selects the
    /// string; the other arm returns the left. Each arm is `return_scalar`.
    /// Nested equality is not Core's boolean `or`, and the `or` is not folded
    /// to the string.
    fn emit_return_nil_or_string(
        mut self,
        witness: &super::plan::return_nil_or_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "nil or string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_false = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_left = self.call_expr(&call, vec![Expr::Null], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Null), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(Box::new(Expr::Null), Box::new(Expr::Bool(false)))),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_left),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left false with nil, then with false. A match selects the
    /// string; the other arm returns the left. Each arm is `return_scalar`.
    /// Nested equality is not Core's boolean `or`, and the `or` is not folded
    /// to the string.
    fn emit_return_false_or_string(
        mut self,
        witness: &super::plan::return_false_or_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "false or string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_false = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_left = self.call_expr(&call, vec![Expr::Bool(false)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(false)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(false)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_left),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left true with nil, then with false. Neither match selects
    /// the left through `return_scalar`. A match would return the string.
    /// Each arm is `return_scalar`. Nested equality is not Core's boolean
    /// `or`, and the `or` is not folded to `Bool(true)`. The left is true,
    /// not false, nil, or zero.
    fn emit_return_true_or_string(
        mut self,
        witness: &super::plan::return_true_or_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "true or string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_false = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_left = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(true)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(true)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_left),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left zero with nil, then with false. Neither match selects
    /// the left numeric zero through `return_scalar`. A match would return
    /// the string. Each arm is `return_scalar`. Nested equality is not Core's
    /// boolean `or`, and the `or` is not folded to `Float(0.0)`. The left is
    /// the canonical integer zero, not true, false, or nil.
    fn emit_return_zero_or_string(
        mut self,
        witness: &super::plan::return_zero_or_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "zero or string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_false = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let when_left = self.call_expr(&call, vec![Expr::Float(0.0)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Float(0.0)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Float(0.0)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_left),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left true with nil, then with false. Neither match selects
    /// the string; a match returns the left. Each arm is `return_scalar`.
    /// Nested equality is not Core's boolean `and`, and the `and` is not folded
    /// to the string. The left is true, not zero, false, or nil.
    fn emit_return_true_and_string(
        mut self,
        witness: &super::plan::return_true_and_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "true and string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_false = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_string = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(true)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(true)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_string),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the left false with nil, then with false. The false comparison
    /// matches, so it returns the left through `return_scalar`. The string is
    /// the unmatched arm. Each arm is `return_scalar`. Nested equality is not
    /// Core's boolean `and`, and the `and` is not folded to `Bool(false)`.
    /// The left is false, not true, zero, or nil.
    fn emit_return_false_and_string(
        mut self,
        witness: &super::plan::return_false_and_string::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "false and string is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::Bool(false)], None)?;
        let when_false = self.call_expr(&call, vec![Expr::Bool(false)], None)?;
        let when_string = self.call_expr(&call, vec![Expr::String(witness.text.clone())], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(false)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(false)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_string),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the false operand with nil, then with false. The false
    /// comparison matches, so it returns `Bool(true)` through
    /// `return_scalar`. A miss returns `Bool(false)` through
    /// `return_scalar`. Each arm is `return_scalar`. Nested equality is not
    /// Core's boolean `not`, and the `not` is not folded to `Bool(true)`.
    /// The operand is false, not true, nil, or a number.
    fn emit_return_not_false(
        mut self,
        witness: &super::plan::return_not_false::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "not false is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_false = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_other = self.call_expr(&call, vec![Expr::Bool(false)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(false)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(false)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_other),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Compare the true operand with nil, then with false. Neither comparison
    /// matches, so it returns `Bool(false)` through `return_scalar`. A match
    /// returns `Bool(true)` through `return_scalar`. Each arm is
    /// `return_scalar`. Nested equality is not Core's boolean `not`, and the
    /// `not` is not folded to `Bool(false)`. The operand is true, not false,
    /// nil, or a number.
    fn emit_return_not_true(
        mut self,
        witness: &super::plan::return_not_true::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let call = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "not true is missing the scalar return call",
            ))?;
        let when_nil = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_false = self.call_expr(&call, vec![Expr::Bool(true)], None)?;
        let when_other = self.call_expr(&call, vec![Expr::Bool(false)], None)?;
        let expr = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Bool(true)), Box::new(Expr::Null))),
            then_expr: Box::new(when_nil),
            else_expr: Box::new(Expr::IfElse {
                condition: Box::new(Expr::Eq(
                    Box::new(Expr::Bool(true)),
                    Box::new(Expr::Bool(false)),
                )),
                then_expr: Box::new(when_false),
                else_expr: Box::new(when_other),
            }),
        };
        self.emit_scalar(line, expr)
    }

    /// Emit `1 < 2` as `Lt(left, right)` in source order. Core lowers that
    /// comparison with `Clt`. `<` is not wrapped in `Not`, and the bool is
    /// not folded to a constant. The left operand is 1 and the right is 2.
    fn emit_return_one_lt_two(
        self,
        witness: &super::plan::return_one_lt_two::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Lt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        );
        self.emit_scalar(line, expr)
    }

    /// Emit `2 < 1` as `Lt(left, right)` in source order. Core lowers that
    /// comparison with `Clt`. `<` is not wrapped in `Not`, and the bool is
    /// not folded to a constant. The left operand is 2 and the right is 1.
    fn emit_return_two_lt_one(
        self,
        witness: &super::plan::return_two_lt_one::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Lt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        );
        self.emit_scalar(line, expr)
    }

    /// Emit `1 > 2` as `Gt(left, right)` in source order. Core lowers that
    /// comparison with `Cgt`. `>` is not wrapped in `Not`, and the bool is
    /// not folded to a constant. The left operand is 1 and the right is 2.
    fn emit_return_one_gt_two(
        self,
        witness: &super::plan::return_one_gt_two::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Gt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        );
        self.emit_scalar(line, expr)
    }

    /// Emit `2 > 1` as `Gt(left, right)` in source order. Core lowers that
    /// comparison with `Cgt`. `>` is not wrapped in `Not`, and the bool is
    /// not folded to a constant. The left operand is 2 and the right is 1.
    fn emit_return_two_gt_one(
        self,
        witness: &super::plan::return_two_gt_one::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Gt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        );
        self.emit_scalar(line, expr)
    }

    /// Emit `1 >= 2` as `Not(Lt(left, right))` in source order. IR has no
    /// `Ge`; `compare_expr` records that same mapping and is not changed
    /// here. Core lowers the inner `Lt` with `Clt` and then emits `Not`.
    /// The comparison is not folded to `Bool(false)`. This path does not
    /// allocate comparison temps and does not emit `Or` or `Eq`. The left
    /// operand is 1 and the right is 2.
    fn emit_return_one_ge_two(
        self,
        witness: &super::plan::return_one_ge_two::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Not(Box::new(Expr::Lt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        )));
        self.emit_scalar(line, expr)
    }

    /// Emit `2 >= 1` as `Not(Lt(left, right))` in source order. IR has no
    /// `Ge`; `compare_expr` records that same mapping and is not changed
    /// here. Core lowers the inner `Lt` with `Clt` and then emits `Not`.
    /// The comparison is not folded to `Bool(true)`. This path does not
    /// allocate comparison temps and does not emit `Or` or `Eq`. The left
    /// operand is 2 and the right is 1.
    fn emit_return_two_ge_one(
        self,
        witness: &super::plan::return_two_ge_one::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Not(Box::new(Expr::Lt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        )));
        self.emit_scalar(line, expr)
    }

    /// Emit `1 <= 2` as `Not(Gt(left, right))` in source order. IR has no
    /// `Le`; `compare_expr` records that same mapping and is not changed
    /// here. Core lowers the inner `Gt` with `Cgt` and then emits `Not`.
    /// The comparison is not folded to `Bool(true)`. This path does not
    /// allocate comparison temps and does not emit `Or` or `Eq`. The left
    /// operand is 1 and the right is 2.
    fn emit_return_one_le_two(
        self,
        witness: &super::plan::return_one_le_two::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Not(Box::new(Expr::Gt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        )));
        self.emit_scalar(line, expr)
    }

    /// Emit `2 <= 1` as `Not(Gt(left, right))` in source order. IR has no
    /// `Le`; `compare_expr` records that same mapping and is not changed
    /// here. Core lowers the inner `Gt` with `Cgt` and then emits `Not`.
    /// The comparison is not folded to `Bool(false)`. This path does not
    /// allocate comparison temps and does not emit `Or` or `Eq`. The left
    /// operand is 2 and the right is 1.
    fn emit_return_two_le_one(
        self,
        witness: &super::plan::return_two_le_one::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Not(Box::new(Expr::Gt(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        )));
        self.emit_scalar(line, expr)
    }

    /// Emit `1 == 2` as `Eq(left, right)` in source order. `compare_expr`
    /// records that same mapping and is not changed here. Core lowers `Eq`
    /// with `Ceq`. `==` is not wrapped in `Not`, and the bool is not folded
    /// to a constant. This path does not emit `Clt`, `Cgt`, or `Or`. The
    /// left operand is 1 and the right is 2.
    fn emit_return_one_eq_two(
        self,
        witness: &super::plan::return_one_eq_two::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let expr = Expr::Eq(
            Box::new(Expr::Float(f64::from_bits(witness.left))),
            Box::new(Expr::Float(f64::from_bits(witness.right))),
        );
        self.emit_scalar(line, expr)
    }

    fn emit_missing_key_read(
        mut self,
        witness: &super::plan::missing_key_read::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let table = self
            .builder
            .alloc_local_named("$missing.table")
            .map_err(|error| EmitError::Builder(error.message))?;
        let result = self
            .builder
            .alloc_local_named("$missing.result")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "missing key read is missing the table allocation",
            ))?;
        let made = self.call_expr(&alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: table,
            declared_schema: None,
            expr: made,
            line,
        });
        // The key is absent on the empty table, so the result is Null.
        // A number read would refuse this key or answer a float.
        self.stmts.push(Stmt::Let {
            index: result,
            declared_schema: None,
            expr: Expr::Null,
            line,
        });
        let finish = self
            .plan
            .call(1)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "missing key read is missing the scalar return",
            ))?;
        let expr = self.call_expr(&finish, vec![Expr::Var(result)], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = 3;
        self.finish()
    }

    fn emit_return_local_index(
        mut self,
        witness: &super::plan::return_local_index::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let slot = self
            .builder
            .alloc_local_named("$return.index")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local index is missing the table allocation",
            ))?;
        let table = self.call_expr(&alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: slot,
            declared_schema: None,
            expr: table,
            line,
        });
        self.instructions = self.instructions.saturating_add(1);
        for (offset, (key, value)) in witness.edge_values().iter().enumerate() {
            let id = u32::try_from(offset).unwrap_or(u32::MAX).saturating_add(1);
            let edge = self
                .plan
                .call(id)
                .cloned()
                .ok_or(EmitError::TargetShapeMismatch(
                    "return local index is missing an edge write",
                ))?;
            let expr = self.call_expr(
                &edge,
                vec![Expr::Var(slot), Expr::Float(*key), Expr::Float(*value)],
                None,
            )?;
            self.stmts.push(Stmt::Assign {
                kind: AssignmentKind::Set,
                index: slot,
                expr,
                line,
            });
            self.instructions = self.instructions.saturating_add(1);
        }
        let read_id = u32::try_from(witness.edge_values().len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        let read = self
            .plan
            .call(read_id)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "return local index is missing the numeric read",
            ))?;
        let value = self.call_expr(
            &read,
            vec![Expr::Var(slot), Expr::Float(witness.read_key())],
            None,
        )?;
        let finish = self.plan.call(read_id.saturating_add(1)).cloned().ok_or(
            EmitError::TargetShapeMismatch("return local index is missing the scalar return"),
        )?;
        let expr = self.call_expr(&finish, vec![value], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = self.instructions.saturating_add(1);
        self.finish()
    }

    fn emit_return_list_index(
        mut self,
        witness: &super::plan::return_list_index::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let slot = self
            .builder
            .alloc_local_named("$list.index")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "list index is missing the table allocation",
            ))?;
        let table = self.call_expr(&alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: slot,
            declared_schema: None,
            expr: table,
            line,
        });
        self.instructions = self.instructions.saturating_add(1);
        for (id, key, bits) in [(1u32, 1.0, witness.first), (2, 2.0, witness.second)] {
            let edge = self
                .plan
                .call(id)
                .cloned()
                .ok_or(EmitError::TargetShapeMismatch(
                    "list index is missing an edge write",
                ))?;
            let expr = self.call_expr(
                &edge,
                vec![
                    Expr::Var(slot),
                    Expr::Float(key),
                    Expr::Float(f64::from_bits(bits)),
                ],
                None,
            )?;
            self.stmts.push(Stmt::Assign {
                kind: AssignmentKind::Set,
                index: slot,
                expr,
                line,
            });
            self.instructions = self.instructions.saturating_add(1);
        }
        let read = self
            .plan
            .call(3)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "list index is missing the numeric read",
            ))?;
        let value = self.call_expr(&read, vec![Expr::Var(slot), Expr::Float(1.0)], None)?;
        let finish = self
            .plan
            .call(4)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "list index is missing the scalar return",
            ))?;
        let expr = self.call_expr(&finish, vec![value], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = self.instructions.saturating_add(1);
        self.finish()
    }

    fn emit_return_alias_write(
        mut self,
        witness: &super::plan::return_alias_write::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let table = self
            .builder
            .alloc_local_named("$alias.table")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alias = self
            .builder
            .alloc_local_named("$alias.name")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "alias write is missing the table allocation",
            ))?;
        let made = self.call_expr(&alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: table,
            declared_schema: None,
            expr: made,
            line,
        });
        let initial = self
            .plan
            .call(1)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "alias write is missing the initial edge",
            ))?;
        let seeded = self.call_expr(
            &initial,
            vec![
                Expr::Var(table),
                Expr::Float(1.0),
                Expr::Float(f64::from_bits(witness.initial)),
            ],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: table,
            expr: seeded,
            line,
        });
        self.stmts.push(Stmt::Let {
            index: alias,
            declared_schema: None,
            expr: Expr::Var(table),
            line,
        });
        let write = self
            .plan
            .call(2)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "alias write is missing the alias edge",
            ))?;
        let written = self.call_expr(
            &write,
            vec![
                Expr::Var(alias),
                Expr::Float(1.0),
                Expr::Float(f64::from_bits(witness.written)),
            ],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: alias,
            expr: written,
            line,
        });
        let read = self
            .plan
            .call(3)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "alias write is missing the original read",
            ))?;
        let value = self.call_expr(&read, vec![Expr::Var(table), Expr::Float(1.0)], None)?;
        let finish = self
            .plan
            .call(4)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "alias write is missing the scalar return",
            ))?;
        let expr = self.call_expr(&finish, vec![value], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = 5;
        self.finish()
    }

    fn emit_object_key_alias(
        mut self,
        witness: &super::plan::object_key_alias::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let owner = self
            .builder
            .alloc_local_named("$object.owner")
            .map_err(|error| EmitError::Builder(error.message))?;
        let original = self
            .builder
            .alloc_local_named("$object.original")
            .map_err(|error| EmitError::Builder(error.message))?;
        let other = self
            .builder
            .alloc_local_named("$object.other")
            .map_err(|error| EmitError::Builder(error.message))?;
        let absent = self
            .builder
            .alloc_local_named("$object.absent")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alias = self
            .builder
            .alloc_local_named("$object.alias")
            .map_err(|error| EmitError::Builder(error.message))?;
        let owner_alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the owner table",
            ))?;
        let made = self.call_expr(&owner_alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: owner,
            declared_schema: None,
            expr: made,
            line,
        });
        let original_alloc = self
            .plan
            .call(1)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the original table",
            ))?;
        let made = self.call_expr(&original_alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: original,
            declared_schema: None,
            expr: made,
            line,
        });
        let other_alloc = self
            .plan
            .call(2)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the other table",
            ))?;
        let made = self.call_expr(&other_alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: other,
            declared_schema: None,
            expr: made,
            line,
        });
        let absent_alloc = self
            .plan
            .call(3)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the absent table",
            ))?;
        let made = self.call_expr(&absent_alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: absent,
            declared_schema: None,
            expr: made,
            line,
        });
        self.stmts.push(Stmt::Let {
            index: alias,
            declared_schema: None,
            expr: Expr::Var(original),
            line,
        });
        let alias_write = self
            .plan
            .call(4)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the alias write",
            ))?;
        let written = self.call_expr(
            &alias_write,
            vec![
                Expr::Var(owner),
                Expr::Var(alias),
                Expr::String(witness.written.clone()),
            ],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: owner,
            expr: written,
            line,
        });
        let other_write = self
            .plan
            .call(5)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the other write",
            ))?;
        let written = self.call_expr(
            &other_write,
            vec![
                Expr::Var(owner),
                Expr::Var(other),
                Expr::String(witness.other_value.clone()),
            ],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: owner,
            expr: written,
            line,
        });
        let read = self
            .plan
            .call(6)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the original read",
            ))?;
        let value = self.call_expr(&read, vec![Expr::Var(owner), Expr::Var(original)], None)?;
        let finish = self
            .plan
            .call(7)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "object-key alias is missing the scalar return",
            ))?;
        let expr = self.call_expr(&finish, vec![value], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = 8;
        self.finish()
    }

    fn emit_return_parallel_index_swap(
        mut self,
        witness: &super::plan::return_parallel_index_swap::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(witness.line)?;
        let table = self
            .builder
            .alloc_local_named("$swap.table")
            .map_err(|error| EmitError::Builder(error.message))?;
        let saved_left = self
            .builder
            .alloc_local_named("$swap.left")
            .map_err(|error| EmitError::Builder(error.message))?;
        let saved_right = self
            .builder
            .alloc_local_named("$swap.right")
            .map_err(|error| EmitError::Builder(error.message))?;
        let alloc = self
            .plan
            .call(0)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the table allocation",
            ))?;
        let made = self.call_expr(&alloc, Vec::new(), None)?;
        self.stmts.push(Stmt::Let {
            index: table,
            declared_schema: None,
            expr: made,
            line,
        });
        for (id, key, bits) in [(1u32, 1.0, witness.first), (2, 2.0, witness.second)] {
            let edge = self
                .plan
                .call(id)
                .cloned()
                .ok_or(EmitError::TargetShapeMismatch(
                    "parallel swap is missing an initial edge",
                ))?;
            let expr = self.call_expr(
                &edge,
                vec![
                    Expr::Var(table),
                    Expr::Float(key),
                    Expr::Float(f64::from_bits(bits)),
                ],
                None,
            )?;
            self.stmts.push(Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr,
                line,
            });
        }
        let read_left = self
            .plan
            .call(3)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the saved left read",
            ))?;
        let read_right = self
            .plan
            .call(4)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the saved right read",
            ))?;
        let left = self.call_expr(&read_left, vec![Expr::Var(table), Expr::Float(1.0)], None)?;
        let right = self.call_expr(&read_right, vec![Expr::Var(table), Expr::Float(2.0)], None)?;
        self.stmts.push(Stmt::Let {
            index: saved_left,
            declared_schema: None,
            expr: left,
            line,
        });
        self.stmts.push(Stmt::Let {
            index: saved_right,
            declared_schema: None,
            expr: right,
            line,
        });
        let write_left = self
            .plan
            .call(5)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the left write",
            ))?;
        let write_right = self
            .plan
            .call(6)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the right write",
            ))?;
        let left_written = self.call_expr(
            &write_left,
            vec![Expr::Var(table), Expr::Float(1.0), Expr::Var(saved_right)],
            None,
        )?;
        let right_written = self.call_expr(
            &write_right,
            vec![Expr::Var(table), Expr::Float(2.0), Expr::Var(saved_left)],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: table,
            expr: left_written,
            line,
        });
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: table,
            expr: right_written,
            line,
        });
        let observe = self
            .plan
            .call(7)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the observed read",
            ))?;
        let value = self.call_expr(&observe, vec![Expr::Var(table), Expr::Float(2.0)], None)?;
        let finish = self
            .plan
            .call(8)
            .cloned()
            .ok_or(EmitError::TargetShapeMismatch(
                "parallel swap is missing the scalar return",
            ))?;
        let expr = self.call_expr(&finish, vec![value], None)?;
        self.stmts.push(Stmt::Expr { expr, line });
        self.instructions = 8;
        self.finish()
    }

    /// Swap two constant list slots after both reads and both indices are saved.
    ///
    /// The two `read_number` lets and the two index lets come before either
    /// `set_edge` write. The halted sum reads the table again after those
    /// writes, so a left-to-right store that rereads the second slot cannot
    /// satisfy the statement order. That wrong order would halt at 4242; this
    /// order halts at 4207.
    fn emit_parallel_index_value_swap(
        mut self,
        witness: &super::plan::parallel_index_value_swap::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let table = slot("$index.table")?;
        let saved_right = slot("$index.saved.right")?;
        let saved_left = slot("$index.saved.left")?;
        let index_left = slot("$index.key.left")?;
        let index_right = slot("$index.key.right")?;
        let read_first = slot("$index.read.first")?;
        let read_second = slot("$index.read.second")?;
        let sum = slot("$index.sum")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let [init_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "constant index swap must have a table, an assignment and a return",
            ));
        };
        let float = Some(TypeSchema::Float);
        let hosted = |this: &mut Self, id: u32, args: Vec<Expr>, missing: &'static str| {
            let call = this
                .plan
                .call(id)
                .cloned()
                .ok_or(EmitError::TargetShapeMismatch(missing))?;
            this.call_expr(&call, args, None)
        };
        let made = hosted(
            &mut self,
            0,
            Vec::new(),
            "constant index swap is missing the table",
        )?;
        let first_edge = hosted(
            &mut self,
            1,
            vec![
                Expr::Var(table),
                Expr::Float(1.0),
                Expr::Float(f64::from_bits(witness.first)),
            ],
            "constant index swap is missing the first initial edge",
        )?;
        let second_edge = hosted(
            &mut self,
            2,
            vec![
                Expr::Var(table),
                Expr::Float(2.0),
                Expr::Float(f64::from_bits(witness.second)),
            ],
            "constant index swap is missing the second initial edge",
        )?;
        let save_right = hosted(
            &mut self,
            3,
            vec![Expr::Var(table), Expr::Float(2.0)],
            "constant index swap is missing the saved right read",
        )?;
        let save_left = hosted(
            &mut self,
            4,
            vec![Expr::Var(table), Expr::Float(1.0)],
            "constant index swap is missing the saved left read",
        )?;
        let write_left = hosted(
            &mut self,
            5,
            vec![
                Expr::Var(table),
                Expr::Var(index_left),
                Expr::Var(saved_right),
            ],
            "constant index swap is missing the left write",
        )?;
        let write_right = hosted(
            &mut self,
            6,
            vec![
                Expr::Var(table),
                Expr::Var(index_right),
                Expr::Var(saved_left),
            ],
            "constant index swap is missing the right write",
        )?;
        let after_first = hosted(
            &mut self,
            7,
            vec![Expr::Var(table), Expr::Float(1.0)],
            "constant index swap is missing the post-write first read",
        )?;
        let after_second = hosted(
            &mut self,
            8,
            vec![Expr::Var(table), Expr::Float(2.0)],
            "constant index swap is missing the post-write second read",
        )?;
        let stmts = vec![
            bind(table, None, made, *init_line),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: first_edge,
                line: *init_line,
            },
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: second_edge,
                line: *init_line,
            },
            // Both values and both indices are saved before either write.
            bind(saved_right, float.clone(), save_right, *assign_line),
            bind(saved_left, float.clone(), save_left, *assign_line),
            bind(index_left, float.clone(), Expr::Float(1.0), *assign_line),
            bind(index_right, float.clone(), Expr::Float(2.0), *assign_line),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: write_left,
                line: *assign_line,
            },
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: write_right,
                line: *assign_line,
            },
            bind(read_first, float.clone(), after_first, *return_line),
            bind(read_second, float.clone(), after_second, *return_line),
            bind(
                sum,
                float,
                Expr::Add(
                    Box::new(Expr::Mul(
                        Box::new(Expr::Var(read_first)),
                        Box::new(Expr::Float(f64::from_bits(witness.scale))),
                    )),
                    Box::new(Expr::Var(read_second)),
                ),
                *return_line,
            ),
            Stmt::Expr {
                expr: Expr::Var(sum),
                line: *return_line,
            },
        ];
        let instructions = parallel_index_value_swap_instructions(
            &stmts,
            allocated,
            table,
            saved_right,
            saved_left,
            index_left,
            index_right,
            read_first,
            read_second,
            sum,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// Write through a saved index, then update the index local.
    ///
    /// The index copy is a let of the declared slot and comes before both the
    /// table write and the assign back to that slot. Using the slot after the
    /// assign would write `t[2]` and halt at 792; this order halts at 1322.
    fn emit_parallel_index_saved_index(
        mut self,
        witness: &super::plan::parallel_index_saved_index::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut allocated = 0u32;
        let mut slot = |name| {
            let allocated_slot = self
                .builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))?;
            allocated = allocated.saturating_add(1);
            Ok(allocated_slot)
        };
        let table = slot("$index.table")?;
        let index = slot("$index.local")?;
        let saved_value = slot("$index.saved.value")?;
        let saved_assigned = slot("$index.saved.assigned")?;
        let saved_index = slot("$index.saved.key")?;
        let read_first = slot("$index.read.first")?;
        let read_second = slot("$index.read.second")?;
        let sum = slot("$index.sum")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let [table_line, index_line, assign_line, return_line] = lines.as_slice() else {
            return Err(EmitError::TargetShapeMismatch(
                "saved index write must have two locals, an assignment and a return",
            ));
        };
        let float = Some(TypeSchema::Float);
        let hosted = |this: &mut Self, id: u32, args: Vec<Expr>, missing: &'static str| {
            let call = this
                .plan
                .call(id)
                .cloned()
                .ok_or(EmitError::TargetShapeMismatch(missing))?;
            this.call_expr(&call, args, None)
        };
        let made = hosted(
            &mut self,
            0,
            Vec::new(),
            "saved index write is missing the table",
        )?;
        let first_edge = hosted(
            &mut self,
            1,
            vec![
                Expr::Var(table),
                Expr::Float(1.0),
                Expr::Float(f64::from_bits(witness.first)),
            ],
            "saved index write is missing the first initial edge",
        )?;
        let second_edge = hosted(
            &mut self,
            2,
            vec![
                Expr::Var(table),
                Expr::Float(2.0),
                Expr::Float(f64::from_bits(witness.second)),
            ],
            "saved index write is missing the second initial edge",
        )?;
        let written = hosted(
            &mut self,
            3,
            vec![
                Expr::Var(table),
                Expr::Var(saved_index),
                Expr::Var(saved_value),
            ],
            "saved index write is missing the table store",
        )?;
        let after_first = hosted(
            &mut self,
            4,
            vec![Expr::Var(table), Expr::Float(1.0)],
            "saved index write is missing the post-write first read",
        )?;
        let after_second = hosted(
            &mut self,
            5,
            vec![Expr::Var(table), Expr::Float(2.0)],
            "saved index write is missing the post-write second read",
        )?;
        let stmts = vec![
            bind(table, None, made, *table_line),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: first_edge,
                line: *table_line,
            },
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: second_edge,
                line: *table_line,
            },
            bind(
                index,
                float.clone(),
                Expr::Float(f64::from_bits(witness.index_init)),
                *index_line,
            ),
            // Value, assigned local, and index are saved before either store.
            bind(
                saved_value,
                float.clone(),
                Expr::Float(f64::from_bits(witness.written)),
                *assign_line,
            ),
            bind(
                saved_assigned,
                float.clone(),
                Expr::Float(f64::from_bits(witness.assigned)),
                *assign_line,
            ),
            bind(saved_index, float.clone(), Expr::Var(index), *assign_line),
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index: table,
                expr: written,
                line: *assign_line,
            },
            Stmt::Assign {
                kind: AssignmentKind::Set,
                index,
                expr: Expr::Var(saved_assigned),
                line: *assign_line,
            },
            bind(read_first, float.clone(), after_first, *return_line),
            bind(read_second, float.clone(), after_second, *return_line),
            bind(
                sum,
                float,
                Expr::Add(
                    Box::new(Expr::Add(
                        Box::new(Expr::Mul(
                            Box::new(Expr::Var(read_first)),
                            Box::new(Expr::Float(f64::from_bits(witness.first_scale))),
                        )),
                        Box::new(Expr::Mul(
                            Box::new(Expr::Var(read_second)),
                            Box::new(Expr::Float(f64::from_bits(witness.second_scale))),
                        )),
                    )),
                    Box::new(Expr::Var(index)),
                ),
                *return_line,
            ),
            Stmt::Expr {
                expr: Expr::Var(sum),
                line: *return_line,
            },
        ];
        let instructions = parallel_index_saved_index_instructions(
            &stmts,
            allocated,
            table,
            index,
            saved_value,
            saved_assigned,
            saved_index,
            read_first,
            read_second,
            sum,
            witness,
            self.plan.budget(),
        )?;
        self.instructions = instructions;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// `select("#", none())` is the length of an empty result array, and
    /// `select("#", one())` is the length of an array that holds one nil.
    /// Multiplying the first length by the float 10 forces a float product, so
    /// the chunk halts at 1.0 only when those lengths stay 0 and 1.
    fn emit_exec_calls(
        mut self,
        witness: &super::plan::exec_calls::Witness,
    ) -> Result<FrontendIr, EmitError> {
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let none = local("$select.none")?;
        let one = local("$select.one")?;
        let zero = local("$select.zero")?;
        let single = local("$select.single")?;
        let lines = witness
            .lines
            .map(|span| self.line(span))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let array = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = TypeSchema::Callable {
            params: vec![],
            result: Box::new(array),
        };
        let closure = |body| {
            Expr::Closure(vm::compiler::ir::ClosureExpr {
                param_slots: vec![],
                capture_copies: vec![],
                body: Box::new(Expr::Block {
                    stmts: vec![],
                    expr: Box::new(body),
                }),
            })
        };
        let stmts = vec![
            bind(
                none,
                Some(callable.clone()),
                closure(pack_array(vec![])),
                lines[0],
            ),
            bind(
                one,
                Some(callable.clone()),
                closure(pack_array(vec![Expr::Null])),
                lines[1],
            ),
            bind(
                zero,
                Some(TypeSchema::Int),
                builtin(
                    BuiltinFunction::Len,
                    vec![Expr::LocalCall(none, vec![], vec![], None)],
                ),
                lines[2],
            ),
            bind(
                single,
                Some(TypeSchema::Int),
                builtin(
                    BuiltinFunction::Len,
                    vec![Expr::LocalCall(one, vec![], vec![], None)],
                ),
                lines[3],
            ),
            Stmt::Expr {
                expr: Expr::Add(
                    Box::new(Expr::Mul(
                        Box::new(Expr::Var(zero)),
                        Box::new(Expr::Float(10.0)),
                    )),
                    Box::new(Expr::Var(single)),
                ),
                line: lines[4],
            },
        ];
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    /// A guest error is the completion `[false, message]`. Success is
    /// `[true, ...values]`. The chunk's `if` reads the tag; it does not catch
    /// a `VmError`, so fuel, cancellation and a host fault still abort.
    fn emit_protected_call(
        mut self,
        witness: &super::plan::protected_call::Witness,
    ) -> Result<FrontendIr, EmitError> {
        use super::plan::protected_call::Witness;
        let mut local = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|error| EmitError::Builder(error.message))
        };
        let array = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let callable = |params: Vec<TypeSchema>| TypeSchema::Callable {
            params,
            result: Box::new(array.clone()),
        };
        let closure = |params, body| {
            Expr::Closure(vm::compiler::ir::ClosureExpr {
                param_slots: params,
                capture_copies: vec![],
                body: Box::new(Expr::Block {
                    stmts: vec![],
                    expr: Box::new(body),
                }),
            })
        };
        let get = |packet, index| {
            builtin(
                BuiltinFunction::Get,
                vec![Expr::Var(packet), Expr::Int(index)],
            )
        };
        let ok_is_true = |ok| Expr::Eq(Box::new(Expr::Var(ok)), Box::new(Expr::Bool(true)));
        let branch = |ok, then_expr, else_expr, line| Stmt::IfElse {
            condition: ok_is_true(ok),
            then_branch: vec![Stmt::Expr {
                expr: then_expr,
                line,
            }],
            else_branch: vec![Stmt::Expr {
                expr: else_expr,
                line,
            }],
            line,
        };
        let stmts = match witness {
            Witness::Success(witness) => {
                let callee = local("$pcall.callee")?;
                let packet = local("$pcall.packet")?;
                let ok = local("$pcall.ok")?;
                let a = local("$pcall.a")?;
                let b = local("$pcall.b")?;
                let lines = witness
                    .lines
                    .map(|span| self.line(span))
                    .into_iter()
                    .collect::<Result<Vec<_>, _>>()?;
                vec![
                    bind(
                        callee,
                        Some(callable(vec![])),
                        closure(
                            vec![],
                            pack_array(vec![Expr::Bool(true), Expr::Float(7.0), Expr::Float(9.0)]),
                        ),
                        lines[0],
                    ),
                    bind(
                        packet,
                        Some(array.clone()),
                        Expr::LocalCall(callee, vec![], vec![], None),
                        lines[1],
                    ),
                    bind(ok, Some(TypeSchema::Bool), get(packet, 0), lines[1]),
                    bind(a, Some(TypeSchema::Float), get(packet, 1), lines[1]),
                    bind(b, Some(TypeSchema::Float), get(packet, 2), lines[1]),
                    branch(
                        ok,
                        Expr::Add(Box::new(Expr::Var(a)), Box::new(Expr::Var(b))),
                        Expr::Float(0.0),
                        lines[2],
                    ),
                ]
            }
            Witness::GuestError(witness) => {
                let callee = local("$pcall.callee")?;
                let packet = local("$pcall.packet")?;
                let ok = local("$pcall.ok")?;
                let message = local("$pcall.message")?;
                let lines = witness
                    .lines
                    .map(|span| self.line(span))
                    .into_iter()
                    .collect::<Result<Vec<_>, _>>()?;
                vec![
                    bind(
                        callee,
                        Some(callable(vec![])),
                        closure(
                            vec![],
                            pack_array(vec![Expr::Bool(false), Expr::String("guest".to_string())]),
                        ),
                        lines[0],
                    ),
                    bind(
                        packet,
                        Some(array.clone()),
                        Expr::LocalCall(callee, vec![], vec![], None),
                        lines[1],
                    ),
                    bind(ok, Some(TypeSchema::Bool), get(packet, 0), lines[1]),
                    bind(message, Some(TypeSchema::String), get(packet, 1), lines[1]),
                    branch(
                        ok,
                        Expr::String("ok".to_string()),
                        Expr::Var(message),
                        lines[2],
                    ),
                ]
            }
            Witness::Xpcall(witness) => {
                let handler = local("$xpcall.handler")?;
                let param = local("$xpcall.message")?;
                let callee = local("$xpcall.callee")?;
                let packet = local("$xpcall.packet")?;
                let ok = local("$xpcall.ok")?;
                let message = local("$xpcall.raw")?;
                let lines = witness
                    .lines
                    .map(|span| self.line(span))
                    .into_iter()
                    .collect::<Result<Vec<_>, _>>()?;
                vec![
                    bind(
                        handler,
                        Some(TypeSchema::Callable {
                            params: vec![TypeSchema::String],
                            result: Box::new(TypeSchema::Float),
                        }),
                        closure(vec![param], Expr::Float(41.0)),
                        lines[0],
                    ),
                    bind(
                        callee,
                        Some(callable(vec![])),
                        closure(
                            vec![],
                            pack_array(vec![Expr::Bool(false), Expr::String("guest".to_string())]),
                        ),
                        lines[1],
                    ),
                    bind(
                        packet,
                        Some(array),
                        Expr::LocalCall(callee, vec![], vec![], None),
                        lines[2],
                    ),
                    bind(ok, Some(TypeSchema::Bool), get(packet, 0), lines[2]),
                    bind(message, Some(TypeSchema::String), get(packet, 1), lines[2]),
                    branch(
                        ok,
                        Expr::Float(0.0),
                        Expr::LocalCall(handler, vec![], vec![Expr::Var(message)], None),
                        lines[3],
                    ),
                ]
            }
        };
        self.instructions = stmts.len() as u32;
        self.stmts.extend(stmts);
        self.finish()
    }

    fn finish(mut self) -> Result<FrontendIr, EmitError> {
        let mut ir = self.builder.finish(std::mem::take(&mut self.stmts));
        for decl in &mut ir.functions {
            if let Some(import) = self.imports.iter().find(|import| import.name == decl.name) {
                decl.return_type = coarse_value_type(&import.return_type);
                decl.return_schema = None;
            }
        }
        if !matches!(self.plan.callable(), Some(CallablePlan::FloatProducer(_)))
            && self.instructions != self.plan.budget().instructions
        {
            return Err(EmitError::BudgetMismatch {
                counter: "instructions",
                planned: self.plan.budget().instructions,
                actual: self.instructions,
            });
        }
        let locals = u32::try_from(ir.locals).unwrap_or(u32::MAX);
        if locals != self.plan.budget().locals {
            return Err(EmitError::BudgetMismatch {
                counter: "locals",
                planned: self.plan.budget().locals,
                actual: locals,
            });
        }
        Ok(ir)
    }

    fn emit_producer(mut self, plan: &Producer) -> Result<FrontendIr, EmitError> {
        let line = self.line(plan.span)?;
        const NAME: &str = "__strict_float_producer";
        self.builder
            .declare_function(NAME, Some(2))
            .map_err(|e| EmitError::Builder(e.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let params = plan
            .params
            .map(|p| self.declare_slot(p))
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?;
        let lexical = self.declare_slot(plan.binding)?;
        self.stmts
            .push(bind(lexical, None, Expr::FunctionRef(index, vec![]), line));
        let schema = TypeSchema::ArrayTuple(vec![TypeSchema::Float; plan.width]);
        let root = self.producer_body(&plan.body, lexical, &schema)?;
        self.stmts.extend(root);
        let result = self.terminal(&plan.result, &mut |_, value| {
            Ok(Expr::String(value.clone()))
        })?;
        let result = self.call_expr(self.call(plan.finish)?, vec![result], None)?;
        self.stmts.push(Stmt::Expr {
            expr: result,
            line: self.line(plan.finish_span)?,
        });
        let mut body_stmts = Vec::new();
        for (span, id, value) in &plan.callee.0 {
            body_stmts.push(bind(
                self.declare_slot(*id)?,
                Some(TypeSchema::Float),
                self.float(value)?,
                self.line(*span)?,
            ));
        }
        // Declare the merge carrier before either branch. Each leaf returns
        // a separately declared carrier of exactly the same TupleW schema.
        let merge = self.producer_slot()?;
        let body_expr = self.terminal(&plan.callee.1, &mut |this, values| {
            let mut stmts = Vec::with_capacity(values.len() + 1);
            let mut prefix = Vec::with_capacity(plan.width);
            for (i, value) in values.iter().enumerate() {
                let slot = this.producer_slot()?;
                stmts.push(bind(
                    slot,
                    Some(TypeSchema::Float),
                    this.float(value)?,
                    line,
                ));
                if i < plan.width {
                    prefix.push(Expr::Var(slot));
                }
            }
            let carrier = this.producer_slot()?;
            stmts.push(bind(
                carrier,
                Some(schema.clone()),
                pack_array(prefix),
                line,
            ));
            Ok(Expr::Block {
                stmts,
                expr: Box::new(Expr::Var(carrier)),
            })
        })?;
        body_stmts.push(bind(merge, Some(schema.clone()), body_expr, line));
        let implementation = FunctionImpl {
            param_slots: params,
            capture_copies: vec![],
            body_stmts,
            body_expr: Expr::Var(merge),
            body_expr_line: line,
        };
        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(TypeSchema::Float); 2];
        decl.return_type = ValueType::Array;
        decl.return_schema = Some(schema);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn emit_userdata_callable(
        mut self,
        plan: &UserdataCallable,
        exit: UserdataExit<'_>,
    ) -> Result<FrontendIr, EmitError> {
        let name = match exit {
            UserdataExit::Bool(_) => "__strict_userdata_bool",
            UserdataExit::Normal(_) => "__strict_userdata_completion",
            UserdataExit::Protected(_) => "__strict_userdata_result",
            UserdataExit::Finalizer(..) => "__strict_userdata_finalizer",
        };
        self.builder
            .declare_function(name, Some(1))
            .map_err(|e| EmitError::Builder(e.message))?;
        let index = self
            .builder
            .function_index(name)
            .ok_or_else(|| EmitError::Builder(name.into()))?;
        let lexical = self.declare_slot(plan.binding)?;
        let param = self.declare_slot(plan.param)?;
        let line = self.line(plan.finish_span)?;
        self.stmts.push(bind(
            lexical,
            None,
            Expr::FunctionRef(index, vec![]),
            self.line(plan.declaration)?,
        ));
        self.instructions += 2;
        let mut invoke = || -> Result<Expr, EmitError> {
            let staged = self
                .builder
                .alloc_local_named("__userdata_arg")
                .map_err(|e| EmitError::Builder(e.message))?;
            self.stmts.push(bind(
                staged,
                Some(TypeSchema::Float),
                binding_literal(plan.caller),
                line,
            ));
            Ok(Expr::LocalCall(
                lexical,
                vec![],
                vec![Expr::Var(staged)],
                None,
            ))
        };
        match exit {
            UserdataExit::Bool(finish) => {
                let result = invoke()?;
                let expr = self.call_expr(self.call(finish)?, vec![result], None)?;
                self.stmts.push(Stmt::Expr { expr, line });
                self.instructions += 1;
            }
            UserdataExit::Normal(normal) => {
                let result = invoke()?;
                let decoder = match normal.completion {
                    Completion::Zero => CompletionDecoder::Zero,
                    Completion::FalseBytes { len, .. } => CompletionDecoder::Pair {
                        status: CompletionStatus::Normal,
                        len,
                    },
                };
                self.emit_completion_decoder(result, decoder, line)?;
            }
            UserdataExit::Protected(CallableResult::ErrBytes { len, .. }) => {
                let result = invoke()?;
                self.emit_completion_decoder(
                    result,
                    CompletionDecoder::Pair {
                        status: CompletionStatus::Error,
                        len: *len,
                    },
                    line,
                )?;
            }
            UserdataExit::Finalizer(_, install) => {
                self.emit_block(&install.setup)?;
                let expr = self.call_expr(
                    self.call(install.write)?,
                    vec![
                        binding_literal(plan.caller),
                        Expr::Var(self.binding_slot(install.metatable)?),
                        Expr::Var(lexical),
                    ],
                    None,
                )?;
                self.push_ignored(expr, self.line(install.write_span)?)?;
                let retained_metatable = if let Some((keep, span)) = install.retained_metatable {
                    // The source declares an uninitialized local. Its first and only
                    // assignment is dominated by installation, so no nil store is needed.
                    let slot = self.declare_slot(keep)?;
                    self.stmts.push(bind(
                        slot,
                        None,
                        Expr::Var(self.binding_slot(install.metatable)?),
                        self.line(span)?,
                    ));
                    self.instructions += 1;
                    Some(slot)
                } else {
                    None
                };
                if let Some(setup) = &install.shared_table {
                    self.emit_block(setup)?;
                }
                if let Some(publish) = &install.publish {
                    let line = self.line(publish.span)?;
                    let count = self
                        .builder
                        .alloc_local_named("__published_count")
                        .map_err(|e| EmitError::Builder(e.message))?;
                    let expr = self.call_expr(
                        self.call(publish.call)?,
                        vec![binding_literal(plan.caller)],
                        None,
                    )?;
                    self.stmts
                        .push(bind(count, Some(TypeSchema::Float), expr, line));
                    self.stmts.push(require(
                        Expr::Eq(Box::new(Expr::Var(count)), Box::new(Expr::Float(1.0))),
                        line,
                    ));
                    self.instructions += 2;
                    if let Some(handoff) = &publish.handoff {
                        let expr = self.call_expr(
                            self.call(handoff.call)?,
                            vec![binding_literal(plan.caller)],
                            None,
                        )?;
                        self.push_ignored(expr, self.line(handoff.span)?)?;
                        self.instructions += 1;
                        if let Some(invoke) = &handoff.invoke {
                            let line = self.line(invoke.span)?;
                            let callable = self
                                .builder
                                .alloc_local_named("__rooted_finalizer")
                                .map_err(|e| EmitError::Builder(e.message))?;
                            let result = self
                                .builder
                                .alloc_local_named(if invoke.complete.is_some() {
                                    "__finalizer_result"
                                } else {
                                    "__finalizer_discard"
                                })
                                .map_err(|e| EmitError::Builder(e.message))?;
                            let expr = self.call_expr(
                                self.call(invoke.issue)?,
                                vec![binding_literal(plan.caller)],
                                None,
                            )?;
                            self.stmts.push(bind(
                                callable,
                                Some(TypeSchema::Callable {
                                    params: vec![TypeSchema::Float],
                                    result: Box::new(TypeSchema::Bytes),
                                }),
                                expr,
                                line,
                            ));
                            self.stmts.push(bind(
                                result,
                                Some(TypeSchema::Bytes),
                                Expr::LocalCall(
                                    callable,
                                    vec![],
                                    vec![binding_literal(plan.caller)],
                                    None,
                                ),
                                line,
                            ));
                            self.instructions += 2;
                            if let Some(complete) = &invoke.complete {
                                let expr = self.call_expr(
                                    self.call(complete.call)?,
                                    vec![binding_literal(plan.caller), Expr::Var(result)],
                                    None,
                                )?;
                                self.push_ignored(expr, self.line(complete.span)?)?;
                                self.instructions += 1;
                                if let Some(retire) = &complete.retire {
                                    let expr = self.call_expr(
                                        self.call(retire.call)?,
                                        vec![binding_literal(plan.caller)],
                                        None,
                                    )?;
                                    self.push_ignored(expr, self.line(retire.span)?)?;
                                    self.instructions += 1;
                                    if let Some((call, span)) = retire.collect {
                                        let expr = self.call_expr(
                                            self.call(call)?,
                                            vec![pack_array(
                                                retained_metatable
                                                    .into_iter()
                                                    .map(Expr::Var)
                                                    .collect(),
                                            )],
                                            None,
                                        )?;
                                        self.push_ignored(expr, self.line(span)?)?;
                                        self.instructions += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some((call, span)) = install.read_metatable {
                    let keep = retained_metatable.ok_or(EmitError::TargetShapeMismatch(
                        "sealed read requires retained metatable",
                    ))?;
                    let expr = self.call_expr(
                        self.call(call)?,
                        vec![Expr::Var(keep), Expr::Float(1.0)],
                        None,
                    )?;
                    self.stmts.push(Stmt::Expr {
                        expr,
                        line: self.line(span)?,
                    });
                    self.instructions += 1;
                }
                if let Some(fresh) = &install.fresh {
                    let keep = retained_metatable.ok_or(EmitError::TargetShapeMismatch(
                        "sealed fresh requires retained metatable",
                    ))?;
                    let alloc = self.call_expr(
                        self.call(fresh.alloc.0)?,
                        vec![
                            Expr::Var(keep),
                            Expr::Float(1.0),
                            binding_literal(fresh.local),
                        ],
                        None,
                    )?;
                    let fresh_slot = self.declare_slot(fresh.local)?;
                    self.stmts.push(bind(
                        fresh_slot,
                        Some(TypeSchema::Null),
                        alloc,
                        self.line(fresh.alloc.1)?,
                    ));
                    self.instructions += 1;
                    let clear = self.call_expr(
                        self.call(fresh.clear.0)?,
                        vec![Expr::Var(keep), Expr::Float(1.0)],
                        None,
                    )?;
                    self.push_ignored(clear, self.line(fresh.clear.1)?)?;
                    self.instructions += 1;
                    let count = self
                        .builder
                        .alloc_local_named("__fresh_published_count")
                        .map_err(|e| EmitError::Builder(e.message))?;
                    let select = self.call_expr(
                        self.call(fresh.select.0)?,
                        vec![binding_literal(fresh.local)],
                        None,
                    )?;
                    let line = self.line(fresh.select.1)?;
                    self.stmts
                        .push(bind(count, Some(TypeSchema::Float), select, line));
                    self.stmts.push(require(
                        Expr::Eq(Box::new(Expr::Var(count)), Box::new(Expr::Float(1.0))),
                        line,
                    ));
                    self.instructions += 2;
                    if let Some((call, span)) = fresh.handoff {
                        let expr = self.call_expr(
                            self.call(call)?,
                            vec![binding_literal(fresh.local)],
                            None,
                        )?;
                        self.push_ignored(expr, self.line(span)?)?;
                        self.instructions += 1;
                    }
                    if let Some((call, span)) = fresh.invoke {
                        let line = self.line(span)?;
                        let callable = self
                            .builder
                            .alloc_local_named("__fresh_finalizer")
                            .map_err(|e| EmitError::Builder(e.message))?;
                        let discard = self
                            .builder
                            .alloc_local_named("__fresh_dispatch_discard")
                            .map_err(|e| EmitError::Builder(e.message))?;
                        let expr = self.call_expr(
                            self.call(call)?,
                            vec![binding_literal(fresh.local)],
                            None,
                        )?;
                        self.stmts.push(bind(
                            callable,
                            Some(TypeSchema::Callable {
                                params: vec![TypeSchema::Float],
                                result: Box::new(TypeSchema::Bytes),
                            }),
                            expr,
                            line,
                        ));
                        self.stmts.push(bind(
                            discard,
                            Some(TypeSchema::Bytes),
                            Expr::LocalCall(
                                callable,
                                vec![],
                                vec![binding_literal(fresh.local)],
                                None,
                            ),
                            line,
                        ));
                        self.instructions += 2;
                        // The sealed completion consumes the dispatch result
                        // by name, exactly like the first round. It is the last
                        // guest statement, so the shared discard slot is free.
                        if let Some((complete, span)) = fresh.complete {
                            let expr = self.call_expr(
                                self.call(complete)?,
                                vec![binding_literal(fresh.local), Expr::Var(discard)],
                                None,
                            )?;
                            self.push_ignored(expr, self.line(span)?)?;
                            self.instructions += 1;
                            // The fourth marker retires the fresh owner root
                            // frame after the sealed completion. It reuses the
                            // shared ignored slot, so no local or binding is
                            // created here.
                            if let Some((retire, retire_span)) = fresh.retire {
                                let expr = self.call_expr(
                                    self.call(retire)?,
                                    vec![binding_literal(fresh.local)],
                                    None,
                                )?;
                                self.push_ignored(expr, self.line(retire_span)?)?;
                                self.instructions += 1;
                                // The fifth group clears the second round's
                                // back edge and runs one ordinary collection
                                // on the same retained metatable root the
                                // first-round reclaim already packs.
                                if let Some(reclaim) = &fresh.reclaim {
                                    let clear = self.call_expr(
                                        self.call(reclaim.clear.0)?,
                                        vec![Expr::Var(keep), Expr::Float(1.0)],
                                        None,
                                    )?;
                                    self.push_ignored(clear, self.line(reclaim.clear.1)?)?;
                                    self.instructions += 1;
                                    let expr = self.call_expr(
                                        self.call(reclaim.collect.0)?,
                                        vec![pack_array(vec![Expr::Var(keep)])],
                                        None,
                                    )?;
                                    self.push_ignored(expr, self.line(reclaim.collect.1)?)?;
                                    self.instructions += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        let root_stmts = std::mem::take(&mut self.stmts);
        self.emit_block(&plan.child_setup)?;
        let table = self.binding_slot(plan.table)?;
        let store = self.call_expr(
            self.call(plan.store)?,
            vec![
                Expr::Var(table),
                Expr::Float(plan.key),
                self.userdata_operand(plan.stored)?,
            ],
            None,
        )?;
        let ignored = self
            .builder
            .alloc_local_named("__userdata_store_result")
            .map_err(|e| EmitError::Builder(e.message))?;
        self.stmts
            .push(bind(ignored, None, store, self.line(plan.store_span)?));
        let body_expr = self.call_expr(
            self.call(plan.compare)?,
            vec![
                Expr::Var(table),
                Expr::Float(plan.key),
                self.userdata_operand(UserdataOperand::UserdataParam(plan.param))?,
            ],
            None,
        )?;
        self.instructions += 2;
        let (body_expr, body_expr_line, return_type, return_schema) = match exit {
            UserdataExit::Bool(_) => (
                body_expr,
                self.line(plan.compare_span)?,
                ValueType::Bool,
                TypeSchema::Bool,
            ),
            UserdataExit::Normal(normal) => {
                self.stmts
                    .push(require(body_expr, self.line(normal.assert_span)?));
                let bytes = match &normal.completion {
                    Completion::Zero => vec![0, 1, 0],
                    Completion::FalseBytes { payload, len } => {
                        CompletionStatus::Normal.pair(*len, payload)
                    }
                };
                self.instructions += 1;
                (
                    Expr::Bytes(bytes),
                    self.line(normal.return_span)?,
                    ValueType::Bytes,
                    TypeSchema::Bytes,
                )
            }
            UserdataExit::Protected(CallableResult::ErrBytes {
                payload,
                len,
                assert_span,
                error_span,
            })
            | UserdataExit::Finalizer(
                CallableResult::ErrBytes {
                    payload,
                    len,
                    assert_span,
                    error_span,
                },
                _,
            ) => {
                self.stmts
                    .push(require(body_expr, self.line(*assert_span)?));
                self.instructions += 1;
                if let UserdataExit::Finalizer(_, install) = exit
                    && let Some((getter, span)) = install.child_metatable_write
                {
                    let arg = self.userdata_operand(UserdataOperand::UserdataParam(plan.param))?;
                    let metatable = self.call_expr(self.call(getter)?, vec![arg.clone()], None)?;
                    let write = self.call_expr(
                        self.call(plan.store)?,
                        vec![metatable, Expr::Float(1.0), arg],
                        None,
                    )?;
                    self.stmts
                        .push(bind(ignored, None, write, self.line(span)?));
                    self.instructions += 1;
                }
                if let UserdataExit::Finalizer(_, install) = exit
                    && let Some(option) = &install.run_control
                {
                    let line = self.line(option.span())?;
                    let expr = self.emit_expr(option)?;
                    let discarded = self
                        .builder
                        .alloc_local_named("__finalizer_run_control_result")
                        .map_err(|e| EmitError::Builder(e.message))?;
                    self.stmts.push(bind(discarded, None, expr, line));
                    self.instructions += 1;
                }
                // The source error is an ordinary typed return. Faults in the
                // setup or identity assertion are never converted to Results.
                (
                    Expr::Bytes(CompletionStatus::Error.pair(*len, payload)),
                    self.line(*error_span)?,
                    ValueType::Bytes,
                    TypeSchema::Bytes,
                )
            }
        };
        let implementation = FunctionImpl {
            param_slots: vec![param],
            capture_copies: vec![],
            body_stmts: std::mem::replace(&mut self.stmts, root_stmts),
            body_expr,
            body_expr_line,
        };
        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(TypeSchema::Float)];
        decl.return_type = return_type;
        decl.return_schema = Some(return_schema);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    /// Emits the sealed allocation suffix after the ordinary prefix.
    ///
    /// The private constructor receives the compiler-owned packed root packet.
    /// The issued result is installed in its one source slot, the immediate
    /// numeric `SetEdge(1.0, value)` stores back into that same slot so no
    /// guest result is left behind, and the terminal decimal return observes
    /// the value. Nothing between the constructor and that write can collect:
    /// the only calls here are those three records, in plan order.
    fn emit_allocation_safepoint(
        mut self,
        plan: &AllocationSafepoint,
    ) -> Result<FrontendIr, EmitError> {
        // The sealed plan chunk is exactly the ordinary prefix; the tail's
        // three checked calls are emitted below from their own records.
        self.emit_block(self.plan.chunk())?;

        let line = self.line(plan.local_span)?;
        let array_schema = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let slot = self.declare_slot(plan.binding)?;
        let roots_slot = self
            .builder
            .alloc_local_named("$lua.safepoint.roots")
            .map_err(|error| EmitError::Builder(error.message))?;
        let roots = plan
            .roots
            .iter()
            .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
            .collect::<Result<Vec<_>, EmitError>>()?;
        self.stmts.push(bind(
            roots_slot,
            Some(array_schema),
            pack_array(roots),
            line,
        ));
        self.instructions = self.instructions.saturating_add(1);

        let alloc = self.call_expr(self.call(plan.alloc)?, vec![Expr::Var(roots_slot)], None)?;
        self.stmts.push(bind(slot, None, alloc, line));
        // The declaration and the expanded constructor's setup instruction,
        // matching the planner's charge for a numeric list constructor.
        self.instructions = self.instructions.saturating_add(2);

        let edge = self.call_expr(
            self.call(plan.edge)?,
            vec![Expr::Var(slot), Expr::Float(1.0), Expr::Float(plan.value)],
            None,
        )?;
        self.stmts.push(Stmt::Assign {
            kind: AssignmentKind::Set,
            index: slot,
            expr: edge,
            line: self.line(plan.field_span)?,
        });
        self.instructions = self.instructions.saturating_add(1);

        let finish = self.call_expr(
            self.call(plan.finish)?,
            vec![Expr::Float(plan.return_value)],
            None,
        )?;
        self.stmts.push(Stmt::Expr {
            expr: finish,
            line: self.line(plan.return_span)?,
        });
        self.instructions = self.instructions.saturating_add(1);
        self.finish()
    }

    fn emit_zero_arg_collect(mut self, plan: &ZeroArgCollect) -> Result<FrontendIr, EmitError> {
        let line = self.line(plan.declaration)?;
        const NAME: &str = "__strict_zero_arg_collect";
        self.builder
            .declare_function(NAME, Some(1))
            .map_err(|error| EmitError::Builder(error.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let array_schema = TypeSchema::Array(Box::new(TypeSchema::Unknown));

        // The caller keeps its lexical function binding and packs the exact
        // visible caller table slots into one internal array argument.
        let lexical = self.declare_slot(plan.lexical)?;
        self.stmts
            .push(bind(lexical, None, Expr::FunctionRef(index, vec![]), line));
        let roots_slot = self
            .builder
            .alloc_local_named("$lua.collect.roots")
            .map_err(|error| EmitError::Builder(error.message))?;
        let roots = plan
            .roots
            .iter()
            .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
            .collect::<Result<Vec<_>, EmitError>>()?;
        self.stmts.push(bind(
            roots_slot,
            Some(array_schema.clone()),
            pack_array(roots),
            line,
        ));
        self.instructions += 2;

        // A genuine Core child call through the lexical binding. The child's
        // one parameter is the checked roots packet; its result is the finite
        // Float the guest observes.
        let result_slot = self
            .builder
            .alloc_local_named("$lua.collect.value")
            .map_err(|error| EmitError::Builder(error.message))?;
        self.stmts.push(bind(
            result_slot,
            Some(TypeSchema::Float),
            Expr::LocalCall(lexical, vec![], vec![Expr::Var(roots_slot)], None),
            line,
        ));
        let finish = self.call_expr(self.call(plan.finish)?, vec![Expr::Var(result_slot)], None)?;
        self.stmts.push(Stmt::Expr {
            expr: finish,
            line: self.line(plan.finish_span)?,
        });
        self.instructions += 2;

        // The child-owned body: ordinary collection on the packet directly,
        // then the finite decimal value.
        let param = self
            .builder
            .alloc_local_named("$lua.collect.roots.param")
            .map_err(|error| EmitError::Builder(error.message))?;
        let discard = self
            .builder
            .alloc_local_named("$lua.collect.discard")
            .map_err(|error| EmitError::Builder(error.message))?;
        let collect_line = self.line(plan.collect_span)?;
        // The validated site record is the one authoritative collect ID; the
        // seal already bound `plan.collect_call` to it above.
        let collect_call = self.site(plan.collect_site)?.call;
        let collect = self.call_expr(self.call(collect_call)?, vec![Expr::Var(param)], None)?;
        let implementation = FunctionImpl {
            param_slots: vec![param],
            capture_copies: vec![],
            body_stmts: vec![bind(discard, None, collect, collect_line)],
            body_expr: Expr::Float(plan.value),
            body_expr_line: self.line(plan.value_span)?,
        };
        self.instructions += 1;

        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(array_schema)];
        decl.return_type = ValueType::Float;
        decl.return_schema = Some(TypeSchema::Float);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn emit_lexical_table_result(
        mut self,
        plan: &LexicalTableResult,
    ) -> Result<FrontendIr, EmitError> {
        const NAME: &str = "__strict_lexical_table_result";
        self.builder
            .declare_function(NAME, Some(0))
            .map_err(|error| EmitError::Builder(error.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let schema = LexicalTableResult::schema();
        let lexical = self.declare_slot(plan.lexical())?;
        let result = self.declare_slot(plan.result())?;
        let table = self.declare_slot(plan.table())?;

        self.stmts.push(bind(
            lexical,
            None,
            Expr::FunctionRef(index, vec![]),
            self.line(plan.declaration())?,
        ));
        self.stmts.push(bind(
            result,
            Some(schema.clone()),
            Expr::LocalCall(lexical, vec![], vec![], None),
            self.line(plan.initializer())?,
        ));
        let caller_collect = self.emit_site(plan.caller_collect)?;
        self.push_ignored(
            caller_collect,
            self.line(self.site(plan.caller_collect)?.span)?,
        )?;
        let read = self.call_expr(
            self.call(plan.read)?,
            vec![Expr::Var(result), Expr::Float(1.0)],
            None,
        )?;
        let finish = self.call_expr(self.call(plan.finish)?, vec![read], None)?;
        self.stmts.push(Stmt::Expr {
            expr: finish,
            line: self.line(self.call(plan.finish)?.span)?,
        });
        self.instructions += 4;

        // There are no pre-existing table roots. The allocation host issues
        // this carrier and accounts for it as the pulse's own extra root.
        // Over an ordinary published tail the owner instead keeps the late
        // allocation out of the pending dead suffix; the explicit child
        // collect drains that tail before installing its fresh packet.
        let alloc = self.call_expr(self.call(plan.allocation)?, vec![pack_array(vec![])], None)?;
        let edge = self.call_expr(
            self.call(plan.edge)?,
            vec![
                Expr::Var(table),
                Expr::Float(1.0),
                Expr::Float(plan.value()),
            ],
            None,
        )?;
        let child_collect = self.emit_site(plan.child_collect)?;
        let discard = self
            .builder
            .alloc_local_named("$lua.child.collect.discard")
            .map_err(|error| EmitError::Builder(error.message))?;
        let implementation = FunctionImpl {
            param_slots: vec![],
            capture_copies: vec![],
            body_stmts: vec![
                bind(
                    table,
                    Some(schema.clone()),
                    alloc,
                    self.line(self.call(plan.allocation)?.span)?,
                ),
                bind(discard, None, edge, self.line(plan.field())?),
                Stmt::Assign {
                    kind: AssignmentKind::Set,
                    index: discard,
                    expr: child_collect,
                    line: self.line(self.site(plan.child_collect)?.span)?,
                },
            ],
            body_expr: Expr::Var(self.binding_slot(plan.returned())?),
            body_expr_line: self.line(plan.child_return())?,
        };
        self.instructions += 3;

        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.return_type = ValueType::Array;
        decl.return_schema = Some(schema);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn emit_parallel_assignment(
        mut self,
        plan: &assignment::ParallelAssignmentGc,
    ) -> Result<FrontendIr, EmitError> {
        const NAME: &str = "__strict_parallel_assignment_gc";
        self.builder
            .declare_function(NAME, Some(plan.params.len() as u8))
            .map_err(|error| EmitError::Builder(error.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let carrier = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let mut slots = std::collections::HashMap::new();
        let param_slots = plan
            .params
            .iter()
            .map(|&slot| self.assignment_slot(&mut slots, slot))
            .collect::<Result<_, _>>()?;
        for action in &plan.caller {
            let stmt = self.assignment_action(&mut slots, action, index, &carrier)?;
            self.stmts.push(stmt);
        }
        let body_stmts = plan
            .child
            .iter()
            .map(|action| self.assignment_action(&mut slots, action, index, &carrier))
            .collect::<Result<_, _>>()?;
        let implementation = FunctionImpl {
            param_slots,
            capture_copies: vec![],
            body_stmts,
            body_expr: Expr::Var(assignment_lookup(&slots, plan.returned.1)?),
            body_expr_line: self.line(plan.returned.0)?,
        };
        let mut ir = self.finish()?;
        let declaration = &mut ir.functions[index as usize];
        declaration.arg_schemas = vec![Some(carrier.clone()); plan.params.len()];
        declaration.return_type = ValueType::Array;
        declaration.return_schema = Some(carrier);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn assignment_slot(
        &mut self,
        slots: &mut std::collections::HashMap<assignment::Slot, LocalSlot>,
        slot: assignment::Slot,
    ) -> Result<LocalSlot, EmitError> {
        use assignment::Slot::*;
        if let Some(&index) = slots.get(&slot) {
            return Ok(index);
        }
        let index = match slot {
            Local(id) | Before(id) => self.declare_slot(id)?,
            // The certified versions denote different values, but the same
            // physical lexical slot on opposite sides of the local commit.
            After(id) => assignment_lookup(slots, Before(id))?,
            _ => self
                .builder
                .alloc_local_named(&format!("$lua.assignment.{slot:?}"))
                .map_err(|error| EmitError::Builder(error.message))?,
        };
        slots.insert(slot, index);
        Ok(index)
    }

    fn assignment_action(
        &mut self,
        slots: &mut std::collections::HashMap<assignment::Slot, LocalSlot>,
        action: &assignment::Action,
        function: u16,
        carrier: &TypeSchema,
    ) -> Result<Stmt, EmitError> {
        use assignment::Effect::*;
        let line = self.line(action.0)?;
        self.instructions += 1;
        Ok(match &action.1 {
            Closure(slot) => bind(
                self.assignment_slot(slots, *slot)?,
                None,
                Expr::FunctionRef(function, vec![]),
                line,
            ),
            Table(slot, value) => {
                let expr = self.assignment_value(slots, value)?;
                bind(
                    self.assignment_slot(slots, *slot)?,
                    Some(carrier.clone()),
                    expr,
                    line,
                )
            }
            Rebind(slot, value) | Discard(slot, value) => {
                let expr = self.assignment_value(slots, value)?;
                let first_discard = matches!(&action.1, Discard(..)) && !slots.contains_key(slot);
                let index = self.assignment_slot(slots, *slot)?;
                if first_discard {
                    bind(index, None, expr, line)
                } else {
                    Stmt::Assign {
                        kind: AssignmentKind::Set,
                        index,
                        expr,
                        line,
                    }
                }
            }
            Finish(value) => Stmt::Expr {
                expr: self.assignment_value(slots, value)?,
                line,
            },
        })
    }

    fn assignment_value(
        &mut self,
        slots: &std::collections::HashMap<assignment::Slot, LocalSlot>,
        value: &assignment::ValuePlan,
    ) -> Result<Expr, EmitError> {
        use assignment::ValuePlan::*;
        let var = |slot| assignment_lookup(slots, slot).map(Expr::Var);
        Ok(match value {
            Read(slot) => var(*slot)?,
            Integer(n) => Expr::Float(f64::from(*n)),
            Text(text) => Expr::String((*text).into()),
            Packet(roots) => pack_array(roots.iter().copied().map(var).collect::<Result<_, _>>()?),
            Host(call, args) => {
                let args = args
                    .iter()
                    .map(|v| self.assignment_value(slots, v))
                    .collect::<Result<_, _>>()?;
                return self.call_expr(self.call(*call)?, args, None);
            }
            Add(left, right) => Expr::Add(
                Box::new(self.assignment_value(slots, left)?),
                Box::new(self.assignment_value(slots, right)?),
            ),
            Invoke(callee, args) => Expr::LocalCall(
                assignment_lookup(slots, *callee)?,
                vec![],
                args.iter().copied().map(var).collect::<Result<_, _>>()?,
                None,
            ),
        })
    }

    fn emit_running_call_gc(mut self, plan: &RunningCallGc) -> Result<FrontendIr, EmitError> {
        const NAME: &str = "__strict_running_call_gc";
        self.builder
            .declare_function(NAME, Some(4))
            .map_err(|error| EmitError::Builder(error.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let schema = TypeSchema::Array(Box::new(TypeSchema::Unknown));
        let mut slots = std::collections::HashMap::new();
        for slot in plan.params {
            self.running_call_slot(&mut slots, slot)?;
        }
        for action in &plan.caller {
            let stmt = self.running_call_action(&mut slots, action, index, &schema)?;
            self.stmts.push(stmt);
        }
        let finish = self.running_call_operand(&slots, &plan.finish)?;
        self.stmts.push(Stmt::Expr {
            expr: finish,
            line: self.line(plan.finish_span)?,
        });
        self.instructions += 1;
        let body_stmts = plan
            .callee
            .iter()
            .map(|action| self.running_call_action(&mut slots, action, index, &schema))
            .collect::<Result<Vec<_>, _>>()?;
        let slot = |key| {
            slots
                .get(&key)
                .copied()
                .ok_or_else(|| EmitError::Builder(format!("missing running-call slot {key:?}")))
        };
        let implementation = FunctionImpl {
            param_slots: plan
                .params
                .into_iter()
                .map(slot)
                .collect::<Result<_, _>>()?,
            capture_copies: vec![],
            body_stmts,
            body_expr: Expr::Var(slot(plan.returned)?),
            body_expr_line: self.line(plan.return_span)?,
        };
        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(schema.clone()); 4];
        decl.return_type = ValueType::Array;
        decl.return_schema = Some(schema);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn running_call_slot(
        &mut self,
        slots: &mut std::collections::HashMap<Slot, LocalSlot>,
        slot: Slot,
    ) -> Result<LocalSlot, EmitError> {
        if let Some(&index) = slots.get(&slot) {
            return Ok(index);
        }
        let index = match slot {
            Slot::Source(binding) => self.declare_slot(binding)?,
            _ => self
                .builder
                .alloc_local_named(&format!("$lua.running_call.{slot:?}"))
                .map_err(|error| EmitError::Builder(error.message))?,
        };
        slots.insert(slot, index);
        Ok(index)
    }

    fn running_call_action(
        &mut self,
        slots: &mut std::collections::HashMap<Slot, LocalSlot>,
        action: &Action,
        function: u16,
        schema: &TypeSchema,
    ) -> Result<Stmt, EmitError> {
        self.instructions += 1;
        match action {
            Action::Closure { slot, at } => Ok(bind(
                self.running_call_slot(slots, *slot)?,
                None,
                Expr::FunctionRef(function, vec![]),
                self.line(*at)?,
            )),
            Action::Bind {
                slot,
                at,
                value,
                table,
            } => {
                let value = self.running_call_operand(slots, value)?;
                let existing = slots.get(slot).copied();
                let index = self.running_call_slot(slots, *slot)?;
                let line = self.line(*at)?;
                if existing.is_some() {
                    Ok(Stmt::Assign {
                        kind: AssignmentKind::Set,
                        index,
                        expr: value,
                        line,
                    })
                } else {
                    Ok(bind(index, table.then_some(schema.clone()), value, line))
                }
            }
        }
    }

    fn running_call_operand(
        &mut self,
        slots: &std::collections::HashMap<Slot, LocalSlot>,
        value: &Operand,
    ) -> Result<Expr, EmitError> {
        let lookup = |key| {
            slots
                .get(&key)
                .copied()
                .ok_or_else(|| EmitError::Builder(format!("missing running-call operand {key:?}")))
        };
        let var = |key| lookup(key).map(Expr::Var);
        match value {
            Operand::Local(slot) => var(*slot),
            Operand::Integer(n) => Ok(Expr::Float(f64::from(*n))),
            Operand::String(text) => Ok(Expr::String((*text).into())),
            Operand::Packet(roots) => Ok(pack_array(
                roots.iter().copied().map(var).collect::<Result<_, _>>()?,
            )),
            Operand::Sum(values) => {
                let mut terms = values.iter();
                let first = terms
                    .next()
                    .ok_or_else(|| EmitError::Builder("empty running-call sum".into()))?;
                let mut sum = self.running_call_operand(slots, first)?;
                for value in terms {
                    sum = Expr::Add(
                        Box::new(sum),
                        Box::new(self.running_call_operand(slots, value)?),
                    );
                }
                Ok(sum)
            }
            Operand::Host(id, args) => {
                let args = args
                    .iter()
                    .map(|arg| self.running_call_operand(slots, arg))
                    .collect::<Result<_, _>>()?;
                self.call_expr(self.call(*id)?, args, None)
            }
            Operand::Child(callee, args) => Ok(Expr::LocalCall(
                lookup(*callee)?,
                vec![],
                args.iter().copied().map(var).collect::<Result<_, _>>()?,
                None,
            )),
        }
    }

    fn emit_pending_table_argument(
        mut self,
        plan: &PendingTableArgument,
    ) -> Result<FrontendIr, EmitError> {
        let line = self.line(plan.declaration)?;
        const NAME: &str = "__strict_pending_table_argument";
        self.builder
            .declare_function(NAME, Some(1))
            .map_err(|error| EmitError::Builder(error.message))?;
        let index = self
            .builder
            .function_index(NAME)
            .ok_or_else(|| EmitError::Builder(NAME.into()))?;
        let array_schema = TypeSchema::Array(Box::new(TypeSchema::Unknown));

        // Caller lexical function binding, exactly like the zero-argument child.
        let lexical = self.declare_slot(plan.lexical)?;
        self.stmts
            .push(bind(lexical, None, Expr::FunctionRef(index, vec![]), line));
        self.instructions += 1;

        // Stage the private numeric-key read once, before the child call.
        let staged = self
            .builder
            .alloc_local_named("$lua.pending.table")
            .map_err(|error| EmitError::Builder(error.message))?;
        let read = self.call_expr(
            self.call(plan.read_call)?,
            vec![Expr::Var(self.binding_slot(plan.weak)?), Expr::Float(1.0)],
            None,
        )?;
        let read_line = self.line(plan.read_span)?;
        let read_stmt = bind(staged, None, read, read_line);

        // One internal root argument. The staged table is appended only when it
        // is nonnil; nil appends nothing and never skips the collecting child.
        // The seal carries no production switch: the conditional append and
        // the read-before-child order are the only emitted form.
        let result = self
            .builder
            .alloc_local_named("$lua.pending.marker")
            .map_err(|error| EmitError::Builder(error.message))?;
        let base = plan
            .roots
            .iter()
            .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
            .collect::<Result<Vec<_>, EmitError>>()?;
        let mut with_staged = base.clone();
        with_staged.push(Expr::Var(staged));
        let packet = Expr::IfElse {
            condition: Box::new(Expr::Eq(Box::new(Expr::Var(staged)), Box::new(Expr::Null))),
            then_expr: Box::new(pack_array(base)),
            else_expr: Box::new(pack_array(with_staged)),
        };
        let child_stmt = bind(
            result,
            None,
            Expr::LocalCall(lexical, vec![], vec![packet], None),
            line,
        );
        self.stmts.push(read_stmt);
        self.stmts.push(child_stmt);
        // The staged read and the child call are one instruction each.
        self.instructions += 2;

        // Real consumer: the staged first operand and the child's real result.
        let consumer = self.call_expr(
            self.call(plan.consumer_call)?,
            vec![Expr::Var(staged), Expr::Var(result)],
            None,
        )?;
        self.push_ignored(consumer, self.line(plan.consumer_span)?)?;
        self.instructions += 1;

        // Independent second source collection: its site record owns the
        // lexical-only packet, so the staged item cannot stay rooted.
        let collected = self.emit_site(plan.source_collect_site)?;
        self.push_ignored(collected, self.line(plan.source_collect_span)?)?;
        self.instructions += 1;

        let finish =
            self.call_expr(self.call(plan.finish)?, vec![Expr::Float(plan.value)], None)?;
        self.stmts.push(Stmt::Expr {
            expr: finish,
            line: self.line(plan.finish_span)?,
        });
        self.instructions += 1;

        // The child body: ordinary collection on its one packet parameter,
        // then the nil result the consumer observes.
        let param = self
            .builder
            .alloc_local_named("$lua.collect.roots.param")
            .map_err(|error| EmitError::Builder(error.message))?;
        let discard = self
            .builder
            .alloc_local_named("$lua.collect.discard")
            .map_err(|error| EmitError::Builder(error.message))?;
        let collect_line = self.line(plan.child_collect_span)?;
        let collect_call = self.site(plan.child_collect_site)?.call;
        let collect = self.call_expr(self.call(collect_call)?, vec![Expr::Var(param)], None)?;
        let implementation = FunctionImpl {
            param_slots: vec![param],
            capture_copies: vec![],
            body_stmts: vec![bind(discard, None, collect, collect_line)],
            body_expr: Expr::Null,
            body_expr_line: self.line(plan.child_nil_span)?,
        };
        self.instructions += 1;

        let mut ir = self.finish()?;
        let decl = &mut ir.functions[index as usize];
        decl.arg_schemas = vec![Some(array_schema)];
        decl.return_type = ValueType::Null;
        decl.return_schema = Some(TypeSchema::Null);
        ir.function_impls.insert(index, implementation);
        Ok(ir)
    }

    fn emit_completion_decoder(
        &mut self,
        value: Expr,
        decoder: CompletionDecoder,
        line: u32,
    ) -> Result<(), EmitError> {
        let mut alloc = |name| {
            self.builder
                .alloc_local_named(name)
                .map_err(|e| EmitError::Builder(e.message))
        };
        let first = self.stmts.len();
        let envelope = alloc("__userdata_completion")?;
        self.stmts
            .push(bind(envelope, Some(TypeSchema::Bytes), value, line));
        let length = builtin(BuiltinFunction::Len, vec![Expr::Var(envelope)]);
        let get = |index| {
            builtin(
                BuiltinFunction::Get,
                vec![Expr::Var(envelope), Expr::Int(index)],
            )
        };
        let eq = |left, right| require(Expr::Eq(Box::new(left), Box::new(right)), line);
        let eq_int = |left, right| eq(left, Expr::Int(right));
        match decoder {
            CompletionDecoder::Zero => self.stmts.extend([
                eq_int(length, 3),
                eq_int(get(0), 0),
                eq_int(get(1), 1),
                eq_int(get(2), 0),
            ]),
            CompletionDecoder::Pair { status, len } => {
                let total = alloc("__userdata_completion_length")?;
                let count = alloc("__userdata_payload_length")?;
                // These assertions dominate the indexed reads, and every check
                // dominates both stack results. Slice only projects checked bytes.
                self.stmts.extend([
                    bind(total, Some(TypeSchema::Int), length, line),
                    require(
                        Expr::Not(Box::new(Expr::Lt(
                            Box::new(Expr::Var(total)),
                            Box::new(Expr::Int(4)),
                        ))),
                        line,
                    ),
                    eq_int(get(0), i64::from(status as u8)),
                    eq_int(get(1), 2),
                    bind(count, Some(TypeSchema::Int), get(2), line),
                    eq(
                        Expr::Var(count),
                        Expr::Sub(Box::new(Expr::Var(total)), Box::new(Expr::Int(4))),
                    ),
                    eq_int(Expr::Var(count), i64::from(len)),
                    eq_int(get(3), 0),
                    Stmt::Expr {
                        expr: Expr::Bool(false),
                        line,
                    },
                    Stmt::Expr {
                        expr: builtin(
                            BuiltinFunction::Slice,
                            vec![Expr::Var(envelope), Expr::Int(4), Expr::Var(count)],
                        ),
                        line,
                    },
                ]);
            }
        }
        self.instructions += (self.stmts.len() - first) as u32;
        Ok(())
    }

    fn userdata_operand(&self, operand: UserdataOperand) -> Result<Expr, EmitError> {
        Ok(match operand {
            UserdataOperand::UserdataLocal(id) => binding_literal(id),
            UserdataOperand::UserdataParam(id) => Expr::Var(self.binding_slot(id)?),
        })
    }

    fn producer_slot(&mut self) -> Result<LocalSlot, EmitError> {
        let name = format!("__producer_temp_{}", self.producer_temps);
        self.producer_temps += 1;
        self.builder
            .alloc_local_named(&name)
            .map_err(|e| EmitError::Builder(e.message))
    }

    fn float(&mut self, expr: &Float) -> Result<Expr, EmitError> {
        Ok(match expr {
            Float::Literal(v) => Expr::Float(*v),
            Float::Local(id) => Expr::Var(self.binding_slot(*id)?),
            Float::Host(value) => self.emit_expr(value)?,
            Float::Add(a, b) => Expr::Add(Box::new(self.float(a)?), Box::new(self.float(b)?)),
            Float::Sub(a, b) => Expr::Sub(Box::new(self.float(a)?), Box::new(self.float(b)?)),
        })
    }

    fn test(&mut self, value: &Test) -> Result<Expr, EmitError> {
        Ok(match value {
            Test::Literal(v) => Expr::Bool(*v),
            Test::Eq(a, b) => Expr::Eq(Box::new(self.float(a)?), Box::new(self.float(b)?)),
            Test::Lt(a, b) => Expr::Lt(Box::new(self.float(a)?), Box::new(self.float(b)?)),
            Test::Not(v) => Expr::Not(Box::new(self.test(v)?)),
            Test::And(a, b) => Expr::And(Box::new(self.test(a)?), Box::new(self.test(b)?)),
            Test::Or(a, b) => Expr::Or(Box::new(self.test(a)?), Box::new(self.test(b)?)),
        })
    }

    fn terminal<T>(
        &mut self,
        node: &Terminal<T>,
        emit_leaf: &mut impl FnMut(&mut Self, &T) -> Result<Expr, EmitError>,
    ) -> Result<Expr, EmitError> {
        Ok(match node {
            Terminal::Value(value) => emit_leaf(self, value)?,
            Terminal::Branch(cond, a, b) => Expr::IfElse {
                condition: Box::new(self.test(cond)?),
                then_expr: Box::new(self.terminal(a, emit_leaf)?),
                else_expr: Box::new(self.terminal(b, emit_leaf)?),
            },
        })
    }

    fn producer_body(
        &mut self,
        body: &[Located],
        lexical: LocalSlot,
        schema: &TypeSchema,
    ) -> Result<Vec<Stmt>, EmitError> {
        let mut stmts = Vec::new();
        for (span, stmt) in body {
            let line = self.line(*span)?;
            let stmt = match stmt {
                Root::Let(id, v) => bind(
                    self.declare_slot(*id)?,
                    Some(TypeSchema::Float),
                    self.float(v)?,
                    line,
                ),
                Root::Set(id, v) => Stmt::Assign {
                    kind: AssignmentKind::Set,
                    index: self.binding_slot(*id)?,
                    expr: self.float(v)?,
                    line,
                },
                Root::Invoke(names, args) => {
                    let mut staged = Vec::new();
                    for arg in args {
                        let slot = self.producer_slot()?;
                        stmts.push(bind(slot, Some(TypeSchema::Float), self.float(arg)?, line));
                        staged.push(Expr::Var(slot));
                    }
                    let tuple = self.producer_slot()?;
                    stmts.push(bind(
                        tuple,
                        Some(schema.clone()),
                        Expr::LocalCall(lexical, vec![], staged, None),
                        line,
                    ));
                    for (i, name) in names.iter().enumerate() {
                        stmts.push(bind(
                            self.declare_slot(*name)?,
                            Some(TypeSchema::Float),
                            Expr::Call(
                                BuiltinFunction::Get.call_index(),
                                vec![],
                                vec![Expr::Var(tuple), Expr::Int(i as i64)],
                                None,
                                None,
                            ),
                            line,
                        ));
                    }
                    continue;
                }
                Root::If(cond, a, b) => Stmt::IfElse {
                    condition: self.test(cond)?,
                    then_branch: self.producer_body(a, lexical, schema)?,
                    else_branch: self.producer_body(b, lexical, schema)?,
                    line,
                },
                Root::While(cond, body) => Stmt::While {
                    condition: self.test(cond)?,
                    body: self.producer_body(body, lexical, schema)?,
                    line,
                },
                Root::Break => Stmt::Break { line },
            };
            stmts.push(stmt);
        }
        Ok(stmts)
    }

    fn emit_block(&mut self, block: &BlockPlan) -> Result<(), EmitError> {
        for stmt in &block.stmts {
            self.emit_stmt(stmt)?;
        }
        Ok(())
    }

    /// Emit one nested block into its own statement buffer.
    ///
    /// `emit_block` and `emit_stmt` append straight into `self.stmts`, so a
    /// branch body written through them would land in the parent list and run
    /// unconditionally. Swapping the buffer out and back keeps branch and
    /// loop bodies nested.
    fn capture_block(&mut self, block: &BlockPlan) -> Result<Vec<Stmt>, EmitError> {
        let outer = std::mem::take(&mut self.stmts);
        let emitted = self.emit_block(block);
        let nested = std::mem::replace(&mut self.stmts, outer);
        emitted.map(|()| nested)
    }

    fn emit_stmt(&mut self, stmt: &PlanStmt) -> Result<(), EmitError> {
        match stmt {
            PlanStmt::UnpackLocals {
                span,
                operands,
                positions,
                ..
            } => {
                let line = self.line(*span)?;
                let positions = positions.as_slice();
                let mut staged = Vec::with_capacity(positions.len());
                for (position, &(_, result)) in positions.iter().enumerate() {
                    let name = format!("$lua.unpack.{}.{position}", positions[0].0);
                    let slot = self
                        .builder
                        .alloc_local_named(&name)
                        .map_err(|error| EmitError::Builder(error.message))?;
                    let value = self.emit_unpack_result(operands, result)?;
                    self.stmts.push(bind(slot, None, value, line));
                    staged.push(slot);
                }
                for (&(binding, _), slot) in positions.iter().zip(staged) {
                    let dest = self.declare_slot(binding)?;
                    self.stmts.push(bind(dest, None, Expr::Var(slot), line));
                }
                self.instructions = self.instructions.saturating_add(2 * positions.len() as u32);
            }
            PlanStmt::Local {
                span,
                binding,
                value,
            } => {
                let expr = match value {
                    ExprPlan::PackTable {
                        args, call, span, ..
                    } => {
                        let slot = self
                            .builder
                            .alloc_local_named("$lua.pack.values")
                            .map_err(|error| EmitError::Builder(error.message))?;
                        let values = pack_array(
                            args.iter()
                                .map(|(_, arg)| match arg {
                                    super::plan::PackLiteral::Nil => Expr::Null,
                                    super::plan::PackLiteral::Number(bits) => {
                                        Expr::Float(f64::from_bits(*bits))
                                    }
                                    super::plan::PackLiteral::Text(text) => {
                                        Expr::String(text.clone())
                                    }
                                })
                                .collect(),
                        );
                        let line = self.line(*span)?;
                        self.stmts.push(bind(slot, None, values, line));
                        self.instructions += super::plan::pack_extra_instructions(args.len());
                        self.call_expr(
                            self.call(*call)?,
                            vec![Expr::Var(slot), Expr::Float(args.len() as f64)],
                            None,
                        )?
                    }
                    ExprPlan::AllocUserdataLocal { alloc, .. } => {
                        self.call_expr(self.call(*alloc)?, vec![binding_literal(*binding)], None)?
                    }
                    ExprPlan::NumericList { alloc, .. } => {
                        self.call_expr(self.call(*alloc)?, Vec::new(), None)?
                    }
                    _ => self.emit_expr(value)?,
                };
                let index = self.declare_slot(*binding)?;
                self.stmts.push(Stmt::Let {
                    index,
                    declared_schema: None,
                    expr,
                    line: self.line(*span)?,
                });
                self.instructions = self.instructions.saturating_add(1);
                if let ExprPlan::NumericList { items, .. } = value {
                    // Match the planner's setup charge. The allocation above
                    // already installed the table in its final source slot.
                    self.instructions = self.instructions.saturating_add(1);
                    for (key, item) in super::plan::numeric_list_entries(items) {
                        let expr = self.call_expr(
                            self.call(item.edge)?,
                            vec![Expr::Var(index), Expr::Float(key), Expr::Float(item.value)],
                            None,
                        )?;
                        // SetEdge returns the same issued table. Store it
                        // back so no result is left on the guest stack and
                        // the constructor needs no discard local.
                        self.stmts.push(Stmt::Assign {
                            kind: AssignmentKind::Set,
                            index,
                            expr,
                            line: self.line(item.span)?,
                        });
                        self.instructions = self.instructions.saturating_add(1);
                    }
                }
            }
            PlanStmt::Assign {
                span,
                target,
                value,
                edge,
            } => {
                let call = self.call(*edge)?;
                let (table, key) = match target {
                    TargetPlan::Name { .. } => {
                        return Err(EmitError::TargetShapeMismatch(
                            "a table write cannot target a local name",
                        ));
                    }
                    TargetPlan::Field { table, name, .. } => {
                        (self.emit_expr(table)?, Expr::String(name.clone()))
                    }
                    TargetPlan::Index { table, key, .. } => {
                        (self.emit_expr(table)?, self.emit_expr(key)?)
                    }
                };
                let value = match value {
                    ExprPlan::UserdataLocal { binding, .. } => binding_literal(*binding),
                    _ => self.emit_expr(value)?,
                };
                let args = vec![table, key, value];
                let expr = self.call_expr(call, args, None)?;
                self.push_ignored(expr, self.line(*span)?)?;
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::SetLocal {
                span,
                target,
                value,
            } => {
                let TargetPlan::Name { binding, .. } = target else {
                    return Err(EmitError::TargetShapeMismatch(
                        "a local write cannot target a table",
                    ));
                };
                let expr = self.emit_expr(value)?;
                // `binding_slot`, never `declare_slot`: a rebinding writes the
                // slot the declaration already allocated. Declaring a second
                // same-named slot would shadow the first and the return would
                // read the stale value.
                let index = self.binding_slot(*binding)?;
                self.stmts.push(Stmt::Assign {
                    kind: AssignmentKind::Set,
                    index,
                    expr,
                    line: self.line(*span)?,
                });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Call { span, call } => {
                let expr = self.emit_expr(call)?;
                self.push_ignored(expr, self.line(*span)?)?;
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Return {
                span,
                value,
                finish,
            } => {
                let call = self.call(*finish)?;
                let line = self.line(*span)?;
                let store_result = super::plan::is_count_return(value, self.plan.sites());
                let mut value = self.emit_expr(value)?;
                if store_result {
                    let index = self
                        .builder
                        .alloc_local_named("$lua.count.result")
                        .map_err(|error| EmitError::Builder(error.message))?;
                    self.stmts
                        .push(bind(index, Some(TypeSchema::Float), value, line));
                    self.instructions = self.instructions.saturating_add(1);
                    value = Expr::Var(index);
                }
                let expr = self.call_expr(call, vec![value], None)?;
                // The chunk's last expression is the guest result observed by
                // the Core VM stack.
                self.stmts.push(Stmt::Expr { expr, line });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::Do { block, .. } => self.emit_block(block)?,
            PlanStmt::If {
                span,
                cond,
                body,
                else_body,
            } => {
                let condition = self.emit_expr(cond)?;
                let then_branch = self.capture_block(body)?;
                let else_branch = else_body
                    .as_ref()
                    .map(|body| self.capture_block(body))
                    .transpose()?
                    .unwrap_or_default();
                self.stmts.push(Stmt::IfElse {
                    condition,
                    then_branch,
                    else_branch,
                    line: self.line(*span)?,
                });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::While { span, cond, body } => {
                let condition = self.emit_expr(cond)?;
                self.core_loop_depth += 1;
                let body = self.capture_block(body);
                self.core_loop_depth -= 1;
                let body = body?;
                self.stmts.push(Stmt::While {
                    condition,
                    body,
                    line: self.line(*span)?,
                });
                self.instructions = self.instructions.saturating_add(1);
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
                let line = self.line(*span)?;
                let start = self.emit_expr(start)?;
                let limit_span = limit.span();
                let snapshot = matches!(limit, ExprPlan::Call { .. });
                let limit = self.emit_expr(limit)?;
                let limit = if snapshot {
                    let slot = self
                        .builder
                        .alloc_local_named("$lua.for.limit")
                        .map_err(|error| EmitError::Builder(error.message))?;
                    let limit_line = self.line(limit_span)?;
                    self.stmts
                        .push(bind(slot, Some(TypeSchema::Float), limit, limit_line));
                    self.instructions = self.instructions.saturating_add(1);
                    Expr::Var(slot)
                } else {
                    limit
                };
                let step = step
                    .as_ref()
                    .map(|step| self.emit_expr(step))
                    .transpose()?
                    .unwrap_or(Expr::Float(1.0));
                let hidden = self
                    .builder
                    .alloc_local_named("$lua.for.index")
                    .map_err(|error| EmitError::Builder(error.message))?;
                let visible = self.declare_slot(*binding)?;
                let value_visible = ipairs
                    .as_ref()
                    .map(|ipairs| self.declare_slot(ipairs.value_binding))
                    .transpose()?;
                // The trip counter treats a positive step as index <= limit and
                // a negative proven step as index >= limit. Finite bounds make
                // !(limit < index) and !(index < limit) those tests. Step 1
                // and -1 keep the same operands.
                let downward = match &step {
                    Expr::Float(value) => *value < 0.0,
                    _ => false,
                };
                let (lhs, rhs) = if downward {
                    (Expr::Var(hidden), limit)
                } else {
                    (limit, Expr::Var(hidden))
                };
                let mut body_stmts = vec![bind(
                    visible,
                    Some(TypeSchema::Float),
                    Expr::Var(hidden),
                    line,
                )];
                if let Some(ipairs) = ipairs {
                    let table = Expr::Var(self.binding_slot(ipairs.table_binding)?);
                    let read = self.call_expr(
                        self.call(ipairs.read_call)?,
                        vec![table, Expr::Var(hidden)],
                        None,
                    )?;
                    body_stmts.push(bind(
                        value_visible.ok_or(EmitError::UnknownBinding(ipairs.value_binding))?,
                        Some(TypeSchema::Float),
                        read,
                        line,
                    ));
                }
                if ipairs.is_none() {
                    self.source_for_depth += 1;
                }
                self.core_loop_depth += 1;
                let captured = self.capture_block(body);
                self.core_loop_depth -= 1;
                if ipairs.is_none() {
                    self.source_for_depth -= 1;
                }
                body_stmts.extend(captured?);
                self.stmts.push(Stmt::For {
                    init: Box::new(bind(hidden, Some(TypeSchema::Float), start, line)),
                    condition: Expr::Not(Box::new(Expr::Lt(Box::new(lhs), Box::new(rhs)))),
                    post: Box::new(Stmt::Assign {
                        kind: AssignmentKind::Set,
                        index: hidden,
                        expr: Expr::Add(Box::new(Expr::Var(hidden)), Box::new(step)),
                        line,
                    }),
                    body: body_stmts,
                    line,
                });
                self.instructions = self
                    .instructions
                    .saturating_add(super::plan::NUMERIC_FOR_INSTRUCTIONS)
                    .saturating_add(u32::from(ipairs.is_some()));
            }
            PlanStmt::Break { span } => {
                // Both depths must be exactly one: the nearest Core loop is the
                // source `For` this break belongs to, not a generated loop and
                // not a nested source loop. The planner refuses the latter, and
                // this is the emitter's independent gate for a forged draft.
                if self.source_for_depth != 1 || self.core_loop_depth != 1 {
                    return Err(EmitError::TargetShapeMismatch(
                        "break outside numeric for body",
                    ));
                }
                let line = self.line(*span)?;
                self.stmts.push(Stmt::Break { line });
                self.instructions = self.instructions.saturating_add(1);
            }
            PlanStmt::PairsSum { traversal, .. } => {
                // The lexical loop variables count towards the local budget.
                // The certified body can use the read result directly and has
                // no observable key or value storage.
                for binding in traversal.variables() {
                    self.declare_slot(binding)?;
                }
                let table = self.binding_slot(traversal.table())?;
                let index = self.binding_slot(traversal.accumulator())?;
                let line = self.line(traversal.body_span())?;
                for (key, call) in traversal.reads() {
                    let value = self.call_expr(
                        self.call(call)?,
                        vec![Expr::Var(table), Expr::Float(f64::from(key))],
                        None,
                    )?;
                    self.stmts.push(Stmt::Assign {
                        kind: AssignmentKind::Set,
                        index,
                        expr: Expr::Add(Box::new(Expr::Var(index)), Box::new(value)),
                        line,
                    });
                    self.instructions = self.instructions.saturating_add(1);
                }
            }
            PlanStmt::Skipped { .. } => {}
        }
        Ok(())
    }

    fn emit_expr(&mut self, expr: &ExprPlan) -> Result<Expr, EmitError> {
        match expr {
            ExprPlan::AllocUserdataLocal { .. }
            | ExprPlan::UserdataLocal { .. }
            | ExprPlan::UserdataNumberIndex { .. } => Err(EmitError::InvalidUserdataOperand),
            ExprPlan::ReadNumber {
                table, key, call, ..
            } => {
                let args = vec![self.emit_expr(table)?, self.emit_expr(key)?];
                self.call_expr(self.call(*call)?, args, None)
            }
            ExprPlan::Unpack {
                operands, result, ..
            } => self.emit_unpack_result(operands, *result),
            ExprPlan::ReadNamedNumber {
                table, name, call, ..
            } => {
                let args = vec![self.emit_expr(table)?, Expr::String(name.clone())];
                self.call_expr(self.call(*call)?, args, None)
            }
            ExprPlan::NumericList { .. } => Err(EmitError::TargetShapeMismatch(
                "a numeric list requires a local declaration",
            )),
            ExprPlan::PackTable { .. } => Err(EmitError::TargetShapeMismatch(
                "table.pack requires a local declaration",
            )),
            ExprPlan::Table { alloc, .. } => {
                let call = self.call(*alloc)?;
                self.call_expr(call, Vec::new(), None)
            }
            ExprPlan::String { value, .. } => Ok(Expr::String(value.clone())),
            ExprPlan::Number { value, .. } => Ok(Expr::Float(*value)),
            // Native Core IR: `Add` over two numbers, no host call and no
            // folding, so two literal operands stay two constants and one add.
            ExprPlan::BinaryAdd { lhs, rhs, .. } => Ok(Expr::Add(
                Box::new(self.emit_expr(lhs)?),
                Box::new(self.emit_expr(rhs)?),
            )),
            ExprPlan::BinarySub { lhs, rhs, .. } => Ok(Expr::Sub(
                Box::new(self.emit_expr(lhs)?),
                Box::new(self.emit_expr(rhs)?),
            )),
            // Native Core IR, same as addition: read each factor and do not
            // fold a literal into the product. A three-factor chain is the
            // left-associative nesting the parser already built.
            ExprPlan::Product { op, factors, .. } => {
                let mut factors = factors.iter();
                let Some(first) = factors.next() else {
                    return Err(EmitError::TargetShapeMismatch(
                        "a product needs two or three factors",
                    ));
                };
                let mut expr = self.emit_expr(first)?;
                let mut count = 1usize;
                for factor in factors {
                    let rhs = self.emit_expr(factor)?;
                    expr = match op {
                        ProductOp::Mul => Expr::Mul(Box::new(expr), Box::new(rhs)),
                        ProductOp::Div => Expr::Div(Box::new(expr), Box::new(rhs)),
                    };
                    count += 1;
                }
                if !(2..=3).contains(&count) {
                    return Err(EmitError::TargetShapeMismatch(
                        "a product needs two or three factors",
                    ));
                }
                Ok(expr)
            }
            ExprPlan::ConcatStrings { lhs, rhs, call, .. } => {
                let args = vec![self.emit_expr(lhs)?, self.emit_expr(rhs)?];
                self.call_expr(self.call(*call)?, args, None)
            }
            ExprPlan::StringLength { operand, call, .. }
            | ExprPlan::TableLength { operand, call, .. } => {
                let args = vec![self.emit_expr(operand)?];
                self.call_expr(self.call(*call)?, args, None)
            }
            ExprPlan::NumericLt { lhs, rhs, .. } => Ok(Expr::Lt(
                Box::new(self.emit_expr(lhs)?),
                Box::new(self.emit_expr(rhs)?),
            )),
            ExprPlan::NumericGt { lhs, rhs, .. } => Ok(Expr::Gt(
                Box::new(self.emit_expr(lhs)?),
                Box::new(self.emit_expr(rhs)?),
            )),
            ExprPlan::Bool { value, .. } => Ok(Expr::Bool(*value)),
            ExprPlan::Nil { .. } => Ok(Expr::Null),
            ExprPlan::Local { binding, .. } => Ok(Expr::Var(self.binding_slot(*binding)?)),
            ExprPlan::GlobalName { name, .. } => Err(EmitError::GlobalCalleeEmitted(name.clone())),
            // Preserve the source boundary in the seal; the existing ReturnScalar
            // consumes the one Float from an ordinary host call in this frame.
            ExprPlan::ParenthesizedCollect { call, .. } => self.emit_expr(call),
            ExprPlan::Call { site, .. } | ExprPlan::NextIsEmpty { site, .. } => {
                self.emit_site(*site)
            }
            ExprPlan::RootedWeakLookup {
                owner, key, call, ..
            } => {
                let owner = Expr::Var(self.binding_slot(*owner)?);
                self.call_expr(self.call(*call)?, vec![owner, Expr::Float(*key)], None)
            }
            ExprPlan::WeakValueEntryCheck(plan) => {
                let emit_check =
                    |emitter: &mut Self, check: &super::plan::weak_value_entry::ReadCheck| {
                        let owner = Expr::Var(emitter.binding_slot(check.owner)?);
                        let read = emitter.call_expr(
                            emitter.call(check.call)?,
                            vec![owner, Expr::Float(check.key)],
                            None,
                        )?;
                        let is_nil = Expr::Eq(Box::new(read), Box::new(Expr::Null));
                        Ok::<Expr, EmitError>(if check.expect_nil {
                            is_nil
                        } else {
                            Expr::Not(Box::new(is_nil))
                        })
                    };
                let left = emit_check(self, &plan.weak)?;
                let right = emit_check(self, &plan.strong)?;
                Ok(Expr::IfElse {
                    condition: Box::new(Expr::And(Box::new(left), Box::new(right))),
                    then_expr: Box::new(Expr::Float(plan.true_value)),
                    else_expr: Box::new(Expr::Float(plan.false_value)),
                })
            }
        }
    }

    fn emit_site(&mut self, site: SiteId) -> Result<Expr, EmitError> {
        let site = self.site(site)?.clone();
        let call = self.call(site.call)?;
        let args = match site.decision {
            super::plan::SiteDecision::Admit(
                BuiltinOp::SetMetatable
                | BuiltinOp::CollectGarbageIsRunning
                | BuiltinOp::RawLen
                | BuiltinOp::RawGetObject
                | BuiltinOp::NextIsEmpty,
            ) => site
                .args
                .iter()
                .map(|arg| self.emit_expr(arg))
                .collect::<Result<Vec<_>, _>>()?,
            super::plan::SiteDecision::Admit(BuiltinOp::UserdataRawEqualNumber) => {
                let [
                    ExprPlan::UserdataNumberIndex { table, key, .. },
                    ExprPlan::UserdataLocal { binding, .. },
                ] = site.args.as_slice()
                else {
                    return Err(EmitError::InvalidUserdataOperand);
                };
                vec![
                    self.emit_expr(table)?,
                    self.emit_expr(key)?,
                    binding_literal(*binding),
                ]
            }
            // The mode is sealed source syntax, not an argument to the host.
            super::plan::SiteDecision::Admit(BuiltinOp::CollectGarbageCount) => Vec::new(),
            super::plan::SiteDecision::Admit(BuiltinOp::CollectGarbageStep) => {
                // The literal option is sealed syntax. Only the data literal
                // (when the AST has one) and the exact proven root packet cross
                // into the host; the private import's arity picks the form.
                let mut args = site
                    .args
                    .iter()
                    .skip(1)
                    .map(|arg| self.emit_expr(arg))
                    .collect::<Result<Vec<_>, _>>()?;
                let roots = site
                    .roots
                    .iter()
                    .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
                    .collect::<Result<Vec<_>, EmitError>>()?;
                args.push(pack_array(roots));
                args
            }
            super::plan::SiteDecision::Admit(BuiltinOp::CollectGarbageCollect) => {
                // The literal mode argument is the planner's explicit
                // collection decision and is not part of the emitted call.
                // Only the exact live binding roots cross into the host.
                let roots = site
                    .roots
                    .iter()
                    .map(|binding| Ok(Expr::Var(self.binding_slot(*binding)?)))
                    .collect::<Result<Vec<_>, EmitError>>()?;
                vec![pack_array(roots)]
            }
        };
        self.call_expr(call, args, Some(site.id))
    }

    fn call_expr(
        &mut self,
        call: &HostCallPlan,
        args: Vec<Expr>,
        site: Option<SiteId>,
    ) -> Result<Expr, EmitError> {
        let expected = call.target.schema.params.len();
        if args.len() != expected {
            return Err(EmitError::TargetArityMismatch {
                site: site.unwrap_or(call.id),
                expected,
                actual: args.len(),
            });
        }
        let index = self
            .builder
            .function_index(&call.target.name)
            .ok_or(EmitError::UnknownCall(call.id))?;
        let resolution = resolution_from_schema(&call.target.schema);
        Ok(Expr::Call(
            index,
            Vec::new(),
            args,
            Some(Box::new(resolution)),
            None,
        ))
    }

    fn emit_unpack_result(
        &mut self,
        operands: &super::plan::unpack::Operands,
        result: super::plan::unpack::ResultPlan,
    ) -> Result<Expr, EmitError> {
        match result {
            super::plan::unpack::ResultPlan::Number { key, call } => {
                let table = Expr::Var(self.binding_slot(operands.receiver.1)?);
                self.call_expr(
                    self.call(call)?,
                    vec![table, Expr::Float(f64::from(key))],
                    None,
                )
            }
            // The packed string is read from the original table at that key
            // through the existing object-key import; the binding holds its
            // bytes, so no literal is emitted in its place.
            super::plan::unpack::ResultPlan::Text { key, call } => {
                let table = Expr::Var(self.binding_slot(operands.receiver.1)?);
                self.call_expr(
                    self.call(call)?,
                    vec![table, Expr::Float(f64::from(key))],
                    None,
                )
            }
            super::plan::unpack::ResultPlan::Nil => Ok(Expr::Null),
        }
    }

    fn binding_slot(&self, binding: BindingId) -> Result<LocalSlot, EmitError> {
        self.slots
            .get(&binding)
            .copied()
            .ok_or(EmitError::UnknownBinding(binding))
    }

    fn declare_slot(&mut self, binding: BindingId) -> Result<LocalSlot, EmitError> {
        let name = format!("$lua.binding.{binding}");
        let slot = self
            .builder
            .alloc_local_named(&name)
            .map_err(|error| EmitError::Builder(error.message))?;
        self.slots.insert(binding, slot);
        Ok(slot)
    }

    fn ignored_slot(&mut self) -> Result<LocalSlot, EmitError> {
        if let Some(slot) = self.ignored {
            return Ok(slot);
        }
        let slot = self
            .builder
            .alloc_local_named("$lua.ignored")
            .map_err(|error| EmitError::Builder(error.message))?;
        self.ignored = Some(slot);
        Ok(slot)
    }

    /// The first discarded value declares the slot; later ones assign it. Core
    /// definite-assignment rejects an assignment to a never-`let` local.
    fn push_ignored(&mut self, expr: Expr, line: u32) -> Result<(), EmitError> {
        let index = self.ignored_slot()?;
        if self.ignored_initialized {
            self.stmts.push(Stmt::Assign {
                kind: AssignmentKind::Set,
                index,
                expr,
                line,
            });
        } else {
            self.ignored_initialized = true;
            self.stmts.push(Stmt::Let {
                index,
                declared_schema: None,
                expr,
                line,
            });
        }
        Ok(())
    }

    fn site(&self, site: SiteId) -> Result<&SitePlan, EmitError> {
        self.plan
            .sites()
            .get(site as usize)
            .filter(|candidate| candidate.id == site)
            .ok_or(EmitError::UnknownSite(site))
    }

    fn line(&self, span: super::ast::Span) -> Result<u32, EmitError> {
        self.plan
            .position(span)
            .map(|position| position.line)
            .ok_or(EmitError::InvalidPosition(span))
    }

    fn call(&self, id: HostCallId) -> Result<&'a HostCallPlan, EmitError> {
        self.plan.call(id).ok_or(EmitError::UnknownCall(id))
    }
}

/// Count the statements, comparison, branch and scalar returns actually built
/// for the terminal branch, then require those figures to match the pinned
/// budget. `finish` repeats the instruction and local checks.
fn terminal_branch_instructions(
    stmts: &[Stmt],
    locals: u32,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        match expr {
            Expr::Gt(left, right) => {
                *comparisons = comparisons.saturating_add(1);
                walk_expr(left, comparisons);
                walk_expr(right, comparisons);
            }
            Expr::Not(inner) => walk_expr(inner, comparisons),
            _ => {}
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal branch must emit one comparison, one branch and two scalar returns",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, equality, branch and scalar returns actually built
/// for the terminal equality, then require those figures to match the pinned
/// budget. `finish` repeats the instruction and local checks.
fn terminal_equality_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_equality::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Eq(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality must branch on the comparison",
        ));
    };
    let Expr::Eq(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality comparison must be equality",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality must compare the slot with the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(then_value),
            ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality then arm must return the pinned literal",
        ));
    };
    if then_value.to_bits() != witness.then_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality then arm does not match the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality else arm must return one scalar",
        ));
    };
    let else_matches = match witness.else_value {
        super::plan::terminal_equality::ElseValue::Literal(bits) => float_is(else_expr, bits),
        super::plan::terminal_equality::ElseValue::Local => is_slot(else_expr),
    };
    if !else_matches {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality else arm does not match the pinned value",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch and scalar returns actually built
/// for the terminal less-than, then require those figures to match the pinned
/// budget. `finish` repeats the instruction and local checks.
fn terminal_less_than_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_less_than::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Lt(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must branch on the comparison",
        ));
    };
    let Expr::Lt(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than comparison must be less-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than must compare the two slots in source order",
        ));
    }
    let arm_bits = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Float(value),
                ..
            },
        ] => Some(value.to_bits()),
        _ => None,
    };
    if arm_bits(then_branch) != Some(witness.then_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than then arm does not match the pinned literal",
        ));
    }
    if arm_bits(else_branch) != Some(witness.else_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-than else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, not-equal, branch and scalar returns actually built
/// for the terminal not-equal, then require those figures to match the pinned
/// budget. `finish` repeats the instruction and local checks.
fn terminal_not_equal_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_not_equal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Eq(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal comparison must negate an equality",
        ));
    };
    let Expr::Eq(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal comparison must be not-equal",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal must compare the two slots in source order",
        ));
    }
    let arm_bits = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Float(value),
                ..
            },
        ] => Some(value.to_bits()),
        _ => None,
    };
    if arm_bits(then_branch) != Some(witness.then_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal then arm does not match the pinned literal",
        ));
    }
    if arm_bits(else_branch) != Some(witness.else_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, equality, branch and scalar returns actually built
/// for the terminal two-name equality, then require those figures to match
/// the pinned budget. `finish` repeats the instruction and local checks.
fn terminal_two_name_equality_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_equality::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Eq(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must branch on the comparison",
        ));
    };
    let Expr::Eq(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality comparison must be equality",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality must compare the two slots in source order",
        ));
    }
    let arm_bits = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Float(value),
                ..
            },
        ] => Some(value.to_bits()),
        _ => None,
    };
    if arm_bits(then_branch) != Some(witness.then_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality then arm does not match the pinned literal",
        ));
    }
    if arm_bits(else_branch) != Some(witness.else_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, not-equal, branch and slot returns actually built
/// for the terminal two-name inequality, then require those figures to match
/// the pinned budget. `finish` repeats the instruction and local checks.
fn terminal_two_name_inequality_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_inequality::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Eq(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must emit one comparison, one branch and two slot returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality comparison must negate an equality",
        ));
    };
    let Expr::Eq(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality comparison must be not-equal",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality must compare the two slots in source order",
        ));
    }
    let arm_slot = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Var(index),
                ..
            },
        ] => Some(*index),
        _ => None,
    };
    let named = |returns_first| if returns_first { first } else { second };
    if arm_slot(then_branch) != Some(named(witness.then_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality then arm does not read the pinned slot",
        ));
    }
    if arm_slot(else_branch) != Some(named(witness.else_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name inequality else arm does not read the pinned slot",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, equality, branch and slot returns actually built for
/// the terminal two-name equality with named arms, then require those figures
/// to match the pinned budget. `finish` repeats the instruction and local
/// checks.
fn terminal_two_name_eq_arms_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_eq_arms::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Eq(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must emit one comparison, one branch and two slot returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must branch on the comparison",
        ));
    };
    let Expr::Eq(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms comparison must be equality",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms must compare the two slots in source order",
        ));
    }
    let arm_slot = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Var(index),
                ..
            },
        ] => Some(*index),
        _ => None,
    };
    let named = |returns_first| if returns_first { first } else { second };
    if arm_slot(then_branch) != Some(named(witness.then_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms then arm does not read the pinned slot",
        ));
    }
    if arm_slot(else_branch) != Some(named(witness.else_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality arms else arm does not read the pinned slot",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated greater-than, branch and slot returns
/// actually built for the terminal two-name less-or-equal, then require those
/// figures to match the pinned budget. `finish` repeats the instruction and
/// local checks.
fn terminal_two_name_le_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_le::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Gt(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must emit one comparison, one branch and two slot returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal comparison must negate a greater-than",
        ));
    };
    let Expr::Gt(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must encode <= as not-greater-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal must compare the two slots in source order",
        ));
    }
    let arm_slot = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Var(index),
                ..
            },
        ] => Some(*index),
        _ => None,
    };
    let named = |returns_first| if returns_first { first } else { second };
    if arm_slot(then_branch) != Some(named(witness.then_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal then arm does not read the pinned slot",
        ));
    }
    if arm_slot(else_branch) != Some(named(witness.else_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal else arm does not read the pinned slot",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch and slot returns actually built
/// for the terminal local arms, then require those figures to match the pinned
/// budget. `finish` repeats the instruction and local checks.
fn terminal_local_arms_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_local_arms::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Lt(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must emit one comparison, one branch and two slot returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must branch on the comparison",
        ));
    };
    let Expr::Lt(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms comparison must be less-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms must compare the two slots in source order",
        ));
    }
    let arm_slot = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Var(index),
                ..
            },
        ] => Some(*index),
        _ => None,
    };
    let named = |returns_first| if returns_first { first } else { second };
    if arm_slot(then_branch) != Some(named(witness.then_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms then arm does not read the pinned slot",
        ));
    }
    if arm_slot(else_branch) != Some(named(witness.else_returns_first)) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local arms else arm does not read the pinned slot",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch and scalar returns actually built
/// for the terminal local-literal branch, then require those figures to match
/// the pinned budget. `finish` repeats the instruction and local checks.
fn terminal_local_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_local_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Lt(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal branch must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal branch must branch on the comparison",
        ));
    };
    let Expr::Lt(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal comparison must be less-than",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal branch must compare the slot with the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(then_value),
            ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal then arm must return the pinned literal",
        ));
    };
    if then_value.to_bits() != witness.then_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal then arm does not match the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local-literal else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-or-equal, branch and two literal returns
/// actually built for the terminal less-or-equal literal branch, then require
/// that count to equal the pinned budget.
///
/// The less-or-equal is `Not(Gt(left, right))` in source order. A bare `Gt`,
/// a `Lt`, or a `Not` of anything else is not this comparison. The at-most-zero
/// checker is not called: that seal's encoding stays in its own function.
fn terminal_le_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_le_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    for stmt in stmts {
        statements = statements.saturating_add(1);
        if let Stmt::IfElse {
            then_branch,
            else_branch,
            ..
        } = stmt
        {
            statements = statements.saturating_add(then_branch.len() as u32);
            statements = statements.saturating_add(else_branch.len() as u32);
        }
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch stored a value other than the pinned initialiser",
        ));
    }
    let Stmt::IfElse {
        condition: Expr::Not(negated),
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch must compare with one less-or-equal",
        ));
    };
    let Expr::Gt(left, right) = negated.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch must encode <= as not-greater-than",
        ));
    };
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    let Expr::Float(compared) = literal else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch compared a non-literal",
        ));
    };
    if compared.to_bits() != witness.compared || !matches!(name, Expr::Var(index) if *index == slot)
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal branch compared a value other than the pinned literal and slot",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(then_value),
            ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal then arm must return the pinned literal",
        ));
    };
    if then_value.to_bits() != witness.then_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal then arm does not match the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal literal else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

fn terminal_not_equal_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_not_equal_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    for stmt in stmts {
        statements = statements.saturating_add(1);
        if let Stmt::IfElse {
            then_branch,
            else_branch,
            ..
        } = stmt
        {
            statements = statements.saturating_add(then_branch.len() as u32);
            statements = statements.saturating_add(else_branch.len() as u32);
        }
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch stored a value other than the pinned initialiser",
        ));
    }
    let Stmt::IfElse {
        condition: Expr::Not(negated),
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch must compare with one not-equal",
        ));
    };
    let Expr::Eq(left, right) = negated.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch must encode ~= as not-equal",
        ));
    };
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    let Expr::Float(compared) = literal else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch compared a non-literal",
        ));
    };
    if compared.to_bits() != witness.compared || !matches!(name, Expr::Var(index) if *index == slot)
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal branch compared a value other than the pinned literal and slot",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(then_value),
            ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal then arm must return the pinned literal",
        ));
    };
    if then_value.to_bits() != witness.then_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal then arm does not match the pinned literal",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal literal else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated greater-than, branch and scalar returns
/// actually built for the terminal two-name less-or-equal with literal arms,
/// then require those figures to match the pinned budget. `finish` repeats
/// the instruction and local checks.
fn terminal_two_name_le_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_le_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Gt(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must emit one comparison, one branch and two scalar returns",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal comparison must negate a greater-than",
        ));
    };
    let Expr::Gt(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must encode <= as not-greater-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal must compare the two slots in source order",
        ));
    }
    let arm_bits = |arm: &[Stmt]| match arm {
        [
            Stmt::Expr {
                expr: Expr::Float(value),
                ..
            },
        ] => Some(value.to_bits()),
        _ => None,
    };
    if arm_bits(then_branch) != Some(witness.then_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal then arm does not match the pinned literal",
        ));
    }
    if arm_bits(else_branch) != Some(witness.else_value) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal literal else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch, named-slot return and literal
/// return actually built for the terminal two-name mixed-arms branch, then
/// require those figures to match the pinned budget. `finish` repeats the
/// instruction and local checks.
fn terminal_two_name_lt_mixed_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_lt_mixed::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Lt(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must emit one comparison, one branch, one named-slot return and one literal return",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must branch on the comparison",
        ));
    };
    let Expr::Lt(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms comparison must be less-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must compare the two slots in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms then arm must be one scalar return",
        ));
    };
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms else arm must be one scalar return",
        ));
    };
    let named_slot = if witness.named_returns_first {
        first
    } else {
        second
    };
    let named_ok = |expr: &Expr| is_slot(expr, named_slot);
    let literal_ok =
        |expr: &Expr| matches!(expr, Expr::Float(value) if value.to_bits() == witness.arm_literal);
    let (then_ok, else_ok) = if witness.then_returns_named {
        (named_ok(then_expr), literal_ok(else_expr))
    } else {
        (literal_ok(then_expr), named_ok(else_expr))
    };
    if !then_ok || !else_ok {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-than mixed arms must return the pinned slot from one arm and the pinned literal from the other",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated equality, branch, named-slot return and
/// literal return actually built for the terminal two-name not-equal mixed
/// arms, then require those figures to match the pinned budget. `finish`
/// repeats the instruction and local checks.
fn terminal_two_name_ne_mixed_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_ne_mixed::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Eq(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must emit one comparison, one branch, one named-slot return and one literal return",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms comparison must negate an equality",
        ));
    };
    let Expr::Eq(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms comparison must be not-equal",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must compare the two slots in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms then arm must be one scalar return",
        ));
    };
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms else arm must be one scalar return",
        ));
    };
    let named_slot = if witness.named_returns_first {
        first
    } else {
        second
    };
    let named_ok = |expr: &Expr| is_slot(expr, named_slot);
    let literal_ok =
        |expr: &Expr| matches!(expr, Expr::Float(value) if value.to_bits() == witness.arm_literal);
    let (then_ok, else_ok) = if witness.then_returns_named {
        (named_ok(then_expr), literal_ok(else_expr))
    } else {
        (literal_ok(then_expr), named_ok(else_expr))
    };
    if !then_ok || !else_ok {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name not-equal mixed arms must return the pinned slot from one arm and the pinned literal from the other",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, equality, branch, named-slot return and literal
/// return actually built for the terminal two-name equality mixed arms, then
/// require those figures to match the pinned budget. `finish` repeats the
/// instruction and local checks.
fn terminal_two_name_eq_mixed_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_eq_mixed::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Eq(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must emit one comparison, one branch, one named-slot return and one literal return",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must branch on the comparison",
        ));
    };
    let Expr::Eq(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms comparison must be equality",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must compare the two slots in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms then arm must be one scalar return",
        ));
    };
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms else arm must be one scalar return",
        ));
    };
    let named_slot = if witness.named_returns_first {
        first
    } else {
        second
    };
    let named_ok = |expr: &Expr| is_slot(expr, named_slot);
    let literal_ok =
        |expr: &Expr| matches!(expr, Expr::Float(value) if value.to_bits() == witness.arm_literal);
    let (then_ok, else_ok) = if witness.then_returns_named {
        (named_ok(then_expr), literal_ok(else_expr))
    } else {
        (literal_ok(then_expr), named_ok(else_expr))
    };
    if !then_ok || !else_ok {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name equality mixed arms must return the pinned slot from one arm and the pinned literal from the other",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated greater-than, branch, named-slot return and
/// literal return actually built for the terminal two-name less-or-equal mixed
/// arms, then require those figures to match the pinned budget. `finish`
/// repeats the instruction and local checks.
fn terminal_two_name_le_mixed_instructions(
    stmts: &[Stmt],
    locals: u32,
    first: LocalSlot,
    second: LocalSlot,
    witness: &super::plan::terminal_two_name_le_mixed::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Gt(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must emit one comparison, one branch, one named-slot return and one literal return",
        ));
    }
    let [first_store, second_store, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must emit two local stores and one branch",
        ));
    };
    let stored = |stmt: &Stmt| match stmt {
        Stmt::Let {
            index,
            expr: Expr::Float(value),
            ..
        } => Some((*index, value.to_bits())),
        _ => None,
    };
    let Some((first_slot, first_bits)) = stored(first_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must store the first initialiser",
        ));
    };
    let Some((second_slot, second_bits)) = stored(second_store) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must store the second initialiser",
        ));
    };
    if first_slot != first
        || second_slot != second
        || first_bits != witness.initialisers[0]
        || second_bits != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms stores must be the pinned initialiser slots",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must branch on the comparison",
        ));
    };
    let Expr::Not(compared) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms comparison must negate a greater-than",
        ));
    };
    let Expr::Gt(left, right) = compared.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must encode <= as not-greater-than",
        ));
    };
    let is_slot = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(index) if *index == slot);
    let (left_slot, right_slot) = if witness.first_on_left {
        (first, second)
    } else {
        (second, first)
    };
    if !is_slot(left, left_slot) || !is_slot(right, right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must compare the two slots in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms then arm must be one scalar return",
        ));
    };
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms else arm must be one scalar return",
        ));
    };
    let named_slot = if witness.named_returns_first {
        first
    } else {
        second
    };
    let named_ok = |expr: &Expr| is_slot(expr, named_slot);
    let literal_ok =
        |expr: &Expr| matches!(expr, Expr::Float(value) if value.to_bits() == witness.arm_literal);
    let (then_ok, else_ok) = if witness.then_returns_named {
        (named_ok(then_expr), literal_ok(else_expr))
    } else {
        (literal_ok(then_expr), named_ok(else_expr))
    };
    if !then_ok || !else_ok {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two-name less-or-equal mixed arms must return the pinned slot from one arm and the pinned literal from the other",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, equality, branch, named-slot return and literal
/// return actually built for the terminal equality name-then branch, then
/// require those figures to match the pinned budget. `finish` repeats the
/// instruction and local checks.
fn terminal_eq_name_then_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_eq_name_then::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut named_returns = 0u32;
    let mut literal_returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Eq(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        named_returns: &mut u32,
        literal_returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(
                        child,
                        statements,
                        comparisons,
                        branches,
                        named_returns,
                        literal_returns,
                    );
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *named_returns = named_returns.saturating_add(1),
            Stmt::Expr {
                expr: Expr::Float(_),
                ..
            } => *literal_returns = literal_returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut named_returns,
            &mut literal_returns,
        );
    }
    if comparisons != 1 || branches != 1 || named_returns != 1 || literal_returns != 1 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then branch must emit one equality, one branch, one named-slot return and one literal return",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then branch must branch on the comparison",
        ));
    };
    let Expr::Eq(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then comparison must be equality",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then branch must compare the slot with the pinned literal in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then then arm must return the named slot",
        ));
    };
    if !is_slot(then_expr) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then then arm does not return the pinned slot",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal equality name-then else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated greater-than, branch, named-slot return and
/// literal return actually built for the terminal less-or-equal name-then
/// branch, then require those figures to match the pinned budget. `finish`
/// repeats the instruction and local checks.
///
/// The less-or-equal is `Not(Gt(left, right))` in source order. A bare `Gt`,
/// a `Lt`, or a `Not` of anything else is not this comparison. The
/// less-or-equal literal checker is not called: that seal's encoding stays in
/// its own function, and that function still returns a literal from each arm.
fn terminal_le_name_then_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_le_name_then::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut named_returns = 0u32;
    let mut literal_returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Gt(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        named_returns: &mut u32,
        literal_returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(
                        child,
                        statements,
                        comparisons,
                        branches,
                        named_returns,
                        literal_returns,
                    );
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *named_returns = named_returns.saturating_add(1),
            Stmt::Expr {
                expr: Expr::Float(_),
                ..
            } => *literal_returns = literal_returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut named_returns,
            &mut literal_returns,
        );
    }
    if comparisons != 1 || branches != 1 || named_returns != 1 || literal_returns != 1 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then branch must emit one negated greater-than, one branch, one named-slot return and one literal return",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then branch must branch on the comparison",
        ));
    };
    let Expr::Not(negated) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then comparison must negate a greater-than",
        ));
    };
    let Expr::Gt(left, right) = negated.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then comparison must encode <= as not-greater-than",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then branch must compare the slot with the pinned literal in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then then arm must return the named slot",
        ));
    };
    if !is_slot(then_expr) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then then arm does not return the pinned slot",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal less-or-equal name-then else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, negated equality, branch, named-slot return and
/// literal return actually built for the terminal not-equal name-then branch,
/// then require those figures to match the pinned budget. `finish` repeats
/// the instruction and local checks.
///
/// The not-equal is `Not(Eq(left, right))` in source order. A bare `Eq`, a
/// `Gt`, or a `Not` of anything else is not this comparison. The not-equal
/// literal checker is not called: that seal's encoding stays in its own
/// function, and that function still returns a literal from each arm.
fn terminal_ne_name_then_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_ne_name_then::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut named_returns = 0u32;
    let mut literal_returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Not(inner) = expr
            && let Expr::Eq(left, right) = inner.as_ref()
        {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        named_returns: &mut u32,
        literal_returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(
                        child,
                        statements,
                        comparisons,
                        branches,
                        named_returns,
                        literal_returns,
                    );
                }
            }
            Stmt::Expr {
                expr: Expr::Var(_), ..
            } => *named_returns = named_returns.saturating_add(1),
            Stmt::Expr {
                expr: Expr::Float(_),
                ..
            } => *literal_returns = literal_returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut named_returns,
            &mut literal_returns,
        );
    }
    if comparisons != 1 || branches != 1 || named_returns != 1 || literal_returns != 1 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then branch must emit one negated equality, one branch, one named-slot return and one literal return",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then branch must branch on the comparison",
        ));
    };
    let Expr::Not(negated) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then comparison must negate an equality",
        ));
    };
    let Expr::Eq(left, right) = negated.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then comparison must encode ~= as not-equal",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then branch must compare the slot with the pinned literal in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then then arm must return the named slot",
        ));
    };
    if !is_slot(then_expr) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then then arm does not return the pinned slot",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(else_value),
            ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then else arm must return the pinned literal",
        ));
    };
    if else_value.to_bits() != witness.else_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal not-equal name-then else arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch and literal return actually built
/// for the terminal guard-return branch, then require those figures to match
/// the pinned budget. The else arm must be empty and the if must be the last
/// statement, so the other path reaches the end of the chunk. `finish` repeats
/// the instruction and local checks.
fn terminal_guard_return_instructions(
    stmts: &[Stmt],
    allocated: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_guard_return::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    fn walk(stmts: &[Stmt], statements: &mut u32) {
        for stmt in stmts {
            *statements = statements.saturating_add(1);
            if let Stmt::IfElse {
                then_branch,
                else_branch,
                ..
            } = stmt
            {
                walk(then_branch, statements);
                walk(else_branch, statements);
            }
        }
    }
    let mut statements = 0u32;
    walk(stmts, &mut statements);
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch must be the let and the if, with nothing after the if",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(initialiser),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch must store the pinned initialiser",
        ));
    };
    if *stored_slot != slot || initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch does not match the pinned local",
        ));
    }
    let Stmt::IfElse {
        condition: Expr::Lt(left, right),
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch must be one source-order less-than",
        ));
    };
    // The empty else is the branch to the end of this statement list, and the
    // if is the last statement, so that path is the end of the chunk.
    if !else_branch.is_empty() {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch other path must reach the chunk end",
        ));
    }
    let compared = witness.compared;
    let literal_side =
        |expr: &Expr| matches!(expr, Expr::Float(value) if value.to_bits() == compared);
    let local_side = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let source_order = if witness.literal_on_left {
        literal_side(left.as_ref()) && local_side(right.as_ref())
    } else {
        local_side(left.as_ref()) && literal_side(right.as_ref())
    };
    if !source_order {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch does not keep the source operand order",
        ));
    }
    let [
        Stmt::Expr {
            expr: Expr::Float(then_value),
            ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch then arm must return the pinned literal",
        ));
    };
    if then_value.to_bits() != witness.then_value {
        return Err(EmitError::TargetShapeMismatch(
            "terminal guard-return branch then arm does not match the pinned literal",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if allocated != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: allocated,
        });
    }
    Ok(statements)
}

/// Count the statements, less-than, branch, named-slot return and literal
/// return actually built for the terminal mixed-arms branch, then require
/// those figures to match the pinned budget. `finish` repeats the instruction
/// and local checks.
fn terminal_mixed_arms_instructions(
    stmts: &[Stmt],
    locals: u32,
    slot: LocalSlot,
    witness: &super::plan::terminal_mixed_arms::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let mut statements = 0u32;
    let mut comparisons = 0u32;
    let mut branches = 0u32;
    let mut returns = 0u32;
    fn walk_expr(expr: &Expr, comparisons: &mut u32) {
        if let Expr::Lt(left, right) = expr {
            *comparisons = comparisons.saturating_add(1);
            walk_expr(left, comparisons);
            walk_expr(right, comparisons);
        }
    }
    fn walk_stmt(
        stmt: &Stmt,
        statements: &mut u32,
        comparisons: &mut u32,
        branches: &mut u32,
        returns: &mut u32,
    ) {
        *statements = statements.saturating_add(1);
        match stmt {
            Stmt::IfElse {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                *branches = branches.saturating_add(1);
                walk_expr(condition, comparisons);
                for child in then_branch.iter().chain(else_branch.iter()) {
                    walk_stmt(child, statements, comparisons, branches, returns);
                }
            }
            Stmt::Expr {
                expr: Expr::Float(_) | Expr::Var(_),
                ..
            } => *returns = returns.saturating_add(1),
            Stmt::Let { expr, .. } => walk_expr(expr, comparisons),
            _ => {}
        }
    }
    for stmt in stmts {
        walk_stmt(
            stmt,
            &mut statements,
            &mut comparisons,
            &mut branches,
            &mut returns,
        );
    }
    if comparisons != 1 || branches != 1 || returns != 2 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must emit one comparison, one branch, one named-slot return and one literal return",
        ));
    }
    let [stored, branch] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must emit one local store and one branch",
        ));
    };
    let Stmt::Let {
        index: stored_slot,
        expr: Expr::Float(stored_value),
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must store the initialiser",
        ));
    };
    if *stored_slot != slot || stored_value.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms store must be the pinned initialiser slot",
        ));
    }
    let Stmt::IfElse {
        condition,
        then_branch,
        else_branch,
        ..
    } = branch
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must branch on the comparison",
        ));
    };
    let Expr::Lt(left, right) = condition else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms comparison must be less-than",
        ));
    };
    let float_is =
        |expr: &Expr, bits: u64| matches!(expr, Expr::Float(value) if value.to_bits() == bits);
    let is_slot = |expr: &Expr| matches!(expr, Expr::Var(index) if *index == slot);
    let (literal, name) = if witness.literal_on_left {
        (left.as_ref(), right.as_ref())
    } else {
        (right.as_ref(), left.as_ref())
    };
    if !float_is(literal, witness.compared) || !is_slot(name) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must compare the slot with the pinned literal in source order",
        ));
    }
    let [
        Stmt::Expr {
            expr: then_expr, ..
        },
    ] = then_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms then arm must be one scalar return",
        ));
    };
    let [
        Stmt::Expr {
            expr: else_expr, ..
        },
    ] = else_branch.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms else arm must be one scalar return",
        ));
    };
    let named_ok = |expr: &Expr| is_slot(expr);
    let literal_ok = |expr: &Expr| float_is(expr, witness.arm_literal);
    let (then_ok, else_ok) = if witness.then_returns_local {
        (named_ok(then_expr), literal_ok(else_expr))
    } else {
        (literal_ok(then_expr), named_ok(else_expr))
    };
    if !then_ok || !else_ok {
        return Err(EmitError::TargetShapeMismatch(
            "terminal mixed-arms branch must return the pinned slot from one arm and the pinned literal from the other",
        ));
    }
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the lets, the add and the scalar return actually built for the
/// two-name local, then require those figures to match the pinned budget.
/// `finish` repeats the instruction and local checks.
fn two_name_local_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::two_name_local::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [left, right, sum, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local must emit two literal lets, one sum let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        expr: Expr::Float(left_value),
        ..
    } = left
    else {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local must store the first literal",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        expr: Expr::Float(right_value),
        ..
    } = right
    else {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local must store the second literal",
        ));
    };
    if left_value.to_bits() != witness.literals[0] || right_value.to_bits() != witness.literals[1] {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local literals must be the pinned initialisers",
        ));
    }
    let Stmt::Let {
        index: sum_slot,
        expr: Expr::Add(add_left, add_right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local must add the two slots",
        ));
    };
    if !matches!(add_left.as_ref(), Expr::Var(slot) if slot == left_slot)
        || !matches!(add_right.as_ref(), Expr::Var(slot) if slot == right_slot)
    {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local add must read the two literal slots",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_slot),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local must return the sum slot",
        ));
    };
    if returned_slot != sum_slot {
        return Err(EmitError::TargetShapeMismatch(
            "two-name local return must be the sum slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the table, the two saved reads, the two saved indices, the two
/// writes, the two post-write reads, the sum and the scalar load. The reads
/// and index lets must precede both writes, and the writes must load those
/// saved slots rather than a fresh read. `finish` repeats the budget checks.
fn parallel_index_value_swap_instructions(
    stmts: &[Stmt],
    locals: u32,
    table: LocalSlot,
    saved_right: LocalSlot,
    saved_left: LocalSlot,
    index_left: LocalSlot,
    index_right: LocalSlot,
    read_first: LocalSlot,
    read_second: LocalSlot,
    sum: LocalSlot,
    witness: &super::plan::parallel_index_value_swap::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        made,
        first_edge,
        second_edge,
        save_right,
        save_left,
        key_left,
        key_right,
        write_left,
        write_right,
        after_first,
        after_second,
        summed,
        returned,
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "constant index swap must save both values and both indices before either write",
        ));
    };
    let (made_slot, made_expr) = float_or_call_let(made, None)?;
    require_host(made_expr, "lua_internal::new_table", 0)?;
    if made_slot != table {
        return Err(EmitError::TargetShapeMismatch(
            "constant index swap table let does not own the table slot",
        ));
    }
    require_initial_edge(first_edge, table, 1.0, witness.first)?;
    require_initial_edge(second_edge, table, 2.0, witness.second)?;
    require_saved_read(save_right, table, saved_right, 2.0)?;
    require_saved_read(save_left, table, saved_left, 1.0)?;
    require_index_let(key_left, index_left, 1.0)?;
    require_index_let(key_right, index_right, 2.0)?;
    require_saved_write(write_left, table, index_left, saved_right)?;
    require_saved_write(write_right, table, index_right, saved_left)?;
    require_saved_read(after_first, table, read_first, 1.0)?;
    require_saved_read(after_second, table, read_second, 2.0)?;
    require_scaled_sum(summed, sum, read_first, witness.scale, read_second)?;
    require_loaded(returned, sum)?;
    statement_budget(stmts.len() as u32, locals, budget)
}

/// Count the table, the index local, the three saves, the write, the index
/// assign, the two post-write reads, the sum and the scalar load. The index
/// copy must precede both the write and the assign, and the write must load
/// that copy rather than the slot the assign overwrites.
fn parallel_index_saved_index_instructions(
    stmts: &[Stmt],
    locals: u32,
    table: LocalSlot,
    index: LocalSlot,
    saved_value: LocalSlot,
    saved_assigned: LocalSlot,
    saved_index: LocalSlot,
    read_first: LocalSlot,
    read_second: LocalSlot,
    sum: LocalSlot,
    witness: &super::plan::parallel_index_saved_index::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        made,
        first_edge,
        second_edge,
        declared,
        value,
        assigned,
        copied,
        written,
        stored,
        after_first,
        after_second,
        summed,
        returned,
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "saved index write must copy the index before the table store and the local assign",
        ));
    };
    let (made_slot, made_expr) = float_or_call_let(made, None)?;
    require_host(made_expr, "lua_internal::new_table", 0)?;
    if made_slot != table {
        return Err(EmitError::TargetShapeMismatch(
            "saved index write table let does not own the table slot",
        ));
    }
    require_initial_edge(first_edge, table, 1.0, witness.first)?;
    require_initial_edge(second_edge, table, 2.0, witness.second)?;
    require_index_let(declared, index, f64::from_bits(witness.index_init))?;
    require_index_let(value, saved_value, f64::from_bits(witness.written))?;
    require_index_let(assigned, saved_assigned, f64::from_bits(witness.assigned))?;
    let (copied_slot, copied_expr) = float_or_call_let(copied, Some(TypeSchema::Float))?;
    if copied_slot != saved_index || var_of(copied_expr)? != index {
        return Err(EmitError::TargetShapeMismatch(
            "saved index write must copy the declared index before either store",
        ));
    }
    require_saved_write(written, table, saved_index, saved_value)?;
    let (stored_slot, stored_expr) = assign_expr(stored)?;
    if stored_slot != index || var_of(stored_expr)? != saved_assigned {
        return Err(EmitError::TargetShapeMismatch(
            "saved index write must assign the saved literal, not a reread index",
        ));
    }
    require_saved_read(after_first, table, read_first, 1.0)?;
    require_saved_read(after_second, table, read_second, 2.0)?;
    require_saved_index_sum(
        summed,
        sum,
        read_first,
        witness.first_scale,
        read_second,
        witness.second_scale,
        index,
    )?;
    require_loaded(returned, sum)?;
    statement_budget(stmts.len() as u32, locals, budget)
}

fn require_host(expr: &Expr, name: &str, arity: usize) -> Result<(), EmitError> {
    let args = hosted(expr, name)?;
    if args.len() != arity {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index host call has the wrong arity",
        ));
    }
    Ok(())
}

fn hosted<'a>(expr: &'a Expr, name: &str) -> Result<&'a [Expr], EmitError> {
    let Expr::Call(_, generics, args, Some(resolution), None) = expr else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index host call must be one resolved call",
        ));
    };
    if !generics.is_empty() || resolution.name != name {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index host call is not the pinned operation",
        ));
    }
    Ok(args)
}

fn var_of(expr: &Expr) -> Result<LocalSlot, EmitError> {
    match expr {
        Expr::Var(slot) => Ok(*slot),
        _ => Err(EmitError::TargetShapeMismatch(
            "parallel index operand must load a saved slot",
        )),
    }
}

fn float_or_call_let<'a>(
    stmt: &'a Stmt,
    schema: Option<TypeSchema>,
) -> Result<(LocalSlot, &'a Expr), EmitError> {
    let Stmt::Let {
        index,
        declared_schema,
        expr,
        ..
    } = stmt
    else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index save must be a let",
        ));
    };
    if declared_schema != &schema {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index let schema does not match the pinned slot",
        ));
    }
    Ok((*index, expr))
}

fn assign_expr(stmt: &Stmt) -> Result<(LocalSlot, &Expr), EmitError> {
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index,
        expr,
        ..
    } = stmt
    else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index store must be an assign",
        ));
    };
    Ok((*index, expr))
}

fn require_initial_edge(
    stmt: &Stmt,
    table: LocalSlot,
    key: f64,
    bits: u64,
) -> Result<(), EmitError> {
    let (slot, expr) = assign_expr(stmt)?;
    let args = hosted(expr, "lua_internal::set_edge")?;
    let [owner, index, value] = args else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index initial edge must set one numeric field",
        ));
    };
    if slot != table
        || var_of(owner)? != table
        || float_bits(index)? != key.to_bits()
        || float_bits(value)? != bits
    {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index initial edge does not match the pinned literal",
        ));
    }
    Ok(())
}

fn require_saved_read(
    stmt: &Stmt,
    table: LocalSlot,
    saved: LocalSlot,
    key: f64,
) -> Result<(), EmitError> {
    let (slot, expr) = float_or_call_let(stmt, Some(TypeSchema::Float))?;
    let args = hosted(expr, "lua_internal::read_number")?;
    let [owner, index] = args else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index saved read must read one numeric field",
        ));
    };
    if slot != saved || var_of(owner)? != table || float_bits(index)? != key.to_bits() {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index saved read does not load the pinned slot",
        ));
    }
    Ok(())
}

fn require_index_let(stmt: &Stmt, saved: LocalSlot, key: f64) -> Result<(), EmitError> {
    let (slot, expr) = float_or_call_let(stmt, Some(TypeSchema::Float))?;
    if slot != saved || float_bits(expr)? != key.to_bits() {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index saved key must be the pinned literal",
        ));
    }
    Ok(())
}

fn require_saved_write(
    stmt: &Stmt,
    table: LocalSlot,
    key: LocalSlot,
    value: LocalSlot,
) -> Result<(), EmitError> {
    let (slot, expr) = assign_expr(stmt)?;
    let args = hosted(expr, "lua_internal::set_edge")?;
    let [owner, index, stored] = args else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index write must set one saved field",
        ));
    };
    if slot != table || var_of(owner)? != table || var_of(index)? != key || var_of(stored)? != value
    {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index write must load the saved index and the saved value",
        ));
    }
    Ok(())
}

fn require_scaled_sum(
    stmt: &Stmt,
    sum: LocalSlot,
    left: LocalSlot,
    scale: u64,
    right: LocalSlot,
) -> Result<(), EmitError> {
    let (slot, expr) = float_or_call_let(stmt, Some(TypeSchema::Float))?;
    let Expr::Add(product, second) = expr else {
        return Err(EmitError::TargetShapeMismatch(
            "constant index swap sum must add the scaled first read to the second",
        ));
    };
    let Expr::Mul(first, literal) = product.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "constant index swap sum must scale the post-write first read",
        ));
    };
    if slot != sum
        || var_of(first)? != left
        || float_bits(literal)? != scale
        || var_of(second)? != right
    {
        return Err(EmitError::TargetShapeMismatch(
            "constant index swap sum must use the post-write reads, not the saved values",
        ));
    }
    Ok(())
}

fn require_saved_index_sum(
    stmt: &Stmt,
    sum: LocalSlot,
    first: LocalSlot,
    first_scale: u64,
    second: LocalSlot,
    second_scale: u64,
    index: LocalSlot,
) -> Result<(), EmitError> {
    let (slot, expr) = float_or_call_let(stmt, Some(TypeSchema::Float))?;
    let Expr::Add(scaled, tail) = expr else {
        return Err(EmitError::TargetShapeMismatch(
            "saved index sum must add the scaled reads to the updated index",
        ));
    };
    let Expr::Add(left, right) = scaled.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "saved index sum must add the two scaled post-write reads",
        ));
    };
    let Expr::Mul(left_read, left_scale) = left.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "saved index sum must scale the post-write first read",
        ));
    };
    let Expr::Mul(right_read, right_scale) = right.as_ref() else {
        return Err(EmitError::TargetShapeMismatch(
            "saved index sum must scale the post-write second read",
        ));
    };
    if slot != sum
        || var_of(left_read)? != first
        || float_bits(left_scale)? != first_scale
        || var_of(right_read)? != second
        || float_bits(right_scale)? != second_scale
        || var_of(tail)? != index
    {
        return Err(EmitError::TargetShapeMismatch(
            "saved index sum must use the post-write reads and the updated index slot",
        ));
    }
    Ok(())
}

fn require_loaded(stmt: &Stmt, sum: LocalSlot) -> Result<(), EmitError> {
    let Stmt::Expr {
        expr: Expr::Var(slot),
        ..
    } = stmt
    else {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index return must load the computed sum",
        ));
    };
    if *slot != sum {
        return Err(EmitError::TargetShapeMismatch(
            "parallel index return loads a different slot",
        ));
    }
    Ok(())
}

fn float_bits(expr: &Expr) -> Result<u64, EmitError> {
    match expr {
        Expr::Float(value) => Ok(value.to_bits()),
        _ => Err(EmitError::TargetShapeMismatch(
            "parallel index literal must be a float",
        )),
    }
}

/// Count the two literal lets, the two reads into held slots, the two
/// write-backs and the scalar return, then require those figures to match
/// the pinned budget. The statement order is the read-before-store pin:
/// both held lets precede both assigns. `finish` repeats the instruction
/// and local checks.
fn local_swap_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::local_swap::Witness,
    budget: &super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        left,
        right,
        held_left,
        held_right,
        store_left,
        store_right,
        returned,
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "local swap must be two lets, two reads, two stores and a return",
        ));
    };
    let literal_let = |stmt: &Stmt, bits: u64| -> Result<LocalSlot, EmitError> {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "local swap initialiser must be a float let",
            ));
        };
        if value.to_bits() != bits {
            return Err(EmitError::TargetShapeMismatch(
                "local swap initialiser does not match the pinned literal",
            ));
        }
        Ok(*index)
    };
    let copy_let = |stmt: &Stmt| -> Result<(LocalSlot, LocalSlot), EmitError> {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Var(source),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "local swap read must be a float let of a declared slot",
            ));
        };
        Ok((*index, *source))
    };
    let left_slot = literal_let(left, witness.literals[0])?;
    let right_slot = literal_let(right, witness.literals[1])?;
    let (held_left_slot, held_left_source) = copy_let(held_left)?;
    let (held_right_slot, held_right_source) = copy_let(held_right)?;
    if held_left_source != left_slot || held_right_source != right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "local swap must read both declared slots before either store",
        ));
    }
    let store = |stmt: &Stmt| -> Result<(LocalSlot, LocalSlot), EmitError> {
        let Stmt::Assign {
            kind: AssignmentKind::Set,
            index,
            expr: Expr::Var(source),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "local swap write-back must assign a held slot",
            ));
        };
        Ok((*index, *source))
    };
    let (stored_left, stored_from_right) = store(store_left)?;
    let (stored_right, stored_from_left) = store(store_right)?;
    if stored_left != left_slot
        || stored_right != right_slot
        || stored_from_right != held_right_slot
        || stored_from_left != held_left_slot
    {
        return Err(EmitError::TargetShapeMismatch(
            "local swap write-back must exchange the held slots",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_slot),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "local swap must return the first declared slot",
        ));
    };
    if *returned_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "local swap return must be the first declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the add into the return slot and the scalar
/// return actually built, then require those figures to match the pinned
/// budget. The add must read the returned slot and the literal; a folded
/// sum is not this shape. `finish` repeats the instruction and local checks.
fn return_local_add_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_add::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let declared = witness.initialisers.len();
    if stmts.len() != declared.saturating_add(2) {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must be one let per declaration, one sum let and one scalar return",
        ));
    }
    let (lets, returned) = stmts.split_at(stmts.len() - 1);
    let (decl_lets, sum_lets) = lets.split_at(declared);
    let mut slots = Vec::with_capacity(declared);
    for (stmt, bits) in decl_lets.iter().zip(&witness.initialisers) {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "return local add initialiser must be a float let",
            ));
        };
        if value.to_bits() != *bits {
            return Err(EmitError::TargetShapeMismatch(
                "return local add initialiser does not match the pinned literal",
            ));
        }
        slots.push(*index);
    }
    if slots.iter().collect::<std::collections::HashSet<_>>().len() != slots.len() {
        return Err(EmitError::TargetShapeMismatch(
            "return local add declarations must use distinct slots",
        ));
    }
    let [sum] = sum_lets else {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must store the sum in one return slot",
        ));
    };
    let Stmt::Let {
        index: sum_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must add the returned slot and the literal",
        ));
    };
    let returned_slot = slots
        .get(witness.returned)
        .ok_or(EmitError::TargetShapeMismatch(
            "return local add has no returned slot",
        ))?;
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.addend) {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must add the pinned literal, not a folded sum",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == returned_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must read the returned local slot",
        ));
    }
    if slots.contains(sum_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must store the sum in the return slot",
        ));
    }
    let [returned] = returned else {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must return the sum slot",
        ));
    };
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local add must return the sum slot",
        ));
    };
    if returned_index != sum_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local add return must be the sum slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the subtraction into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The subtraction must read the two declared slots in source
/// order; a folded difference is not this shape. `finish` repeats the
/// instruction and local checks.
fn return_local_sub_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_sub::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let declared = witness.initialisers.len();
    if declared != 2 || stmts.len() != declared.saturating_add(2) {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must be one let per declaration, one difference let and one scalar return",
        ));
    }
    if witness.left == witness.right || witness.left >= declared || witness.right >= declared {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must subtract two distinct declared slots",
        ));
    }
    let (lets, returned) = stmts.split_at(stmts.len() - 1);
    let (decl_lets, diff_lets) = lets.split_at(declared);
    let mut slots = Vec::with_capacity(declared);
    for (stmt, bits) in decl_lets.iter().zip(&witness.initialisers) {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "return local sub initialiser must be a float let",
            ));
        };
        if value.to_bits() != *bits {
            return Err(EmitError::TargetShapeMismatch(
                "return local sub initialiser does not match the pinned literal",
            ));
        }
        slots.push(*index);
    }
    if slots[0] == slots[1] {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub declarations must use distinct slots",
        ));
    }
    let [difference] = diff_lets else {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must store the difference in one return slot",
        ));
    };
    let Stmt::Let {
        index: diff_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must subtract the two declared slots",
        ));
    };
    let left_slot = slots
        .get(witness.left)
        .ok_or(EmitError::TargetShapeMismatch(
            "return local sub has no left slot",
        ))?;
    let right_slot = slots
        .get(witness.right)
        .ok_or(EmitError::TargetShapeMismatch(
            "return local sub has no right slot",
        ))?;
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must read the left local slot, not a folded difference",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must read the right local slot, not a folded difference",
        ));
    }
    if slots.contains(diff_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must store the difference in the return slot",
        ));
    }
    let [returned] = returned else {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must return the difference slot",
        ));
    };
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub must return the difference slot",
        ));
    };
    if returned_index != diff_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local sub return must be the difference slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the product into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The product must read the two declared slots in source
/// order and apply the pinned operator; a folded product is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_local_product_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_product::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let declared = witness.initialisers.len();
    if declared != 2 || stmts.len() != declared.saturating_add(2) {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must be one let per declaration, one product let and one scalar return",
        ));
    }
    if witness.left == witness.right || witness.left >= declared || witness.right >= declared {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must combine two distinct declared slots",
        ));
    }
    let (lets, returned) = stmts.split_at(stmts.len() - 1);
    let (decl_lets, product_lets) = lets.split_at(declared);
    let mut slots = Vec::with_capacity(declared);
    for (stmt, bits) in decl_lets.iter().zip(&witness.initialisers) {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "return local product initialiser must be a float let",
            ));
        };
        if value.to_bits() != *bits {
            return Err(EmitError::TargetShapeMismatch(
                "return local product initialiser does not match the pinned literal",
            ));
        }
        slots.push(*index);
    }
    if slots[0] == slots[1] {
        return Err(EmitError::TargetShapeMismatch(
            "return local product declarations must use distinct slots",
        ));
    }
    let [product] = product_lets else {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must store the product in one return slot",
        ));
    };
    let Stmt::Let {
        index: product_slot,
        declared_schema: Some(TypeSchema::Float),
        expr,
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must combine the two declared slots",
        ));
    };
    let (left, right) = match (witness.operator, expr) {
        (ProductOp::Mul, Expr::Mul(left, right)) | (ProductOp::Div, Expr::Div(left, right)) => {
            (left, right)
        }
        _ => {
            return Err(EmitError::TargetShapeMismatch(
                "return local product must apply the pinned operator to the two declared slots",
            ));
        }
    };
    let left_slot = slots
        .get(witness.left)
        .ok_or(EmitError::TargetShapeMismatch(
            "return local product has no left slot",
        ))?;
    let right_slot = slots
        .get(witness.right)
        .ok_or(EmitError::TargetShapeMismatch(
            "return local product has no right slot",
        ))?;
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must read the left local slot, not a folded product",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must read the right local slot, not a folded product",
        ));
    }
    if slots.contains(product_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must store the product in the return slot",
        ));
    }
    let [returned] = returned else {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must return the product slot",
        ));
    };
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local product must return the product slot",
        ));
    };
    if returned_index != product_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local product return must be the product slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the remainder into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The modulo must read the two declared slots in source
/// order; a folded remainder is not this shape. `finish` repeats the
/// instruction and local checks.
fn return_two_local_mod_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_two_local_mod::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let declared = witness.initialisers.len();
    if declared != 2 || stmts.len() != declared.saturating_add(2) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must be one let per declaration, one remainder let and one scalar return",
        ));
    }
    if witness.left == witness.right || witness.left >= declared || witness.right >= declared {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must combine two distinct declared slots",
        ));
    }
    let (lets, returned) = stmts.split_at(stmts.len() - 1);
    let (decl_lets, remainder_lets) = lets.split_at(declared);
    let mut slots = Vec::with_capacity(declared);
    for (stmt, bits) in decl_lets.iter().zip(&witness.initialisers) {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "return two local mod initialiser must be a float let",
            ));
        };
        if value.to_bits() != *bits {
            return Err(EmitError::TargetShapeMismatch(
                "return two local mod initialiser does not match the pinned literal",
            ));
        }
        slots.push(*index);
    }
    if slots[0] == slots[1] {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod declarations must use distinct slots",
        ));
    }
    let [remainder] = remainder_lets else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must store the remainder in one return slot",
        ));
    };
    let Stmt::Let {
        index: remainder_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must apply modulo to the two declared slots",
        ));
    };
    let left_slot = slots
        .get(witness.left)
        .ok_or(EmitError::TargetShapeMismatch(
            "return two local mod has no left slot",
        ))?;
    let right_slot = slots
        .get(witness.right)
        .ok_or(EmitError::TargetShapeMismatch(
            "return two local mod has no right slot",
        ))?;
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must read the left local slot, not a folded remainder",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must read the right local slot, not a folded remainder",
        ));
    }
    if slots.contains(remainder_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must store the remainder in the return slot",
        ));
    }
    let [returned] = returned else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must return the remainder slot",
        ));
    };
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod must return the remainder slot",
        ));
    };
    if returned_index != remainder_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return two local mod return must be the remainder slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the modulo stored back into the dividend slot
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The modulo must load the dividend slot and then the
/// divisor slot, first load modulo the second, and store into the dividend
/// slot; a folded remainder is not this shape. `finish` repeats the
/// instruction and local checks.
fn terminal_two_local_mod_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_mod_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [dividend_let, divisor_let, remainder, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: dividend_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(dividend_value),
        ..
    } = dividend_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign dividend must be a float let",
        ));
    };
    let Stmt::Let {
        index: divisor_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(divisor_value),
        ..
    } = divisor_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign divisor must be a float let",
        ));
    };
    if dividend_value.to_bits() != witness.initialisers[0]
        || divisor_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign initialiser does not match the pinned literal",
        ));
    }
    if dividend_slot == divisor_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must modulo the dividend slot over the divisor slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == dividend_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must load the dividend slot first, not a folded remainder",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == divisor_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must load the divisor slot second, not a folded remainder",
        ));
    }
    if stored_slot != dividend_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must store the remainder back into the dividend slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign must read the dividend slot",
        ));
    };
    if returned_index != dividend_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mod assign return must be the dividend slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the division stored back into the dividend slot
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The division must load the dividend slot and then the
/// divisor slot, first load divided by the second, and store into the dividend
/// slot; a folded quotient is not this shape. `finish` repeats the
/// instruction and local checks.
fn terminal_two_local_div_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_div_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [dividend_let, divisor_let, quotient, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: dividend_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(dividend_value),
        ..
    } = dividend_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign dividend must be a float let",
        ));
    };
    let Stmt::Let {
        index: divisor_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(divisor_value),
        ..
    } = divisor_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign divisor must be a float let",
        ));
    };
    if dividend_value.to_bits() != witness.initialisers[0]
        || divisor_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign initialiser does not match the pinned literal",
        ));
    }
    if dividend_slot == divisor_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Div(left, right),
        ..
    } = quotient
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must divide the dividend slot by the divisor slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == dividend_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must load the dividend slot first, not a folded quotient",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == divisor_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must load the divisor slot second, not a folded quotient",
        ));
    }
    if stored_slot != dividend_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must store the quotient back into the dividend slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign must read the dividend slot",
        ));
    };
    if returned_index != dividend_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local div assign return must be the dividend slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Verify the self-add stored back into its declared slot and the terminal
/// read. Both operand nodes stay separate so lowering emits two slot loads.
fn terminal_local_self_add_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_add_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, sum, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must add two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must load the declared slot on the left",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must load the declared slot on the right",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must store the sum back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self add assign return must be the declared slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

/// Verify that the local is the left operand and the pinned integer is the
/// right operand, followed by a store and terminal read of the same slot.
fn terminal_local_add_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_add_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, sum, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must add the declared slot and the integer",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must load the declared slot first",
        ));
    }
    if !matches!(right.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must load the pinned right-hand integer",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must store the sum back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local add assign return must be the declared slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

/// Verify left-to-right loads of the two declaration slots, storage to the
/// first slot and the terminal read of that same slot.
fn terminal_two_local_add_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_add_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [left_let, right_let, sum, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(left_value),
        ..
    } = left_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign left operand must be a float let",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(right_value),
        ..
    } = right_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign right operand must be a float let",
        ));
    };
    if left_value.to_bits() != witness.initialisers[0]
        || right_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign initialisers do not match the pinned literals",
        ));
    }
    if left_slot == right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must add the left slot to the right slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must load the left slot first",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must load the right slot second",
        ));
    }
    if stored_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must store the sum back into the left slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign must read the left slot",
        ));
    };
    if returned_index != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local add assign return must be the left slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

/// Count the declaration lets, the multiplication stored back into the left
/// slot and the terminal read actually built, then require those figures to
/// match the pinned budget. The multiplication must load the left slot and
/// then the right slot, first load multiplied by the second, and store into
/// the left slot; a folded product is not this shape. `finish` repeats the
/// instruction and local checks.
fn terminal_two_local_mul_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_mul_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [left_let, right_let, product, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(left_value),
        ..
    } = left_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign left operand must be a float let",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(right_value),
        ..
    } = right_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign right operand must be a float let",
        ));
    };
    if left_value.to_bits() != witness.initialisers[0]
        || right_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign initialiser does not match the pinned literal",
        ));
    }
    if left_slot == right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mul(left, right),
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must multiply the left slot by the right slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must load the left slot first, not a folded product",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must load the right slot second, not a folded product",
        ));
    }
    if stored_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must store the product back into the left slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign must read the left slot",
        ));
    };
    if returned_index != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local mul assign return must be the left slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the subtraction stored back into the left
/// slot and the terminal read actually built, then require those figures to
/// match the pinned budget. The subtraction must load the left slot and
/// then the right slot, subtract the right load from the first, and store into
/// the left slot; a folded difference is not this shape. `finish` repeats the
/// instruction and local checks.
fn terminal_two_local_sub_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_sub_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [left_let, right_let, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(left_value),
        ..
    } = left_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign left operand must be a float let",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(right_value),
        ..
    } = right_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign right operand must be a float let",
        ));
    };
    if left_value.to_bits() != witness.initialisers[0]
        || right_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign initialiser does not match the pinned literal",
        ));
    }
    if left_slot == right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must subtract the right slot from the left slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must load the left slot first, not a folded difference",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must load the right slot second, not a folded difference",
        ));
    }
    if stored_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must store the difference back into the left slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign must read the left slot",
        ));
    };
    if returned_index != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local sub assign return must be the left slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the comparison stored back into the left slot
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The comparison must load the left slot and then the
/// right slot, in source order, and store the boolean back into the left slot.
/// `<=` is `Not(Gt)`, `~=` is `Not(Eq)`, and `>=` is `Not(Lt)`. A folded `1`
/// or `0` is not this shape. The left let has no declared schema. `finish`
/// repeats the instruction and local checks.
fn terminal_two_local_cmp_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_cmp_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if witness.initialisers.len() != 2 || stmts.len() != 4 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must be two declaration lets, one store and one scalar read",
        ));
    }
    let [left_let, right_let, compared, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must be two declaration lets, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        declared_schema: None,
        expr: Expr::Float(left_value),
        ..
    } = left_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign left operand must be an unschemed float let",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(right_value),
        ..
    } = right_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign right operand must be a float let",
        ));
    };
    if left_value.to_bits() != witness.initialisers[0]
        || right_value.to_bits() != witness.initialisers[1]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign initialiser does not match the pinned literal",
        ));
    }
    if left_slot == right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr,
        ..
    } = compared
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must store a comparison",
        ));
    };
    if !is_source_order_compare(witness.op, expr, *left_slot, *right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must compare the left slot with the right slot in source order",
        ));
    }
    if stored_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must store the boolean back into the left slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign must read the left slot",
        ));
    };
    if returned_index != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local cmp assign return must be the left slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration lets, the sum into the return slot and the scalar
/// return actually built, then require those figures to match the pinned
/// budget. The add must read the two declared slots in source order; a folded
/// sum is not this shape. `finish` repeats the instruction and local checks.
fn return_two_local_sum_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_two_local_sum::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let declared = witness.initialisers.len();
    if declared != 2 || stmts.len() != declared.saturating_add(2) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must be one let per declaration, one sum let and one scalar return",
        ));
    }
    if witness.left == witness.right || witness.left >= declared || witness.right >= declared {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must add two distinct declared slots",
        ));
    }
    let (lets, returned) = stmts.split_at(stmts.len() - 1);
    let (decl_lets, sum_lets) = lets.split_at(declared);
    let mut slots = Vec::with_capacity(declared);
    for (stmt, bits) in decl_lets.iter().zip(&witness.initialisers) {
        let Stmt::Let {
            index,
            declared_schema: Some(TypeSchema::Float),
            expr: Expr::Float(value),
            ..
        } = stmt
        else {
            return Err(EmitError::TargetShapeMismatch(
                "return two local sum initialiser must be a float let",
            ));
        };
        if value.to_bits() != *bits {
            return Err(EmitError::TargetShapeMismatch(
                "return two local sum initialiser does not match the pinned literal",
            ));
        }
        slots.push(*index);
    }
    if slots[0] == slots[1] {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum declarations must use distinct slots",
        ));
    }
    let [sum] = sum_lets else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must store the sum in one return slot",
        ));
    };
    let Stmt::Let {
        index: sum_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must add the two declared slots",
        ));
    };
    let left_slot = slots
        .get(witness.left)
        .ok_or(EmitError::TargetShapeMismatch(
            "return two local sum has no left slot",
        ))?;
    let right_slot = slots
        .get(witness.right)
        .ok_or(EmitError::TargetShapeMismatch(
            "return two local sum has no right slot",
        ))?;
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must read the left local slot, not a folded sum",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must read the right local slot, not a folded sum",
        ));
    }
    if slots.contains(sum_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must store the sum in the return slot",
        ));
    }
    let [returned] = returned else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must return the sum slot",
        ));
    };
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum must return the sum slot",
        ));
    };
    if returned_index != sum_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return two local sum return must be the sum slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the subtraction into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The subtraction must read the declared slot and the literal
/// in source order; a folded difference is not this shape. `finish` repeats
/// the instruction and local checks.
fn return_local_minus_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_minus_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must be one declaration let, one difference let and one scalar return",
        ));
    }
    let [declaration, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must be one declaration let, one difference let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: diff_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must subtract the declared slot and the literal",
        ));
    };
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must subtract the pinned literal, not a folded difference",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must read the declared local slot",
        ));
    }
    if diff_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must store the difference in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal must return the difference slot",
        ));
    };
    if returned_index != diff_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local minus literal return must be the difference slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the product into the return slot and the scalar
/// return actually built, then require those figures to match the pinned
/// budget. The product must read the declared slot and the literal in source
/// order and store into a different slot; a folded product is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_local_times_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_times_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must be one declaration let, one product let and one scalar return",
        ));
    }
    let [declaration, product, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must be one declaration let, one product let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: product_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Mul(left, right),
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must multiply the declared slot and the literal",
        ));
    };
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must multiply the pinned literal, not a folded product",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must read the declared local slot",
        ));
    }
    if product_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must store the product in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal must return the product slot",
        ));
    };
    if returned_index != product_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local times literal return must be the product slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the quotient into the return slot and the scalar
/// return actually built, then require those figures to match the pinned
/// budget. The quotient must read the declared slot and the literal in source
/// order and store into a different slot; a folded quotient is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_local_div_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_div_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must be one declaration let, one quotient let and one scalar return",
        ));
    }
    let [declaration, quotient, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must be one declaration let, one quotient let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: quotient_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Div(left, right),
        ..
    } = quotient
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must divide the declared slot and the literal",
        ));
    };
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must divide the pinned literal, not a folded quotient",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must read the declared local slot",
        ));
    }
    if quotient_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must store the quotient in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal must return the quotient slot",
        ));
    };
    if returned_index != quotient_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local div literal return must be the quotient slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the remainder into the return slot and the scalar
/// return actually built, then require those figures to match the pinned
/// budget. The remainder must read the declared slot and the literal in source
/// order and store into a different slot; a folded remainder is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_local_mod_literal_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_mod_literal::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must be one declaration let, one remainder let and one scalar return",
        ));
    }
    let [declaration, remainder, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must be one declaration let, one remainder let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: remainder_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must take the remainder of the declared slot and the literal",
        ));
    };
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must use the pinned literal, not a folded remainder",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must read the declared local slot",
        ));
    }
    if remainder_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must store the remainder in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal must return the remainder slot",
        ));
    };
    if returned_index != remainder_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local mod literal return must be the remainder slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-sum into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The add must load the declared slot twice; a folded sum or
/// a single load is not this shape. `finish` repeats the instruction and
/// local checks.
fn return_local_self_sum_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_self_sum::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must be one declaration let, one sum let and one scalar return",
        ));
    }
    let [declaration, sum, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must be one declaration let, one sum let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: sum_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Add(left, right),
        ..
    } = sum
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must add two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must load the declared slot on the left, not a folded sum",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must load the declared slot on the right, not a folded sum",
        ));
    }
    if sum_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must store the sum in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum must return the sum slot",
        ));
    };
    if returned_index != sum_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self sum return must be the sum slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-difference into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The subtraction must load the declared slot twice; a folded
/// zero or a single load is not this shape. `finish` repeats the instruction
/// and local checks.
fn return_local_self_diff_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_self_diff::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must be one declaration let, one difference let and one scalar return",
        ));
    }
    let [declaration, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must be one declaration let, one difference let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: difference_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must subtract two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must load the declared slot on the left, not a folded zero",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must load the declared slot on the right, not a folded zero",
        ));
    }
    if difference_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must store the difference in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff must return the difference slot",
        ));
    };
    if returned_index != difference_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self diff return must be the difference slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-product into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The multiply must load the declared slot twice; a folded
/// product or a single load is not this shape. `finish` repeats the
/// instruction and local checks.
fn return_local_self_product_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_self_product::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must be one declaration let, one product let and one scalar return",
        ));
    }
    let [declaration, product, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must be one declaration let, one product let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: product_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Mul(left, right),
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must multiply two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must load the declared slot on the left, not a folded product",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must load the declared slot on the right, not a folded product",
        ));
    }
    if product_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must store the product in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product must return the product slot",
        ));
    };
    if returned_index != product_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self product return must be the product slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-quotient into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The divide must load the declared slot twice, first load
/// divided by the second; a folded quotient or a single load is not this
/// shape. `finish` repeats the instruction and local checks.
fn return_local_self_quotient_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_self_quotient::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must be one declaration let, one quotient let and one scalar return",
        ));
    }
    let [declaration, quotient, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must be one declaration let, one quotient let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: quotient_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Div(left, right),
        ..
    } = quotient
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must divide two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must load the declared slot first, not a folded quotient",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must load the declared slot second, not a folded quotient",
        ));
    }
    if quotient_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must store the quotient in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient must return the quotient slot",
        ));
    };
    if returned_index != quotient_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self quotient return must be the quotient slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-remainder into the return slot and the
/// scalar return actually built, then require those figures to match the
/// pinned budget. The modulo must load the declared slot twice, first load
/// modulo the second; a folded remainder or a single load is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_local_self_remainder_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_local_self_remainder::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must be one declaration let, one remainder let and one scalar return",
        ));
    }
    let [declaration, remainder, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must be one declaration let, one remainder let and one scalar return",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: remainder_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must modulo two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must load the declared slot first, not a folded remainder",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must load the declared slot second, not a folded remainder",
        ));
    }
    if remainder_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must store the remainder in the return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder must return the remainder slot",
        ));
    };
    if returned_index != remainder_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return local self remainder return must be the remainder slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The outer call's left operand is the left literal and its right operand is
/// the inner `concat_strings` call. A left-associative nesting, a folded
/// literal, or a reordered operand is not this shape.
fn return_literal_concat_chain_shape(
    expr: &Expr,
    witness: &super::plan::return_literal_concat_chain::Witness,
) -> Result<(), EmitError> {
    let Expr::Call(_, generics, args, Some(resolution), None) = expr else {
        return Err(EmitError::TargetShapeMismatch(
            "return of \"a\" .. \"b\" .. \"c\" must be one concat_strings call, not a folded literal",
        ));
    };
    if !generics.is_empty() || resolution.name != super::host_owner::CONCAT_STRINGS {
        return Err(EmitError::TargetShapeMismatch(
            "return of \"a\" .. \"b\" .. \"c\" must call concat_strings",
        ));
    }
    let [
        Expr::String(left),
        Expr::Call(_, inner_generics, inner_args, Some(inner), None),
    ] = args.as_slice()
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return of \"a\" .. \"b\" .. \"c\" must concatenate the left literal with the inner call",
        ));
    };
    let [Expr::String(mid), Expr::String(right)] = inner_args.as_slice() else {
        return Err(EmitError::TargetShapeMismatch(
            "the inner concatenation must be two literals, not a folded result",
        ));
    };
    if !inner_generics.is_empty()
        || inner.name != super::host_owner::CONCAT_STRINGS
        || left != &witness.left
        || mid != &witness.mid
        || right != &witness.right
    {
        return Err(EmitError::TargetShapeMismatch(
            "the inner concatenation must be concat_strings of \"b\" and \"c\"",
        ));
    }
    Ok(())
}

/// Count the declaration let, the multiply stored back into that slot and the
/// terminal read actually built, then require those figures to match the
/// pinned budget. The multiply must read the declared slot and the literal in
/// source order and store into that same slot; a folded product is not this
/// shape. `finish` repeats the instruction and local checks.
fn concat_store(expr: &Expr) -> Result<&[Expr], EmitError> {
    let Expr::Call(_, generics, args, Some(resolution), None) = expr else {
        return Err(EmitError::TargetShapeMismatch(
            "string concat assign must be one concat_strings call, not a folded literal",
        ));
    };
    if !generics.is_empty()
        || resolution.name != super::host_owner::CONCAT_STRINGS
        || args.len() != 2
    {
        return Err(EmitError::TargetShapeMismatch(
            "string concat assign must call concat_strings with two operands",
        ));
    }
    Ok(args)
}

fn statement_budget(
    statements: u32,
    locals: u32,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The self-concatenation loads the declared slot twice, stores the call back
/// into that slot, and the last statement reads it. A folded result is not
/// this shape.
fn terminal_local_self_concat_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_concat_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [declared, stored, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must be one let, one store and one read",
        ));
    };
    let Stmt::Let {
        index: slot,
        declared_schema: Some(TypeSchema::String),
        expr: Expr::String(text),
        ..
    } = declared
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must declare a string slot",
        ));
    };
    if text != &witness.text {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr,
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must store the concatenation back",
        ));
    };
    let args = concat_store(expr)?;
    if !matches!(&args[0], Expr::Var(loaded) if loaded == slot)
        || !matches!(&args[1], Expr::Var(loaded) if loaded == slot)
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must load the declared slot twice, not a folded result",
        ));
    }
    if stored_slot != slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must store the result back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign must read the declared slot",
        ));
    };
    if returned_index != slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal self concat assign return must be the declared slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

/// The literal concatenation loads the declared slot, then the right literal,
/// stores the call back, and the last statement reads the slot.
fn terminal_local_concat_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_concat_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [declared, stored, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must be one let, one store and one read",
        ));
    };
    let Stmt::Let {
        index: slot,
        declared_schema: Some(TypeSchema::String),
        expr: Expr::String(text),
        ..
    } = declared
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must declare a string slot",
        ));
    };
    if text != &witness.left {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr,
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must store the concatenation back",
        ));
    };
    let args = concat_store(expr)?;
    if !matches!(&args[0], Expr::Var(loaded) if loaded == slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must load the declared slot first, not a folded result",
        ));
    }
    if !matches!(&args[1], Expr::String(literal) if literal == &witness.right) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must load the right literal second, not a folded result",
        ));
    }
    if stored_slot != slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must store the result back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign must read the declared slot",
        ));
    };
    if returned_index != slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal literal concat assign return must be the declared slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

/// The two-local concatenation loads the left slot then the right slot, stores
/// the call back into the left slot, and the last statement reads that slot.
fn terminal_two_local_concat_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_two_local_concat_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [left_let, right_let, stored, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must be two lets, one store and one read",
        ));
    };
    let Stmt::Let {
        index: left_slot,
        declared_schema: Some(TypeSchema::String),
        expr: Expr::String(left_text),
        ..
    } = left_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign left operand must be a string let",
        ));
    };
    let Stmt::Let {
        index: right_slot,
        declared_schema: Some(TypeSchema::String),
        expr: Expr::String(right_text),
        ..
    } = right_let
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign right operand must be a string let",
        ));
    };
    if [left_text.as_str(), right_text.as_str()]
        != [witness.texts[0].as_str(), witness.texts[1].as_str()]
    {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign initialiser does not match the pinned literal",
        ));
    }
    if left_slot == right_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign declarations must use distinct slots",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr,
        ..
    } = stored
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must store the concatenation back",
        ));
    };
    let args = concat_store(expr)?;
    if !matches!(&args[0], Expr::Var(slot) if slot == left_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must load the left slot first, not a folded result",
        ));
    }
    if !matches!(&args[1], Expr::Var(slot) if slot == right_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must load the right slot second, not a folded result",
        ));
    }
    if stored_slot != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must store the result back into the left slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign must read the left slot",
        ));
    };
    if returned_index != left_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal two local concat assign return must be the left slot",
        ));
    }
    statement_budget(
        u32::try_from(stmts.len()).unwrap_or(u32::MAX),
        locals,
        budget,
    )
}

fn terminal_local_mul_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_mul_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, product, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mul(left, right),
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must multiply the declared slot and the literal",
        ));
    };
    let literal_side = if witness.literal_on_left { left } else { right };
    let local_side = if witness.literal_on_left { right } else { left };
    if !matches!(literal_side.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must multiply the pinned literal, not a folded product",
        ));
    }
    if !matches!(local_side.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must read the declared local slot",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must store the product back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mul assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

fn terminal_local_sub_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_sub_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must subtract the declared slot and the literal",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must load the declared slot first",
        ));
    }
    if !matches!(right.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must subtract the pinned literal, not a folded difference",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must store the difference back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local sub assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-multiply stored back into that slot
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The multiply must load the declared slot twice and
/// store into that same slot; a folded product or a single load is not this
/// shape. `finish` repeats the instruction and local checks.
fn terminal_local_self_mul_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_mul_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, product, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mul(left, right),
        ..
    } = product
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must multiply two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must load the declared slot on the left, not a folded product",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must load the declared slot on the right, not a folded product",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must store the product back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self mul assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-subtract stored back into that slot
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The subtract must load the declared slot twice and
/// store into that same slot; a folded difference or a single load is not this
/// shape. `finish` repeats the instruction and local checks.
fn terminal_local_self_sub_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_sub_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must subtract two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must load the declared slot on the left, not a folded difference",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must load the declared slot on the right, not a folded difference",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must store the difference back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self sub assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-divide stored back into that slot and
/// the terminal read actually built, then require those figures to match the
/// pinned budget. The divide must load the declared slot twice, first load
/// divided by the second, and store into that same slot; a folded quotient or
/// a single load is not this shape. `finish` repeats the instruction and local
/// checks.
fn terminal_local_self_div_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_div_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, quotient, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Div(left, right),
        ..
    } = quotient
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must divide two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must load the declared slot on the left, not a folded quotient",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must load the declared slot on the right, not a folded quotient",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must store the quotient back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self div assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the self-modulo stored back into that slot and
/// the terminal read actually built, then require those figures to match the
/// pinned budget. The modulo must load the declared slot twice, first load
/// modulo the second, and store into that same slot; a folded remainder or
/// a single load is not this shape. `finish` repeats the instruction and local
/// checks.
fn terminal_local_self_rem_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_self_rem_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, remainder, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must modulo two loads of the declared slot",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must load the declared slot on the left, not a folded remainder",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must load the declared slot on the right, not a folded remainder",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must store the remainder back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local self rem assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the modulo stored back into that slot and the
/// terminal read actually built, then require those figures to match the
/// pinned budget. The modulo must load the declared slot and then the literal,
/// first load modulo the second, and store into that same slot; a folded
/// remainder is not this shape. `finish` repeats the instruction and local
/// checks.
fn terminal_local_mod_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_mod_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, remainder, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Mod(left, right),
        ..
    } = remainder
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must modulo the declared slot over the literal",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must load the declared slot on the left, not a folded remainder",
        ));
    }
    if !matches!(right.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must modulo the pinned literal, not a folded remainder",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must store the remainder back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local mod assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the divide stored back into that slot and the
/// terminal read actually built, then require those figures to match the
/// pinned budget. The divide must load the declared slot and then the literal,
/// first load divided by the second, and store into that same slot; a folded
/// quotient is not this shape. `finish` repeats the instruction and local
/// checks.
fn terminal_local_div_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_div_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must be one declaration let, one store and one scalar read",
        ));
    }
    let [declaration, quotient, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must be one declaration let, one store and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Assign {
        kind: AssignmentKind::Set,
        index: stored_slot,
        expr: Expr::Div(left, right),
        ..
    } = quotient
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must divide the declared slot by the literal",
        ));
    };
    if !matches!(left.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must load the declared slot on the left, not a folded quotient",
        ));
    }
    if !matches!(right.as_ref(), Expr::Float(value) if value.to_bits() == witness.literal) {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must divide by the pinned literal, not a folded quotient",
        ));
    }
    if stored_slot != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must store the quotient back into the declared slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign must read the declared slot",
        ));
    };
    if returned_index != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local div assign return must be the declared slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the one load into a fresh return slot and the
/// terminal read actually built, then require those figures to match the
/// pinned budget. The copy must be one `Var` of the declared slot stored into
/// a different slot. A folded literal, a call, or a return of the local slot
/// is not this shape. `finish` repeats the instruction and local checks.
fn return_parenthesised_self_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_parenthesised_self::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must be one declaration let, one copy and one scalar read",
        ));
    }
    let [declaration, copy, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must be one declaration let, one copy and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self initialiser does not match the pinned literal",
        ));
    }
    let Stmt::Let {
        index: return_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Var(loaded),
        ..
    } = copy
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must copy one load of the declared slot, not a call or a folded literal",
        ));
    };
    if loaded != declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must load the declared slot once",
        ));
    }
    if return_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must store the load into a fresh return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self must read the return slot",
        ));
    };
    if returned_index != return_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return parenthesised self return must be the fresh slot, not the local slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// Count the declaration let, the `0.0` minus one load of the declared slot,
/// and the terminal read actually built, then require those figures to match
/// the pinned budget. The subtract is first operand `0.0` minus second operand
/// the declared slot, stored into a different slot. A folded negation, a
/// negate instruction, or a return of the local slot is not this shape.
/// `finish` repeats the instruction and local checks.
fn return_negated_local_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_negated_local::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    if stmts.len() != 3 {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must be one declaration let, one difference and one scalar read",
        ));
    }
    let [declaration, difference, returned] = stmts else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must be one declaration let, one difference and one scalar read",
        ));
    };
    let Stmt::Let {
        index: declared_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Float(initialiser),
        ..
    } = declaration
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local initialiser must be a float let",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local initialiser does not match the pinned literal",
        ));
    }
    if initialiser.to_bits() == 0.0f64.to_bits() {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local excludes zero so 0 - 0 is not reported as unary minus",
        ));
    }
    let Stmt::Let {
        index: return_slot,
        declared_schema: Some(TypeSchema::Float),
        expr: Expr::Sub(left, right),
        ..
    } = difference
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must subtract, not fold the negation into a constant",
        ));
    };
    if !matches!(left.as_ref(), Expr::Float(zero) if zero.to_bits() == 0.0f64.to_bits()) {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must subtract the loaded slot from +0.0",
        ));
    }
    if !matches!(right.as_ref(), Expr::Var(slot) if slot == declared_slot) {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must load the declared slot once, as the second operand",
        ));
    }
    if return_slot == declared_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must store the difference into a fresh return slot",
        ));
    }
    let Stmt::Expr {
        expr: Expr::Var(returned_index),
        ..
    } = returned
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local must read the return slot",
        ));
    };
    if returned_index != return_slot {
        return Err(EmitError::TargetShapeMismatch(
            "return negated local return must be the fresh slot, not the local slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The double-parenthesised return is one let of the literal, one let that
/// loads that slot into a different return slot, and one scalar read of the
/// return slot. `Expr::MoveVar` is a detach call, so the copy must be
/// `Expr::Var`. The loaded value is not folded into the initialiser.
fn return_double_parenthesised_self_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_double_parenthesised_self::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        Stmt::Let {
            index: declared,
            declared_schema: Some(TypeSchema::Float),
            expr: declared_expr,
            ..
        },
        Stmt::Let {
            index: returned,
            declared_schema: Some(TypeSchema::Float),
            expr: copied,
            ..
        },
        Stmt::Expr {
            expr: returned_expr,
            ..
        },
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self must be two lets and one scalar read",
        ));
    };
    let Expr::Float(initialiser) = declared_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self must declare the literal, not a folded copy",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self initialiser does not match the witness",
        ));
    }
    let Expr::Var(copied_slot) = copied else {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self must copy with Expr::Var, not MoveVar",
        ));
    };
    if *copied_slot != *declared || *returned == *declared {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self must load the local into a fresh return slot",
        ));
    }
    let Expr::Var(returned_index) = returned_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self must read the return slot",
        ));
    };
    if returned_index != returned {
        return Err(EmitError::TargetShapeMismatch(
            "return double parenthesised self return must be the fresh slot, not the local slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The negated-parenthesised return is one let of the literal, one let of
/// `0.0` minus one load of that slot into a different return slot, and one
/// scalar read of the return slot. The sealed strict emitter has no negate
/// path. The difference is not folded into the negation of the initialiser.
fn return_negated_parenthesised_local_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::return_negated_parenthesised_local::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        Stmt::Let {
            index: declared,
            declared_schema: Some(TypeSchema::Float),
            expr: declared_expr,
            ..
        },
        Stmt::Let {
            index: returned,
            declared_schema: Some(TypeSchema::Float),
            expr: difference,
            ..
        },
        Stmt::Expr {
            expr: returned_expr,
            ..
        },
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must be two lets and one scalar read",
        ));
    };
    let Expr::Float(initialiser) = declared_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must declare the literal, not a folded negation",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local initialiser does not match the witness",
        ));
    }
    let Expr::Sub(left, right) = difference else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must subtract; the sealed strict emitter has no negate path",
        ));
    };
    let (Expr::Float(zero), Expr::Var(loaded)) = (left.as_ref(), right.as_ref()) else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must subtract the loaded slot from 0.0",
        ));
    };
    if zero.to_bits() != 0.0f64.to_bits() || *loaded != *declared || *returned == *declared {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must subtract the local from 0.0 into a fresh return slot",
        ));
    }
    let Expr::Var(returned_index) = returned_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local must read the return slot",
        ));
    };
    if returned_index != returned {
        return Err(EmitError::TargetShapeMismatch(
            "return negated parenthesised local return must be the fresh slot, not the local slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The self-negation assignment is one let of the literal, one store of `0.0`
/// minus one load of that same slot, and one scalar read of that slot. The
/// sealed strict emitter has no negate path. The difference is not folded,
/// and no second slot is allocated.
fn terminal_local_neg_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_neg_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        Stmt::Let {
            index: declared,
            declared_schema: Some(TypeSchema::Float),
            expr: declared_expr,
            ..
        },
        Stmt::Assign {
            kind: AssignmentKind::Set,
            index: stored,
            expr: difference,
            ..
        },
        Stmt::Expr {
            expr: returned_expr,
            ..
        },
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must be one let, one store and one scalar read",
        ));
    };
    let Expr::Float(initialiser) = declared_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must declare the literal, not a folded negation",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign initialiser does not match the witness",
        ));
    }
    let Expr::Sub(left, right) = difference else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must subtract; the sealed strict emitter has no negate path",
        ));
    };
    let (Expr::Float(zero), Expr::Var(loaded)) = (left.as_ref(), right.as_ref()) else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must subtract the loaded slot from 0.0",
        ));
    };
    if zero.to_bits() != 0.0f64.to_bits() || *loaded != *declared || *stored != *declared {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must store 0.0 minus the loaded slot back into that slot",
        ));
    }
    let Expr::Var(returned_index) = returned_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign must read the stored slot",
        ));
    };
    if returned_index != declared {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local neg assign return must be the stored slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

/// The parenthesised self-assignment is one let of the literal, one store of
/// one load of that same slot, and one scalar read of that slot.
/// `Expr::MoveVar` is a detach call, so the copy must be `Expr::Var`. The
/// loaded value is not folded, and no second slot is allocated.
fn terminal_local_paren_assign_instructions(
    stmts: &[Stmt],
    locals: u32,
    witness: &super::plan::terminal_local_paren_assign::Witness,
    budget: super::plan::Budget,
) -> Result<u32, EmitError> {
    let [
        Stmt::Let {
            index: declared,
            declared_schema: Some(TypeSchema::Float),
            expr: declared_expr,
            ..
        },
        Stmt::Assign {
            kind: AssignmentKind::Set,
            index: stored,
            expr: copied,
            ..
        },
        Stmt::Expr {
            expr: returned_expr,
            ..
        },
    ] = stmts
    else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign must be one let, one store and one scalar read",
        ));
    };
    let Expr::Float(initialiser) = declared_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign must declare the literal, not a folded copy",
        ));
    };
    if initialiser.to_bits() != witness.initialiser {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign initialiser does not match the witness",
        ));
    }
    let Expr::Var(copied_slot) = copied else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign must copy with Expr::Var, not MoveVar",
        ));
    };
    if *copied_slot != *declared || *stored != *declared {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign must store one load of the slot back into that slot",
        ));
    }
    let Expr::Var(returned_index) = returned_expr else {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign must read the stored slot",
        ));
    };
    if returned_index != declared {
        return Err(EmitError::TargetShapeMismatch(
            "terminal local paren assign return must be the stored slot",
        ));
    }
    let statements = u32::try_from(stmts.len()).unwrap_or(u32::MAX);
    if statements != budget.instructions {
        return Err(EmitError::BudgetMismatch {
            counter: "instructions",
            planned: budget.instructions,
            actual: statements,
        });
    }
    if locals != budget.locals {
        return Err(EmitError::BudgetMismatch {
            counter: "locals",
            planned: budget.locals,
            actual: locals,
        });
    }
    Ok(statements)
}

fn product_expr(op: ProductOp, left: Expr, right: Expr) -> Expr {
    match op {
        ProductOp::Mul => Expr::Mul(Box::new(left), Box::new(right)),
        ProductOp::Div => Expr::Div(Box::new(left), Box::new(right)),
    }
}

/// One comparison in source order. IR has no `Le`, `Ne` or `Ge`. `<=` is
/// `Not(Gt(left, right))`, `~=` is `Not(Eq(left, right))`, and `>=` is
/// `Not(Lt(left, right))`. The boolean is not folded into `1` or `0`.
fn compare_expr(
    op: super::plan::terminal_two_local_cmp_assign::Compare,
    left: Expr,
    right: Expr,
) -> Expr {
    use super::plan::terminal_two_local_cmp_assign::Compare;
    let left = Box::new(left);
    let right = Box::new(right);
    match op {
        Compare::Eq => Expr::Eq(left, right),
        Compare::Lt => Expr::Lt(left, right),
        Compare::Gt => Expr::Gt(left, right),
        Compare::Le => Expr::Not(Box::new(Expr::Gt(left, right))),
        Compare::Ne => Expr::Not(Box::new(Expr::Eq(left, right))),
        Compare::Ge => Expr::Not(Box::new(Expr::Lt(left, right))),
    }
}

fn is_source_order_compare(
    op: super::plan::terminal_two_local_cmp_assign::Compare,
    expr: &Expr,
    left: LocalSlot,
    right: LocalSlot,
) -> bool {
    use super::plan::terminal_two_local_cmp_assign::Compare;
    let var = |expr: &Expr, slot: LocalSlot| matches!(expr, Expr::Var(found) if *found == slot);
    match (op, expr) {
        (Compare::Eq, Expr::Eq(lhs, rhs)) => var(lhs, left) && var(rhs, right),
        (Compare::Lt, Expr::Lt(lhs, rhs)) => var(lhs, left) && var(rhs, right),
        (Compare::Gt, Expr::Gt(lhs, rhs)) => var(lhs, left) && var(rhs, right),
        (Compare::Le, Expr::Not(inner)) => {
            matches!(inner.as_ref(), Expr::Gt(lhs, rhs) if var(lhs, left) && var(rhs, right))
        }
        (Compare::Ne, Expr::Not(inner)) => {
            matches!(inner.as_ref(), Expr::Eq(lhs, rhs) if var(lhs, left) && var(rhs, right))
        }
        (Compare::Ge, Expr::Not(inner)) => {
            matches!(inner.as_ref(), Expr::Lt(lhs, rhs) if var(lhs, left) && var(rhs, right))
        }
        _ => false,
    }
}

fn bind(index: LocalSlot, declared_schema: Option<TypeSchema>, expr: Expr, line: u32) -> Stmt {
    Stmt::Let {
        index,
        declared_schema,
        expr,
        line,
    }
}

fn binding_literal(binding: BindingId) -> Expr {
    Expr::Float(binding as f64)
}

fn resolution_from_schema(schema: &HostImportSchema) -> ResolvedHostCall {
    ResolvedHostCall {
        name: schema.name.clone(),
        params: schema
            .params
            .iter()
            .map(|param| ResolvedHostParam {
                name: param.name.clone(),
                schema: type_schema(&param.schema),
            })
            .collect(),
        return_type: type_schema(&schema.return_type),
        passing: schema.params.iter().map(|param| param.passing).collect(),
        fingerprint: schema.fingerprint,
        host_params: schema
            .params
            .iter()
            .map(|param| param.schema.clone())
            .collect(),
        host_return_type: schema.return_type.clone(),
    }
}

fn type_schema(schema: &HostTypeSchema) -> TypeSchema {
    match schema {
        HostTypeSchema::Unknown => TypeSchema::Unknown,
        HostTypeSchema::Null => TypeSchema::Null,
        HostTypeSchema::Unit => TypeSchema::Unit,
        HostTypeSchema::Int => TypeSchema::Int,
        HostTypeSchema::Float => TypeSchema::Float,
        HostTypeSchema::Number => TypeSchema::Number,
        HostTypeSchema::Bool => TypeSchema::Bool,
        HostTypeSchema::String => TypeSchema::String,
        HostTypeSchema::Bytes => TypeSchema::Bytes,
        HostTypeSchema::Resource(key) => TypeSchema::Resource(key.clone()),
        HostTypeSchema::Array(inner) => TypeSchema::Array(Box::new(type_schema(inner))),
        HostTypeSchema::Optional(inner) => TypeSchema::Optional(Box::new(type_schema(inner))),
        HostTypeSchema::Option(inner) => TypeSchema::Option(Box::new(type_schema(inner))),
        HostTypeSchema::Map(inner) => TypeSchema::Map(Box::new(type_schema(inner))),
        HostTypeSchema::Callable { params, result } => TypeSchema::Callable {
            params: params.iter().map(type_schema).collect(),
            result: Box::new(type_schema(result)),
        },
        HostTypeSchema::Named { name, .. } => TypeSchema::Named(name.clone(), Vec::new()),
        HostTypeSchema::Result { ok, err } => TypeSchema::Result {
            ok: Box::new(type_schema(ok)),
            err: Box::new(type_schema(err)),
        },
    }
}

fn coarse_value_type(schema: &HostTypeSchema) -> ValueType {
    match schema {
        HostTypeSchema::Null | HostTypeSchema::Unit => ValueType::Null,
        HostTypeSchema::Int => ValueType::Int,
        HostTypeSchema::Float | HostTypeSchema::Number => ValueType::Float,
        HostTypeSchema::Bool => ValueType::Bool,
        HostTypeSchema::String => ValueType::String,
        HostTypeSchema::Bytes => ValueType::Bytes,
        HostTypeSchema::Array(_) => ValueType::Array,
        HostTypeSchema::Map(_)
        | HostTypeSchema::Named { .. }
        | HostTypeSchema::Option(_)
        | HostTypeSchema::Result { .. } => ValueType::Map,
        _ => ValueType::Unknown,
    }
}

fn builtin(function: BuiltinFunction, args: Vec<Expr>) -> Expr {
    Expr::Call(function.call_index(), vec![], args, None, None)
}

fn require(condition: Expr, line: u32) -> Stmt {
    Stmt::Expr {
        expr: builtin(BuiltinFunction::Assert, vec![condition]),
        line,
    }
}

/// A pure-expression array construction. Core builtins are not host imports.
fn pack_array(values: Vec<Expr>) -> Expr {
    let new_array = vm::BuiltinFunction::ArrayNew.call_index();
    let push = vm::BuiltinFunction::ArrayPush.call_index();
    values.into_iter().fold(
        Expr::Call(new_array, Vec::new(), Vec::new(), None, None),
        |array, value| Expr::Call(push, Vec::new(), vec![array, value], None, None),
    )
}

/// Emit only the independently sealed bundle. Each generated line indexes
/// the origin map, not the envelope's text.
pub(super) fn emit_bundle(
    plan: &super::plan::fixed_module::FixedModulePlan,
) -> Result<(FrontendIr, Vec<super::plan::fixed_module::At>), EmitError> {
    use super::plan::fixed_module::{Action, Scalar};
    let mut builder = LocalIrBuilder::new();
    let mut schemas = HashMap::new();
    for (name, schema) in
        super::fixed_module::imports().map_err(|e| EmitError::Builder(e.to_string()))?
    {
        let arity = u8::try_from(schema.arity()).map_err(|e| EmitError::Builder(e.to_string()))?;
        builder
            .declare_function(name, Some(arity))
            .map_err(|e| EmitError::Builder(e.message))?;
        schemas.insert(name, (builder.function_index(name).unwrap(), schema));
    }
    let call = |name: &str, args| {
        let (index, schema) = &schemas[name];
        Expr::Call(
            *index,
            vec![],
            args,
            Some(Box::new(resolution_from_schema(schema))),
            None,
        )
    };
    const CHILD: &str = "__strict_fixed_module";
    builder
        .declare_function(CHILD, Some(0))
        .map_err(|e| EmitError::Builder(e.message))?;
    let function = builder.function_index(CHILD).unwrap();
    let mut local = |name: &str| {
        builder
            .alloc_local_named(name)
            .map_err(|e| EmitError::Builder(e.message))
    };
    let lexical = local("$module.prototype")?;
    let stage = [local("$module.stage0")?, local("$module.stage1")?];
    let result = [local("$module.result0")?, local("$module.result1")?];
    let discard = local("$module.discard")?;
    let child_discard = local("$module.child.discard")?;
    let table = local("$module.table")?;
    let array = TypeSchema::Array(Box::new(TypeSchema::Unknown));
    let mut origins = Vec::new();
    let mut locate = |at| {
        origins.push(at);
        origins.len() as u32
    };
    let assign = |index, expr, line| Stmt::Assign {
        kind: AssignmentKind::Set,
        index,
        expr,
        line,
    };
    let mut slots = HashMap::new();
    let first = locate(plan.entry()[0].0);
    let mut body = vec![
        bind(lexical, None, Expr::FunctionRef(function, vec![]), first),
        bind(discard, None, Expr::Null, first),
    ];
    for (at, action) in plan.entry() {
        let line = locate(*at);
        match *action {
            Action::Request {
                binding,
                site,
                slot,
            } => {
                slots.insert(binding, result[site]);
                body.push(bind(
                    result[site],
                    Some(array.clone()),
                    pack_array(vec![]),
                    line,
                ));
                body.push(Stmt::IfElse {
                    condition: call("lua_internal::module_begin", vec![Expr::Int(slot)]),
                    then_branch: vec![
                        bind(
                            stage[site],
                            Some(array.clone()),
                            Expr::LocalCall(lexical, vec![], vec![], None),
                            line,
                        ),
                        assign(
                            result[site],
                            call(
                                "lua_internal::module_commit",
                                vec![Expr::Int(slot), Expr::Var(stage[site])],
                            ),
                            line,
                        ),
                    ],
                    else_branch: vec![assign(
                        result[site],
                        call("lua_internal::module_hit", vec![Expr::Int(slot)]),
                        line,
                    )],
                    line,
                });
            }
            Action::Write {
                binding,
                key,
                value,
            } => body.push(assign(
                discard,
                call(
                    "lua_internal::set_edge",
                    vec![
                        Expr::Var(slots[&binding]),
                        Expr::Float(f64::from_bits(key)),
                        Expr::Float(f64::from_bits(value)),
                    ],
                ),
                line,
            )),
            Action::Clear(binding) => body.push(Stmt::Drop {
                index: slots[&binding],
                line,
            }),
            Action::Collect(ref roots) => body.push(assign(
                discard,
                call(
                    "lua_internal::collect",
                    vec![pack_array(
                        roots.iter().map(|b| Expr::Var(slots[b])).collect(),
                    )],
                ),
                line,
            )),
            Action::Return(scalar) => {
                let value = match scalar {
                    Scalar::Literal(v) => Expr::Float(f64::from_bits(v)),
                    Scalar::Read { binding, key } => call(
                        "lua_internal::read_number",
                        vec![Expr::Var(slots[&binding]), Expr::Float(f64::from_bits(key))],
                    ),
                };
                body.push(Stmt::Expr {
                    expr: call("lua_internal::return_scalar", vec![value]),
                    line,
                });
            }
        }
    }
    let child = plan.child();
    let mut child_body = vec![bind(
        table,
        Some(array.clone()),
        call(
            super::host_owner::NEW_TABLE_AT_SAFEPOINT,
            vec![pack_array(vec![])],
        ),
        locate(child.allocate),
    )];
    for (index, (at, value)) in child.fields.iter().enumerate() {
        let expr = call(
            "lua_internal::set_edge",
            vec![
                Expr::Var(table),
                Expr::Float((index + 1) as f64),
                Expr::Float(f64::from_bits(*value)),
            ],
        );
        let line = locate(*at);
        child_body.push(if index == 0 {
            bind(child_discard, None, expr, line)
        } else {
            assign(child_discard, expr, line)
        });
    }
    let packet = pack_array(
        child
            .roots
            .iter()
            .map(|binding| {
                debug_assert_eq!(*binding, child.binding);
                Expr::Var(table)
            })
            .collect(),
    );
    child_body.push(assign(
        child_discard,
        call("lua_internal::collect", vec![packet]),
        locate(child.collect),
    ));
    let implementation = FunctionImpl {
        param_slots: vec![],
        capture_copies: vec![],
        body_stmts: child_body,
        body_expr: Expr::Var(table),
        body_expr_line: locate(child.finish),
    };
    let mut ir = builder.finish(body);
    for (index, schema) in schemas.values() {
        ir.functions[*index as usize].return_type = coarse_value_type(&schema.return_type);
    }
    ir.functions[function as usize].return_type = ValueType::Array;
    ir.functions[function as usize].return_schema = Some(array);
    ir.function_impls.insert(function, implementation);
    Ok((ir, origins))
}
