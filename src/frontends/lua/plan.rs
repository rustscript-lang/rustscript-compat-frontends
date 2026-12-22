//! Bounded S1a planner for the strict weak-table profile.
//!
//! The planner consumes an immutable analyzed/resolved unit, one immutable
//! host catalog and one explicit strict profile. `plan` produces a private
//! draft; [`validate_plan`] consumes that draft, re-checks every reference and
//! every resolver decision, and only then returns a [`PlannedUnit`]. A
//! [`PlannedUnit`] has no public fields, no public constructor and no mutable
//! accessor, so parent tests and the sibling emitter cannot alter a validated
//! payload or forge the seal. There is no IR produced before the whole plan
//! succeeds.
//!
//! The terminal return `collectgarbage('step', n)` admits a proven decimal
//! amount in `1..=2147483647`, including `1`, `2048`, `2147483647`, and the
//! string `"2048"`. It still refuses `0`, a negative literal, a non-literal
//! amount, a shadowed `collectgarbage`, and an amount above `2147483647`.

use std::sync::OnceLock;

use vm::{HostApiCatalog, HostFunctionSchema, HostImportSchema, HostTypeSchema};

use super::analysis::{self, AdmittedUnit, PhysicalMap};
use super::{ast, lexer, resolve};

#[path = "plan/allocation_safepoint.rs"]
pub(super) mod allocation_safepoint;
#[path = "plan/closure_capture_gc.rs"]
pub(super) mod closure_capture_gc;
#[path = "plan/dynamic_call.rs"]
pub(super) mod dynamic_call;
#[path = "plan/exec_calls.rs"]
pub(super) mod exec_calls;
#[path = "plan/index_fallback.rs"]
pub(super) mod index_fallback;
#[path = "plan/local_swap.rs"]
pub(super) mod local_swap;
#[path = "plan/method_call.rs"]
pub(super) mod method_call;
#[path = "plan/mutable_number_upvalue.rs"]
pub(super) mod mutable_number_upvalue;
#[path = "plan/nested_table_field_chain.rs"]
pub(super) mod nested_table_field_chain;
#[path = "plan/newindex_store.rs"]
pub(super) mod newindex_store;
#[path = "plan/next_table_sum.rs"]
pub(super) mod next_table_sum;
#[path = "plan/number_read.rs"]
mod number_read;
#[path = "plan/pack.rs"]
mod pack;
#[path = "plan/pairs_sum.rs"]
mod pairs_sum;
#[path = "plan/protected_call.rs"]
pub(super) mod protected_call;
#[path = "plan/recursive_accumulator.rs"]
pub(super) mod recursive_accumulator;
#[path = "plan/recursive_sum.rs"]
pub(super) mod recursive_sum;
#[path = "plan/return_double_parenthesised_self.rs"]
pub(super) mod return_double_parenthesised_self;
#[path = "plan/return_local_add.rs"]
pub(super) mod return_local_add;
#[path = "plan/return_local_div_literal.rs"]
pub(super) mod return_local_div_literal;
#[path = "plan/return_local_minus_literal.rs"]
pub(super) mod return_local_minus_literal;
#[path = "plan/return_local_mod_literal.rs"]
pub(super) mod return_local_mod_literal;
#[path = "plan/return_local_product.rs"]
pub(super) mod return_local_product;
#[path = "plan/return_local_self_diff.rs"]
pub(super) mod return_local_self_diff;
#[path = "plan/return_local_self_product.rs"]
pub(super) mod return_local_self_product;
#[path = "plan/return_local_self_quotient.rs"]
pub(super) mod return_local_self_quotient;
#[path = "plan/return_local_self_remainder.rs"]
pub(super) mod return_local_self_remainder;
#[path = "plan/return_local_self_sum.rs"]
pub(super) mod return_local_self_sum;
#[path = "plan/return_local_sub.rs"]
pub(super) mod return_local_sub;
#[path = "plan/return_local_times_literal.rs"]
pub(super) mod return_local_times_literal;
#[path = "plan/return_negated_local.rs"]
pub(super) mod return_negated_local;
#[path = "plan/return_negated_parenthesised_local.rs"]
pub(super) mod return_negated_parenthesised_local;
#[path = "plan/return_parenthesised_self.rs"]
pub(super) mod return_parenthesised_self;
#[path = "plan/return_two_local_mod.rs"]
pub(super) mod return_two_local_mod;
#[path = "plan/return_two_local_sum.rs"]
pub(super) mod return_two_local_sum;
#[path = "plan/shared_upvalue_gc.rs"]
pub(super) mod shared_upvalue_gc;
#[path = "plan/short_circuit.rs"]
pub(super) mod short_circuit;
#[path = "plan/table_call.rs"]
pub(super) mod table_call;
#[path = "plan/table_field_callable.rs"]
pub(super) mod table_field_callable;
#[path = "plan/table_iteration.rs"]
pub(super) mod table_iteration;
#[path = "plan/table_length.rs"]
pub(super) mod table_length;
#[path = "plan/terminal_add_assign_common.rs"]
mod terminal_add_assign_common;
#[path = "plan/terminal_branch.rs"]
pub(super) mod terminal_branch;
#[path = "plan/terminal_eq_name_then.rs"]
pub(super) mod terminal_eq_name_then;
#[path = "plan/terminal_equality.rs"]
pub(super) mod terminal_equality;
#[path = "plan/terminal_guard_return.rs"]
pub(super) mod terminal_guard_return;
#[path = "plan/terminal_le_literal.rs"]
pub(super) mod terminal_le_literal;
#[path = "plan/terminal_le_name_then.rs"]
pub(super) mod terminal_le_name_then;
#[path = "plan/terminal_less_than.rs"]
pub(super) mod terminal_less_than;
#[path = "plan/terminal_local_add_assign.rs"]
pub(super) mod terminal_local_add_assign;
#[path = "plan/terminal_local_arms.rs"]
pub(super) mod terminal_local_arms;
#[path = "plan/terminal_local_concat_assign.rs"]
pub(super) mod terminal_local_concat_assign;
#[path = "plan/terminal_local_div_assign.rs"]
pub(super) mod terminal_local_div_assign;
#[path = "plan/terminal_local_literal.rs"]
pub(super) mod terminal_local_literal;
#[path = "plan/terminal_local_mod_assign.rs"]
pub(super) mod terminal_local_mod_assign;
#[path = "plan/terminal_local_mul_assign.rs"]
pub(super) mod terminal_local_mul_assign;
#[path = "plan/terminal_local_neg_assign.rs"]
pub(super) mod terminal_local_neg_assign;
#[path = "plan/terminal_local_paren_assign.rs"]
pub(super) mod terminal_local_paren_assign;
#[path = "plan/terminal_local_self_add_assign.rs"]
pub(super) mod terminal_local_self_add_assign;
#[path = "plan/terminal_local_self_concat_assign.rs"]
pub(super) mod terminal_local_self_concat_assign;
#[path = "plan/terminal_local_self_div_assign.rs"]
pub(super) mod terminal_local_self_div_assign;
#[path = "plan/terminal_local_self_mul_assign.rs"]
pub(super) mod terminal_local_self_mul_assign;
#[path = "plan/terminal_local_self_rem_assign.rs"]
pub(super) mod terminal_local_self_rem_assign;
#[path = "plan/terminal_local_self_sub_assign.rs"]
pub(super) mod terminal_local_self_sub_assign;
#[path = "plan/terminal_local_sub_assign.rs"]
pub(super) mod terminal_local_sub_assign;
#[path = "plan/terminal_mixed_arms.rs"]
pub(super) mod terminal_mixed_arms;
#[path = "plan/terminal_ne_name_then.rs"]
pub(super) mod terminal_ne_name_then;
#[path = "plan/terminal_not_equal.rs"]
pub(super) mod terminal_not_equal;
#[path = "plan/terminal_not_equal_literal.rs"]
pub(super) mod terminal_not_equal_literal;
#[path = "plan/terminal_two_local_add_assign.rs"]
pub(super) mod terminal_two_local_add_assign;
#[path = "plan/terminal_two_local_cmp_assign.rs"]
pub(super) mod terminal_two_local_cmp_assign;
#[path = "plan/terminal_two_local_concat_assign.rs"]
pub(super) mod terminal_two_local_concat_assign;
#[path = "plan/terminal_two_local_div_assign.rs"]
pub(super) mod terminal_two_local_div_assign;
#[path = "plan/terminal_two_local_mod_assign.rs"]
pub(super) mod terminal_two_local_mod_assign;
#[path = "plan/terminal_two_local_mul_assign.rs"]
pub(super) mod terminal_two_local_mul_assign;
#[path = "plan/terminal_two_local_sub_assign.rs"]
pub(super) mod terminal_two_local_sub_assign;
#[path = "plan/terminal_two_name_eq_arms.rs"]
pub(super) mod terminal_two_name_eq_arms;
#[path = "plan/terminal_two_name_eq_mixed.rs"]
pub(super) mod terminal_two_name_eq_mixed;
#[path = "plan/terminal_two_name_equality.rs"]
pub(super) mod terminal_two_name_equality;
#[path = "plan/terminal_two_name_inequality.rs"]
pub(super) mod terminal_two_name_inequality;
#[path = "plan/terminal_two_name_le.rs"]
pub(super) mod terminal_two_name_le;
#[path = "plan/terminal_two_name_le_literal.rs"]
pub(super) mod terminal_two_name_le_literal;
#[path = "plan/terminal_two_name_le_mixed.rs"]
pub(super) mod terminal_two_name_le_mixed;
#[path = "plan/terminal_two_name_lt_mixed.rs"]
pub(super) mod terminal_two_name_lt_mixed;
#[path = "plan/terminal_two_name_ne_mixed.rs"]
pub(super) mod terminal_two_name_ne_mixed;
#[path = "plan/two_name_local.rs"]
pub(super) mod two_name_local;
#[path = "plan/two_param_sum.rs"]
pub(super) mod two_param_sum;
#[path = "plan/weak_string_source_read.rs"]
mod weak_string_source_read;
pub(super) use pack::{Literal as PackLiteral, extra_instructions as pack_extra_instructions};
#[path = "plan/exec_literal.rs"]
pub(super) mod exec_literal;
#[path = "plan/fixed_module.rs"]
pub(super) mod fixed_module;
#[path = "plan/lexical_table_result.rs"]
pub(super) mod lexical_table_result;
#[path = "plan/missing_key_read.rs"]
pub(super) mod missing_key_read;
#[path = "plan/object_key_alias.rs"]
pub(super) mod object_key_alias;
#[path = "plan/parallel_assignment_gc.rs"]
pub(super) mod parallel_assignment_gc;
#[path = "plan/parallel_index_saved_index.rs"]
pub(super) mod parallel_index_saved_index;
#[path = "plan/parallel_index_value_swap.rs"]
pub(super) mod parallel_index_value_swap;
#[path = "plan/pending_table_argument.rs"]
pub(super) mod pending_table_argument;
#[path = "plan/producer.rs"]
pub(super) mod producer;
#[path = "plan/return_alias_write.rs"]
pub(super) mod return_alias_write;
#[path = "plan/return_false_and_string.rs"]
pub(super) mod return_false_and_string;
#[path = "plan/return_false_or_string.rs"]
pub(super) mod return_false_or_string;
#[path = "plan/return_list_index.rs"]
pub(super) mod return_list_index;
#[path = "plan/return_literal_concat_chain.rs"]
pub(super) mod return_literal_concat_chain;
#[path = "plan/return_literal_quotient.rs"]
pub(super) mod return_literal_quotient;
#[path = "plan/return_local_index.rs"]
pub(super) mod return_local_index;
#[path = "plan/return_negated_literal_mod.rs"]
pub(super) mod return_negated_literal_mod;
#[path = "plan/return_negated_power.rs"]
pub(super) mod return_negated_power;
#[path = "plan/return_nil_or_string.rs"]
pub(super) mod return_nil_or_string;
#[path = "plan/return_not_false.rs"]
pub(super) mod return_not_false;
#[path = "plan/return_not_true.rs"]
pub(super) mod return_not_true;
#[path = "plan/return_one_eq_two.rs"]
pub(super) mod return_one_eq_two;
#[path = "plan/return_one_ge_two.rs"]
pub(super) mod return_one_ge_two;
#[path = "plan/return_one_gt_two.rs"]
pub(super) mod return_one_gt_two;
#[path = "plan/return_one_le_two.rs"]
pub(super) mod return_one_le_two;
#[path = "plan/return_one_lt_two.rs"]
pub(super) mod return_one_lt_two;
#[path = "plan/return_parallel_index_swap.rs"]
pub(super) mod return_parallel_index_swap;
#[path = "plan/return_right_power.rs"]
pub(super) mod return_right_power;
#[path = "plan/return_true_and_string.rs"]
pub(super) mod return_true_and_string;
#[path = "plan/return_true_or_string.rs"]
pub(super) mod return_true_or_string;
#[path = "plan/return_two_ge_one.rs"]
pub(super) mod return_two_ge_one;
#[path = "plan/return_two_gt_one.rs"]
pub(super) mod return_two_gt_one;
#[path = "plan/return_two_le_one.rs"]
pub(super) mod return_two_le_one;
#[path = "plan/return_two_literal_power.rs"]
pub(super) mod return_two_literal_power;
#[path = "plan/return_two_lt_one.rs"]
pub(super) mod return_two_lt_one;
#[path = "plan/return_zero_and_string.rs"]
pub(super) mod return_zero_and_string;
#[path = "plan/return_zero_or_string.rs"]
pub(super) mod return_zero_or_string;
#[path = "plan/running_call_gc.rs"]
pub(super) mod running_call_gc;
#[path = "plan/unpack.rs"]
pub(super) mod unpack;
#[path = "plan/userdata_callable.rs"]
pub(super) mod userdata_callable;
#[path = "plan/weak_lookup_rooted_delete.rs"]
pub(super) mod weak_lookup_rooted_delete;
#[path = "plan/weak_value_entry.rs"]
pub(super) mod weak_value_entry;
#[path = "plan/zero_arg_collect.rs"]
pub(super) mod zero_arg_collect;

/// Exact resolver declaration index. A plan binding, a use and a collection
/// root all carry this identity; the planner never invents a second numbering.
pub type BindingId = usize;
pub type SiteId = u32;
pub type HostCallId = u32;

/// S1a profile root width, asserted against the runtime owner in `lua`.
pub(super) const S1A_ROOT_SLOTS: u32 = 16;

/// The phase that produced a refusal. Every error keeps the exact half-open
/// byte span and the physical line/column derived from the original bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Analyze,
    Plan,
    Validate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanErrorKind {
    Admission {
        message: String,
    },
    ImportRefused {
        spec: String,
    },
    ShadowedBuiltin {
        spelling: String,
        binding: BindingId,
    },
    BuiltinWrite {
        spelling: String,
    },
    UnsupportedStatement {
        shape: &'static str,
    },
    UnsupportedExpression {
        shape: &'static str,
    },
    UnsupportedCall {
        shape: &'static str,
    },
    UnsupportedTarget {
        shape: &'static str,
    },
    /// The producer requires one root use at the selected call span.
    ProducerCallableUses {
        count: usize,
    },
    WrongArity {
        expected: u8,
        actual: usize,
    },
    MissingCatalogEntry {
        name: String,
    },
    DuplicateCatalogIdentity {
        name: String,
    },
    CatalogSchemaMismatch {
        name: String,
        expected: String,
        actual: String,
    },
    DuplicateImportIdentity {
        name: String,
    },
    CapExceeded {
        cap: &'static str,
        used: u32,
        limit: u32,
    },
    ForeignUnit,
    UnplannedAstNode {
        span: ast::Span,
    },
    ExtraPlanNode {
        span: ast::Span,
    },
    ShapeMismatch {
        ast_shape: String,
        plan_shape: String,
    },
    /// An `if` reached the seal with more than one arm. The parser folds every
    /// `elseif` into `arms`, so this covers both a second `then` and any
    /// `elseif`; the plan form carries exactly one arm.
    BranchArmCount {
        arms: usize,
    },
    /// An `if` reached the seal with an `else` body. The plan form has none.
    BranchElseBody,
    /// An arm's condition is not the sealed `call == nil` form.
    BranchCondition {
        shape: &'static str,
    },
    DuplicateSite {
        site: SiteId,
    },
    MissingSiteReference {
        site: SiteId,
    },
    OutOfRangeReference {
        what: &'static str,
        value: u64,
        len: u32,
    },
    UnreferencedSite {
        site: SiteId,
    },
    DuplicateSiteReference {
        site: SiteId,
    },
    ForeignBinding {
        binding: BindingId,
    },
    BindingOutOfRange {
        binding: BindingId,
        len: u32,
    },
    LocalDeclarationMismatch {
        binding: BindingId,
    },
    RootNotLive {
        site: SiteId,
        binding: BindingId,
    },
    WrongRoots {
        site: SiteId,
    },
    CallWithoutSite {
        call: HostCallId,
    },
    CallOwnerMismatch {
        call: HostCallId,
    },
    WrongSiteTarget {
        site: SiteId,
    },
    BudgetMismatch {
        counter: &'static str,
        planned: u32,
        actual: u32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub column: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanError {
    pub phase: Phase,
    pub span: ast::Span,
    pub line: u32,
    pub column: u32,
    pub kind: PlanErrorKind,
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} refusal at bytes {}..{} (line {}, column {}): {:?}",
            self.phase, self.span.start, self.span.end, self.line, self.column, self.kind
        )
    }
}

impl std::error::Error for PlanError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caps {
    pub source_bytes: u32,
    pub blocks: u32,
    pub bindings: u32,
    pub call_sites: u32,
    /// Defensive absolute cap only. It is unreachable: every host call is
    /// charged by a statement or a call site, so the reachable maximum is
    /// [`Caps::host_call_reachable_max`]. See the `host_calls` note below.
    pub host_calls_absolute: u32,
    pub ast_nodes: u32,
    pub plan_nodes: u32,
    pub instructions: u32,
    pub locals: u32,
    pub collection_roots: u32,
}

impl Caps {
    /// Two-call table writes need a preceding table declaration. A
    /// terminal concatenation, the only other two-call instruction without
    /// that prerequisite, can stand alone and appears at most once.
    pub fn host_call_reachable_max(self) -> u32 {
        if self.instructions == 1 {
            2
        } else {
            self.instructions
                .saturating_add(self.instructions.saturating_sub(1))
        }
    }
}

/// Deliberately small bounds so the exact-at-cap acceptance and the first
/// over-cap refusal are reachable through the pinned parser/resolver.
///
/// The shipped profile keeps `ast_nodes == plan_nodes` one-to-one: every plan
/// node is the counterpart of exactly one AST node. A test profile lowers
/// `plan_nodes` to exercise that counter independently.
pub const S1A_CAPS: Caps = Caps {
    source_bytes: 8192,
    blocks: 23,
    bindings: 80,
    call_sites: 64,
    host_calls_absolute: 1024,
    ast_nodes: 634,
    plan_nodes: 634,
    instructions: 128, // Static plan size, not dynamic VMBC work.
    locals: 80,
    collection_roots: S1A_ROOT_SLOTS,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub source_bytes: u32,
    pub blocks: u32,
    pub bindings: u32,
    pub call_sites: u32,
    pub host_calls: u32,
    pub ast_nodes: u32,
    pub plan_nodes: u32,
    pub instructions: u32,
    pub locals: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinOp {
    SetMetatable,
    CollectGarbageCollect,
    CollectGarbageCount,
    CollectGarbageStep,
    /// Direct source query with no data argument; uses the existing GC option import.
    CollectGarbageIsRunning,
    RawLen,
    RawGetObject,
    NextIsEmpty,
    UserdataRawEqualNumber,
}

impl BuiltinOp {
    pub fn name(self) -> &'static str {
        match self {
            Self::SetMetatable => "setmetatable",
            Self::CollectGarbageCollect => "collectgarbage('collect')",
            Self::CollectGarbageCount => "collectgarbage('count')",
            Self::CollectGarbageStep => "collectgarbage('step')",
            Self::CollectGarbageIsRunning => "collectgarbage('isrunning')",
            Self::RawLen => "rawlen",
            Self::RawGetObject => "rawget",
            Self::NextIsEmpty => "next",
            Self::UserdataRawEqualNumber => "rawequal",
        }
    }

    fn admits_origin(self, origin: SiteOrigin) -> bool {
        match origin {
            SiteOrigin::ReturnValue => matches!(
                self,
                Self::CollectGarbageCount
                    | Self::CollectGarbageIsRunning
                    | Self::RawLen
                    | Self::RawGetObject
                    | Self::UserdataRawEqualNumber
            ),
            SiteOrigin::ParenthesizedCollectReturn => false, // Requires a separate source proof.
            SiteOrigin::CallStatement => !matches!(
                self,
                Self::CollectGarbageCount
                    | Self::RawGetObject
                    | Self::NextIsEmpty
                    | Self::UserdataRawEqualNumber
            ),
            // Scheduler options share this carrier. The completion seal
            // separately proves the exact source form and its operands.
            SiteOrigin::FinalizerRunControl => self == Self::SetMetatable,
            SiteOrigin::ReturnNilComparison
            | SiteOrigin::IfCondition
            | SiteOrigin::LocalNilComparison => self == Self::NextIsEmpty,
            SiteOrigin::ProducerFloat => matches!(self, Self::RawLen | Self::CollectGarbageCollect),
            SiteOrigin::ForLimit => self == Self::RawLen,
            SiteOrigin::LocalInitializer => {
                matches!(
                    self,
                    Self::RawGetObject | Self::CollectGarbageCount | Self::RawLen
                )
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompilerOp {
    NewTable,
    SetEdge,
    ReadNumber,
    ReadNamedNumber,
    /// The packed-string slot read. It reuses the existing object-key host
    /// import at the same arity and schema; no runtime entry is added.
    ReadPackedText,
    PackTable,
    PackTableText,
    ConcatStrings,
    ReturnScalar,
    AllocUserdataLocal,
    SetNumberUserdata,
    InstallUserdataGc,
    AllocFinalizableUserdataLocal,
    CollectPendingFinalizers,
    FinishFinalizerHandoff,
    IssueRootedFinalizer,
    CompleteRootedFinalizer,
    RetireRootedFinalizer,
    CollectAfterFinalizerRetirement,
    ReadRetainedFinalizerUserdata,
    GetRootedFinalizerMetatable,
    AllocFreshFinalizerUserdata,
    ClearRetainedFinalizerEdge,
    SelectFreshFinalizer,
}

impl CompilerOp {
    pub fn name(self) -> &'static str {
        match self {
            Self::NewTable => "new_table",
            Self::SetEdge => "set_edge",
            Self::ReadNumber => "read_number",
            Self::ReadNamedNumber => super::host_owner::READ_NAMED_NUMBER,
            Self::ReadPackedText => "lua_internal::raw_get_object",
            Self::PackTable => super::host_owner::PACK_TABLE,
            Self::PackTableText => super::host_owner::PACK_TABLE_TEXT,
            Self::ConcatStrings => super::host_owner::CONCAT_STRINGS,
            Self::ReturnScalar => "return_scalar",
            Self::AllocUserdataLocal => "alloc_userdata_local",
            Self::SetNumberUserdata => "set_number_userdata",
            Self::InstallUserdataGc => "install_userdata_gc",
            Self::AllocFinalizableUserdataLocal => "alloc_finalizable_userdata_local",
            Self::CollectPendingFinalizers => "collect_pending_finalizers",
            Self::FinishFinalizerHandoff => "finish_finalizer_handoff",
            Self::IssueRootedFinalizer => "issue_rooted_finalizer",
            Self::CompleteRootedFinalizer => "complete_rooted_finalizer",
            Self::RetireRootedFinalizer => "retire_rooted_finalizer",
            Self::CollectAfterFinalizerRetirement => "collect",
            Self::ReadRetainedFinalizerUserdata => super::host_owner::FINALIZER_READ,
            Self::GetRootedFinalizerMetatable => "get_rooted_finalizer_metatable",
            Self::AllocFreshFinalizerUserdata => super::host_owner::FINALIZER_FRESH_ALLOC,
            Self::ClearRetainedFinalizerEdge => super::host_owner::FINALIZER_FRESH_CLEAR,
            Self::SelectFreshFinalizer => super::host_owner::FINALIZER_FRESH_SELECT,
        }
    }
}

/// The exact catalog shape one profile entry requires. Parameter names take
/// part in [`HostImportSchema`] identity, so they are frozen here too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTargetSpec {
    pub name: &'static str,
    pub params: Vec<(&'static str, HostTypeSchema)>,
    pub return_type: HostTypeSchema,
}

#[derive(Clone, Debug)]
pub struct BuiltinRule {
    pub spelling: &'static str,
    pub mode: Option<&'static str>,
    pub op: BuiltinOp,
    pub target: HostTargetSpec,
}

#[derive(Clone, Debug)]
pub struct Profile {
    pub id: &'static str,
    pub caps: Caps,
    pub builtins: Vec<BuiltinRule>,
    pub compiler_ops: Vec<(CompilerOp, HostTargetSpec)>,
}

fn unknown() -> HostTypeSchema {
    HostTypeSchema::Unknown
}

fn spec(
    name: &'static str,
    params: &[(&'static str, HostTypeSchema)],
    return_type: HostTypeSchema,
) -> HostTargetSpec {
    HostTargetSpec {
        name,
        params: params.to_vec(),
        return_type,
    }
}

const RAW_LEN_HOST: &str = "lua_internal::raw_len";

/// The private `collectgarbage(option, data)` import. Its two parameters are
/// the literal option string and the converted data value.
fn gc_option_spec() -> HostTargetSpec {
    spec(
        super::host_owner::GC_OPTION,
        &[("option", HostTypeSchema::String), ("data", unknown())],
        HostTypeSchema::Unknown,
    )
}

/// The one-argument form with no data parameter.
fn gc_option_absent_spec() -> HostTargetSpec {
    spec(
        super::host_owner::GC_OPTION_ABSENT,
        &[("option", HostTypeSchema::String)],
        HostTypeSchema::Unknown,
    )
}

/// The two-argument source step: the converted data literal and the exact
/// root packet. The option string is sealed syntax, so it is not a parameter.
fn gc_step_spec() -> HostTargetSpec {
    spec(
        super::host_owner::GC_STEP,
        &[("data", unknown()), ("roots", unknown())],
        HostTypeSchema::Bool,
    )
}

/// The one-argument source step: no data, only the exact root packet.
fn gc_step_absent_spec() -> HostTargetSpec {
    spec(
        super::host_owner::GC_STEP_ABSENT,
        &[("roots", unknown())],
        HostTypeSchema::Bool,
    )
}

const GC_NUMERIC_STRING_REQUIRED: &str = "collectgarbage data requires a numeric string";

/// True when a profile rule projects a private scheduler option import.
fn is_gc_option_target(rule: &BuiltinRule) -> bool {
    matches!(
        rule.target.name,
        super::host_owner::GC_OPTION
            | super::host_owner::GC_OPTION_ABSENT
            | super::host_owner::GC_STEP
            | super::host_owner::GC_STEP_ABSENT
    )
}

/// The mode rule for one call site.
///
/// The scheduler options use two private imports with different arities, so
/// the site's own argument count has to pick between them. Every other mode
/// rule keeps the established single-target lookup.
fn site_mode_rule<'a>(
    profile: &'a Profile,
    spelling: &str,
    mode: Option<&str>,
    argc: usize,
) -> Option<&'a BuiltinRule> {
    if let Some(mode) = mode
        && let Some(rule) = profile.builtins.iter().find(|rule| {
            rule.spelling == spelling
                && rule.mode == Some(mode)
                && is_gc_option_target(rule)
                && rule.target.params.len() == argc
        })
    {
        return Some(rule);
    }
    profile.builtin_with_mode(spelling, mode)
}

/// The sealed first allocation safepoint's private profile.
///
/// Caps, builtin rules and every existing compiler operation keep exactly the
/// main profile's exact schemas. It only adds the one private constructor
/// operation, and its name is deliberately absent from the main catalog.
/// The profile has the same identity for every unit so its fingerprint is
/// stable; the seal, not the profile, selects it.
pub fn allocation_safepoint_profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let base = s1a_profile();
        let mut compiler_ops = base.compiler_ops.clone();
        // The private target keeps the ordinary `NewTable` operation identity;
        // the operation enum itself gains no variant. `compiler_op` still
        // resolves the first (main catalog) entry, so no ordinary plan can
        // select this name.
        compiler_ops.push((
            CompilerOp::NewTable,
            spec(
                super::host_owner::NEW_TABLE_AT_SAFEPOINT,
                &[("roots", HostTypeSchema::Unknown)],
                HostTypeSchema::Unknown,
            ),
        ));
        Profile {
            id: "s1a-allocation-safepoint-v1",
            caps: base.caps,
            builtins: base.builtins.clone(),
            compiler_ops,
        }
    })
}

/// The one explicit strict profile: empty-table locals, bounded field and
/// index writes, `do` scopes, `setmetatable`, `collectgarbage("collect")`
/// (also the zero-argument and single-`nil` top-level statements and terminal
/// returns in ordinary chunks), `rawlen`, and terminal `collectgarbage("count")`, table-key `rawget`,
/// and `next(owner) == nil`.
pub fn s1a_profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| Profile {
        id: "s1a-weak-table-v1",
        caps: S1A_CAPS,
        builtins: vec![
            BuiltinRule {
                spelling: "setmetatable",
                mode: None,
                op: BuiltinOp::SetMetatable,
                target: spec(
                    "lua_internal::set_metatable",
                    &[("owner", unknown()), ("metatable", unknown())],
                    unknown(),
                ),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("collect"),
                op: BuiltinOp::CollectGarbageCollect,
                target: ordinary_collection_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("count"),
                op: BuiltinOp::CollectGarbageCount,
                target: spec("lua_internal::count", &[], HostTypeSchema::Float),
            },
            // The five statement options that take a literal option string and
            // optional data (literal number, numeric string or nil). Both travel as
            // emitted literals into the same `collectgarbage_option` the owner
            // helper calls. `BuiltinOp::SetMetatable` is the emission carrier:
            // its emitter passes the plan's literal arguments through unchanged
            // and none of its own planner or validation checks apply to this
            // private target. Two arities exist so the absent second argument
            // needs no invented nil plan node.
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("stop"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("stop"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_absent_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("restart"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("restart"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_absent_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("setpause"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("setpause"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_absent_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("setstepmul"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("setstepmul"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_absent_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("isrunning"),
                op: BuiltinOp::SetMetatable,
                target: gc_option_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("isrunning"),
                op: BuiltinOp::CollectGarbageIsRunning,
                target: gc_option_absent_spec(),
            },
            // The source `step` is the one option that needs an exact root
            // packet as well as its literal data. It keeps `collect`'s proven
            // packet instead of forwarding the option literal, so its private
            // import takes the converted data (when present) plus the packet.
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("step"),
                op: BuiltinOp::CollectGarbageStep,
                target: gc_step_spec(),
            },
            BuiltinRule {
                spelling: "collectgarbage",
                mode: Some("step"),
                op: BuiltinOp::CollectGarbageStep,
                target: gc_step_absent_spec(),
            },
            BuiltinRule {
                spelling: "rawlen",
                mode: None,
                op: BuiltinOp::RawLen,
                target: spec(RAW_LEN_HOST, &[("value", unknown())], HostTypeSchema::Float),
            },
            BuiltinRule {
                spelling: "rawget",
                mode: None,
                op: BuiltinOp::RawGetObject,
                target: spec(
                    "lua_internal::raw_get_object",
                    &[("owner", unknown()), ("key", unknown())],
                    unknown(),
                ),
            },
            BuiltinRule {
                spelling: "next",
                mode: None,
                op: BuiltinOp::NextIsEmpty,
                target: spec(
                    "lua_internal::next_is_empty",
                    &[("owner", unknown())],
                    HostTypeSchema::Bool,
                ),
            },
            BuiltinRule {
                spelling: "rawequal",
                mode: None,
                op: BuiltinOp::UserdataRawEqualNumber,
                target: spec(
                    "lua_internal::userdata_rawequal_number",
                    &[
                        ("table", unknown()),
                        ("key", HostTypeSchema::Float),
                        ("id", HostTypeSchema::Float),
                    ],
                    HostTypeSchema::Bool,
                ),
            },
        ],
        compiler_ops: vec![
            (
                CompilerOp::NewTable,
                spec("lua_internal::new_table", &[], unknown()),
            ),
            (
                CompilerOp::SetEdge,
                spec(
                    "lua_internal::set_edge",
                    &[("from", unknown()), ("key", unknown()), ("to", unknown())],
                    unknown(),
                ),
            ),
            (
                CompilerOp::ReadNumber,
                spec(
                    "lua_internal::read_number",
                    &[("owner", unknown()), ("key", HostTypeSchema::Float)],
                    HostTypeSchema::Float,
                ),
            ),
            (
                CompilerOp::ReadNamedNumber,
                spec(
                    super::host_owner::READ_NAMED_NUMBER,
                    &[("owner", unknown()), ("key", HostTypeSchema::String)],
                    HostTypeSchema::Float,
                ),
            ),
            (
                CompilerOp::ReadPackedText,
                spec(
                    "lua_internal::raw_get_object",
                    &[("owner", unknown()), ("key", unknown())],
                    unknown(),
                ),
            ),
            (
                CompilerOp::PackTable,
                spec(
                    super::host_owner::PACK_TABLE,
                    &[("values", unknown()), ("n", HostTypeSchema::Float)],
                    unknown(),
                ),
            ),
            (
                CompilerOp::PackTableText,
                spec(
                    super::host_owner::PACK_TABLE_TEXT,
                    &[("values", unknown()), ("n", HostTypeSchema::Float)],
                    unknown(),
                ),
            ),
            (
                CompilerOp::ConcatStrings,
                spec(
                    super::host_owner::CONCAT_STRINGS,
                    &[
                        ("left", HostTypeSchema::String),
                        ("right", HostTypeSchema::String),
                    ],
                    HostTypeSchema::String,
                ),
            ),
            (
                CompilerOp::ReturnScalar,
                spec(
                    "lua_internal::return_scalar",
                    &[("value", unknown())],
                    unknown(),
                ),
            ),
            (
                CompilerOp::AllocUserdataLocal,
                spec(
                    "lua_internal::alloc_userdata_local",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::SetNumberUserdata,
                spec(
                    "lua_internal::set_number_userdata",
                    &[
                        ("table", unknown()),
                        ("key", HostTypeSchema::Float),
                        ("id", HostTypeSchema::Float),
                    ],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::InstallUserdataGc,
                spec(
                    "lua_internal::install_userdata_gc",
                    &[
                        ("id", HostTypeSchema::Float),
                        ("metatable", unknown()),
                        (
                            "finalizer",
                            HostTypeSchema::Callable {
                                params: vec![HostTypeSchema::Float],
                                result: Box::new(HostTypeSchema::Bytes),
                            },
                        ),
                    ],
                    HostTypeSchema::Null,
                ),
            ),
            // Test-only schema decoy: the compiler never selects it and the
            // canonical runtime has no adapter for it.
            #[cfg(test)]
            (
                CompilerOp::NewTable,
                spec(
                    "lua_internal::raw_len_alt",
                    &[("value", unknown())],
                    HostTypeSchema::Float,
                ),
            ),
            (
                CompilerOp::AllocFinalizableUserdataLocal,
                spec(
                    "lua_internal::alloc_finalizable_userdata_local",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::CollectPendingFinalizers,
                spec(
                    "lua_internal::collect_pending_finalizers",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Float,
                ),
            ),
            (
                CompilerOp::FinishFinalizerHandoff,
                spec(
                    "lua_internal::finish_finalizer_handoff",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::IssueRootedFinalizer,
                spec(
                    "lua_internal::issue_rooted_finalizer",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Callable {
                        params: vec![HostTypeSchema::Float],
                        result: Box::new(HostTypeSchema::Bytes),
                    },
                ),
            ),
            (
                CompilerOp::CompleteRootedFinalizer,
                spec(
                    "lua_internal::complete_rooted_finalizer",
                    &[
                        ("id", HostTypeSchema::Float),
                        ("result", HostTypeSchema::Bytes),
                    ],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::RetireRootedFinalizer,
                spec(
                    "lua_internal::retire_rooted_finalizer",
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::CollectAfterFinalizerRetirement,
                ordinary_collection_spec(),
            ),
            (
                CompilerOp::ReadRetainedFinalizerUserdata,
                spec(
                    super::host_owner::FINALIZER_READ,
                    &[("metatable", unknown()), ("key", HostTypeSchema::Float)],
                    super::host_owner::finalizer_read_result(),
                ),
            ),
            (
                CompilerOp::GetRootedFinalizerMetatable,
                spec(
                    "lua_internal::get_rooted_finalizer_metatable",
                    &[("id", HostTypeSchema::Float)],
                    unknown(),
                ),
            ),
            (
                CompilerOp::AllocFreshFinalizerUserdata,
                spec(
                    super::host_owner::FINALIZER_FRESH_ALLOC,
                    &[
                        ("metatable", unknown()),
                        ("key", HostTypeSchema::Float),
                        ("id", HostTypeSchema::Float),
                    ],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::ClearRetainedFinalizerEdge,
                spec(
                    super::host_owner::FINALIZER_FRESH_CLEAR,
                    &[("metatable", unknown()), ("key", HostTypeSchema::Float)],
                    HostTypeSchema::Null,
                ),
            ),
            (
                CompilerOp::SelectFreshFinalizer,
                spec(
                    super::host_owner::FINALIZER_FRESH_SELECT,
                    &[("id", HostTypeSchema::Float)],
                    HostTypeSchema::Float,
                ),
            ),
        ],
    })
}

fn ordinary_collection_spec() -> HostTargetSpec {
    spec(
        "lua_internal::collect",
        &[("roots", unknown())],
        HostTypeSchema::Float,
    )
}

impl Profile {
    #[cfg(test)]
    pub fn with_caps(&self, caps: Caps) -> Profile {
        Profile {
            id: self.id,
            caps,
            builtins: self.builtins.clone(),
            compiler_ops: self.compiler_ops.clone(),
        }
    }

    pub fn target_spec(&self, name: &str) -> Option<&HostTargetSpec> {
        self.builtins
            .iter()
            .map(|rule| &rule.target)
            .chain(self.compiler_ops.iter().map(|(_, target)| target))
            .find(|target| target.name == name)
    }

    /// Name recognition precedes operand inspection and lexical shadowing
    /// must remain recognizable even when no mode rule would match.
    fn builtin(&self, spelling: &str) -> Option<&BuiltinRule> {
        self.builtins.iter().find(|rule| rule.spelling == spelling)
    }

    fn builtin_with_mode(&self, spelling: &str, mode: Option<&str>) -> Option<&BuiltinRule> {
        self.builtins
            .iter()
            .find(|rule| rule.spelling == spelling && (rule.mode.is_none() || rule.mode == mode))
    }

    pub fn compiler_op(&self, op: CompilerOp) -> Option<&HostTargetSpec> {
        self.compiler_ops
            .iter()
            .find_map(|(candidate, target)| (*candidate == op).then_some(target))
    }

    pub fn is_builtin_spelling(&self, spelling: &str) -> bool {
        spelling == "newproxy" || self.builtin(spelling).is_some()
    }

    fn builtin_target_name(&self, op: BuiltinOp) -> Option<&'static str> {
        self.builtins
            .iter()
            .find(|rule| rule.op == op)
            .map(|rule| rule.target.name)
    }
}

/// An exact resolved host target: full schema (which carries the catalog
/// fingerprint) plus the pieces the emitter needs to build a host call without
/// ever consulting a catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTarget {
    pub name: String,
    pub params: Vec<HostTypeSchema>,
    pub return_type: HostTypeSchema,
    pub schema: HostImportSchema,
}

#[cfg(test)]
impl HostTarget {
    /// Same operand types and same result type. The import name may differ;
    /// that is what the authorized test replacement exercises.
    fn same_schema_shape(&self, other: &HostTarget) -> bool {
        self.params == other.params
            && self.return_type == other.return_type
            && self.schema.params == other.schema.params
            && self.schema.return_type == other.schema.return_type
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedImport {
    pub name: String,
    pub arity: u8,
    pub return_type: HostTypeSchema,
    pub schema: HostImportSchema,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    EmptyStatement,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteOrigin {
    CallStatement,
    FinalizerRunControl,
    ReturnValue,
    ParenthesizedCollectReturn,
    ReturnNilComparison,
    LocalNilComparison,
    /// The `next(owner) == nil` condition of the single-arm `if`. It shares
    /// the `next` decision with the return comparison but is its own origin so
    /// no return-only path can claim a branch condition.
    IfCondition,
    ProducerFloat,
    /// A `rawlen(table)` site whose exact result is required at a for header.
    ForLimit,
    /// A raw lookup whose result must be proved to be a string.
    LocalInitializer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteDecision {
    Admit(BuiltinOp),
}

impl SiteDecision {
    pub fn op(self) -> BuiltinOp {
        match self {
            Self::Admit(op) => op,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumericListItem {
    pub span: ast::Span,
    pub value: f64,
    pub edge: HostCallId,
}

/// The implicit key is the item's one-based position; it has the same
/// source span as the literal and is never a separate source node.
pub(super) fn numeric_list_entries(
    items: &[NumericListItem],
) -> impl Iterator<Item = (f64, &NumericListItem)> {
    (1_u32..).map(f64::from).zip(items)
}

const NUMERIC_LIST_ITEM: &str = "numeric list item must be a finite decimal number literal";
const NUMERIC_LIST_TRAILING: &str = "numeric list constructor has a trailing separator";
const NUMERIC_LIST_POSITION: &str = "numeric list constructor requires a table local initializer";

fn trailing_list_separator(
    unit: &Unit<'_>,
    last: ast::Span,
    table: ast::Span,
) -> Option<ast::Span> {
    // The general parser accepts trailing separators and does not retain them.
    // Lex the gap so a comma inside a comment is not treated as a separator.
    let tail = unit.text(ast::Span {
        start: last.end,
        end: table.end,
    });
    let tokens = lexer::lex(tail.as_bytes()).ok()?.tokens;
    let token = tokens.first()?;
    matches!(token.kind, lexer::Tok::Char(b',' | b';')).then(|| ast::Span {
        start: last.end + token.span.start,
        end: last.end + token.span.end,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProductOp {
    Mul,
    Div,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprPlan {
    AllocUserdataLocal {
        span: ast::Span,
        callee_span: ast::Span,
        arg_span: ast::Span,
        with_metatable: bool,
        finalizable: bool,
        alloc: HostCallId,
    },
    UserdataLocal {
        span: ast::Span,
        binding: BindingId,
    },
    /// A checked table read in a numeric declaration or rebinding. The
    /// operation owns a source site at `span`, but has no Lua callee name.
    ReadNumber {
        span: ast::Span,
        table: Box<ExprPlan>,
        key: Box<ExprPlan>,
        call: HostCallId,
    },
    /// A whole local initializer reading a proven numeric field by name.
    ReadNamedNumber {
        span: ast::Span,
        table: Box<ExprPlan>,
        name: String,
        call: HostCallId,
    },
    // This is an operand of the terminal observation, not a guest value.
    UserdataNumberIndex {
        span: ast::Span,
        table: Box<ExprPlan>,
        key: Box<ExprPlan>,
    },
    Table {
        span: ast::Span,
        alloc: HostCallId,
    },
    NumericList {
        span: ast::Span,
        alloc: HostCallId,
        items: Vec<NumericListItem>,
    },
    PackTable {
        span: ast::Span,
        spans: [ast::Span; 3],
        args: Vec<pack::Argument>,
        call: HostCallId,
    },
    Unpack {
        span: ast::Span,
        operands: unpack::Operands,
        result: unpack::ResultPlan,
    },
    String {
        span: ast::Span,
        value: String,
    },
    Number {
        span: ast::Span,
        value: f64,
    },
    /// One `+` over two numbers. The span is the whole `BinaryChain`, so the
    /// operator node and the two operands stay three separate ledger entries:
    /// a literal at the chain span could not name this node.
    BinaryAdd {
        span: ast::Span,
        lhs: Box<ExprPlan>,
        rhs: Box<ExprPlan>,
    },
    /// One `-` over two numbers, at the full chain span.
    BinarySub {
        span: ast::Span,
        lhs: Box<ExprPlan>,
        rhs: Box<ExprPlan>,
    },
    /// One left-associative `*` or `/` chain of two or three factors, at the
    /// full chain span. A longer chain has no prefix span, so the operator
    /// node is the whole chain and the factors follow it. The emitter reads
    /// each local slot and does not fold a literal factor into the product.
    Product {
        span: ast::Span,
        op: ProductOp,
        factors: Vec<ExprPlan>,
    },
    /// One `..` over two proven strings, at the full binary expression span.
    ConcatStrings {
        span: ast::Span,
        lhs: Box<ExprPlan>,
        rhs: Box<ExprPlan>,
        call: HostCallId,
    },
    /// One `#` over a proven string, used only as the terminal return value.
    StringLength {
        span: ast::Span,
        operand: Box<ExprPlan>,
        call: HostCallId,
    },
    /// One `#` over a local declared with a fresh table constructor whose
    /// unique sequence border the draft proves. Admitted as a whole local
    /// initializer or terminal return value. The operand is a `Local`; the
    /// border is re-derived from the statement walk rather than carried here.
    TableLength {
        span: ast::Span,
        operand: Box<ExprPlan>,
        call: HostCallId,
    },
    /// One `<` over two numbers, used only as a branch condition.
    NumericLt {
        span: ast::Span,
        lhs: Box<ExprPlan>,
        rhs: Box<ExprPlan>,
    },
    /// One `>` over two numbers, used only as a descending while condition.
    /// Emission reuses Core `Gt`; this is not an if condition.
    NumericGt {
        span: ast::Span,
        lhs: Box<ExprPlan>,
        rhs: Box<ExprPlan>,
    },
    Bool {
        span: ast::Span,
        value: bool,
    },
    Nil {
        span: ast::Span,
    },
    Local {
        span: ast::Span,
        binding: BindingId,
        use_span: ast::Span,
    },
    GlobalName {
        span: ast::Span,
        name: String,
    },
    Call {
        span: ast::Span,
        site: SiteId,
    },
    ParenthesizedCollect {
        span: ast::Span,
        call: Box<ExprPlan>,
    },
    // Retain the comparison and operand spans for sealing, but emit one
    // Boolean host call instead of exposing either result of Lua's next.
    NextIsEmpty {
        span: ast::Span,
        call_span: ast::Span,
        nil_span: ast::Span,
        site: SiteId,
    },
    /// Closed terminal check for weak-value table entry cleanup with a
    /// strong-owner control. Reuses the private `read_pending_table` host op.
    WeakValueEntryCheck(Box<weak_value_entry::Plan>),
    /// One proven `rawget` of key 1, used only as the receiver of the rooted
    /// nil field delete. The span is the parenthesized receiver, matching the
    /// shape ledger's `AstOther("expr")` node. The host call is nested in the
    /// existing `set_edge`; it does not allocate a root or a cache local.
    RootedWeakLookup {
        span: ast::Span,
        call_span: ast::Span,
        owner: BindingId,
        owner_span: ast::Span,
        key_span: ast::Span,
        key: f64,
        call: HostCallId,
    },
}

impl ExprPlan {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::AllocUserdataLocal { span, .. }
            | Self::UserdataLocal { span, .. }
            | Self::UserdataNumberIndex { span, .. }
            | Self::ReadNumber { span, .. }
            | Self::ReadNamedNumber { span, .. }
            | Self::Table { span, .. }
            | Self::NumericList { span, .. }
            | Self::PackTable { span, .. }
            | Self::Unpack { span, .. }
            | Self::String { span, .. }
            | Self::Number { span, .. }
            | Self::BinaryAdd { span, .. }
            | Self::BinarySub { span, .. }
            | Self::Product { span, .. }
            | Self::ConcatStrings { span, .. }
            | Self::StringLength { span, .. }
            | Self::TableLength { span, .. }
            | Self::NumericLt { span, .. }
            | Self::NumericGt { span, .. }
            | Self::Bool { span, .. }
            | Self::Nil { span }
            | Self::Local { span, .. }
            | Self::GlobalName { span, .. }
            | Self::Call { span, .. }
            | Self::ParenthesizedCollect { span, .. }
            | Self::NextIsEmpty { span, .. }
            | Self::RootedWeakLookup { span, .. } => *span,
            Self::WeakValueEntryCheck(plan) => plan.span,
        }
    }

    fn kind(&self) -> NodeKind {
        match self {
            Self::Table { .. } | Self::NumericList { .. } => NodeKind::ExprTable,
            Self::PackTable { .. } => NodeKind::ExprPackTable,
            Self::Unpack { .. } => NodeKind::ExprUnpack,
            Self::String { value, .. } => NodeKind::ExprString(value.as_bytes().to_vec()),
            Self::Number { value, .. } => NodeKind::ExprNumber(value.to_bits()),
            Self::BinaryAdd { .. } => NodeKind::ExprBinaryAdd,
            Self::BinarySub { .. } => NodeKind::ExprBinarySub,
            Self::Product {
                op: ProductOp::Mul, ..
            } => NodeKind::ExprBinaryMul,
            Self::Product {
                op: ProductOp::Div, ..
            } => NodeKind::ExprBinaryDiv,
            Self::ConcatStrings { .. } => NodeKind::ExprConcatStrings,
            Self::StringLength { .. } => NodeKind::ExprStringLength,
            // `#t` and `#s` are the same `Unary Len` AST node, so both plan
            // variants answer that operator kind; the operand class is what
            // separates them and it is not part of this shape ledger.
            Self::TableLength { .. } => NodeKind::ExprStringLength,
            Self::NumericLt { .. } => NodeKind::ExprNumericLt,
            Self::NumericGt { .. } => NodeKind::ExprNumericGt,
            Self::Bool { value, .. } => NodeKind::ExprBool(*value),
            Self::Nil { .. } => NodeKind::ExprNil,
            Self::Local { .. } | Self::GlobalName { .. } => NodeKind::ExprName,
            Self::Call { .. } | Self::AllocUserdataLocal { .. } => NodeKind::ExprCall,
            Self::ParenthesizedCollect { .. } => NodeKind::ExprParenthesizedCollect,
            Self::UserdataLocal { .. } => NodeKind::ExprName,
            Self::UserdataNumberIndex { .. } | Self::ReadNumber { .. } => NodeKind::ExprIndex,
            Self::ReadNamedNumber { name, .. } => {
                NodeKind::ExprNamedField(name.as_bytes().to_vec())
            }
            Self::NextIsEmpty { .. } => NodeKind::ExprEqualsNil,
            Self::WeakValueEntryCheck(_) => NodeKind::ExprLogicalOr,
            // The parenthesized receiver is not walked into, so the plan node
            // must be the same single `AstOther("expr")` the AST shape records.
            Self::RootedWeakLookup { .. } => NodeKind::AstOther("expr"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetPlan {
    /// A local name rebinding. It carries the name's own span, not the
    /// declaration's: `ast_target_shape` pushes `TargetName` at the name's
    /// span, so the shape ledger only matches when this plan uses the same
    /// one. The binding is what makes the write find the declared slot.
    Name { span: ast::Span, binding: BindingId },
    Field {
        span: ast::Span,
        table: Box<ExprPlan>,
        name: String,
    },
    Index {
        span: ast::Span,
        table: Box<ExprPlan>,
        key: Box<ExprPlan>,
    },
}

impl TargetPlan {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::Name { span, .. } | Self::Field { span, .. } | Self::Index { span, .. } => *span,
        }
    }

    fn kind(&self) -> NodeKind {
        match self {
            Self::Name { .. } => NodeKind::TargetName,
            Self::Field { name, .. } => NodeKind::TargetField(name.as_bytes().to_vec()),
            Self::Index { .. } => NodeKind::TargetIndex,
        }
    }

    /// The receiver the host keys a table write on, or `None` for a name
    /// target, which carries no receiver and belongs only to
    /// [`PlanStmt::SetLocal`].
    fn receiver(&self) -> Option<&ExprPlan> {
        match self {
            Self::Name { .. } => None,
            Self::Field { table, .. } | Self::Index { table, .. } => Some(table),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpairsPlan {
    // Only the synthetic iterator read can use this source proof.
    empty_metatable: bool,
    pub table_binding: BindingId,
    pub value_binding: BindingId,
    pub iterator_span: ast::Span,
    pub callee_span: ast::Span,
    pub receiver_span: ast::Span,
    pub read_call: HostCallId,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PlanStmt {
    Local {
        span: ast::Span,
        binding: BindingId,
        value: ExprPlan,
    },
    UnpackLocals {
        span: ast::Span,
        expr_span: ast::Span,
        operands: unpack::Operands,
        positions: unpack::Fixed<(BindingId, unpack::ResultPlan)>,
    },
    Assign {
        span: ast::Span,
        target: TargetPlan,
        value: ExprPlan,
        edge: HostCallId,
    },
    /// A local name rebinding. It is a distinct variant from `Assign` because
    /// the AST statement is an assign but the runtime form is a slot store, not
    /// a host `set_edge`: it carries no `HostCallId`, no ignored slot and no
    /// receiver, and folding it into `Assign` would force all of those to
    /// become optional. `kind()` still answers `StmtAssign`, because the AST
    /// node it mirrors is one.
    SetLocal {
        span: ast::Span,
        target: TargetPlan,
        value: ExprPlan,
    },
    Call {
        span: ast::Span,
        call: ExprPlan,
    },
    Return {
        span: ast::Span,
        value: ExprPlan,
        finish: HostCallId,
    },
    Do {
        span: ast::Span,
        block: BlockPlan,
    },
    If {
        span: ast::Span,
        cond: ExprPlan,
        body: BlockPlan,
        else_body: Option<BlockPlan>,
    },
    While {
        span: ast::Span,
        cond: ExprPlan,
        body: BlockPlan,
    },
    NumericFor {
        span: ast::Span,
        binding: BindingId,
        start: ExprPlan,
        limit: ExprPlan,
        step: Option<ExprPlan>,
        body: BlockPlan,
        ipairs: Option<Box<IpairsPlan>>,
    },
    PairsSum {
        span: ast::Span,
        traversal: Box<pairs_sum::PairsSum>,
    },
    /// A source `break` inside the numeric-for body admitted by
    /// `scalar_control_for`. It emits the Core `Stmt::Break`, whose nearest loop
    /// is the source `For`; the emitter's depth gates keep it from landing on a
    /// generated loop instead.
    Break {
        span: ast::Span,
    },
    Skipped {
        span: ast::Span,
        reason: SkipReason,
    },
}

impl PlanStmt {
    pub fn span(&self) -> ast::Span {
        match self {
            Self::Local { span, .. }
            | Self::UnpackLocals { span, .. }
            | Self::Assign { span, .. }
            | Self::SetLocal { span, .. }
            | Self::Call { span, .. }
            | Self::Return { span, .. }
            | Self::Do { span, .. }
            | Self::If { span, .. }
            | Self::While { span, .. }
            | Self::NumericFor { span, .. }
            | Self::PairsSum { span, .. }
            | Self::Break { span }
            | Self::Skipped { span, .. } => *span,
        }
    }

    fn kind(&self) -> NodeKind {
        match self {
            Self::Local { .. } | Self::UnpackLocals { .. } => NodeKind::StmtLocal,
            Self::Assign { .. } | Self::SetLocal { .. } => NodeKind::StmtAssign,
            Self::Call { .. } => NodeKind::StmtCall,
            Self::Return { .. } => NodeKind::StmtReturn,
            Self::Do { .. } => NodeKind::StmtDo,
            Self::If { .. } => NodeKind::StmtIf,
            Self::While { .. } => NodeKind::StmtWhile,
            Self::NumericFor {
                ipairs: Some(_), ..
            } => NodeKind::StmtGenericFor,
            Self::NumericFor { .. } => NodeKind::StmtNumericFor,
            Self::PairsSum { .. } => NodeKind::StmtGenericFor,
            Self::Break { .. } => NodeKind::StmtBreak,
            Self::Skipped { .. } => NodeKind::StmtEmpty,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BlockPlan {
    pub span: ast::Span,
    pub stmts: Vec<PlanStmt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// The shared `Local` postfix is the point: every variant names a local's value
// class, and the call sites read as `is_table`/`is_guest_value` rather than a
// bare `Table`.
#[allow(clippy::enum_variant_names)]
pub enum BindingKindPlan {
    TableLocal,
    UserdataLocal,
    ScalarLocal(ScalarClass),
    ProvenStringLocal,
}

/// The scalar value classes a local may hold. A scalar local is a guest value
/// but not a heap object, so it is never a collection root and never a table
/// operand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarClass {
    Number,
    String,
    Bool,
    Nil,
}

impl BindingKindPlan {
    /// A binding a host object operation can key or collect as a root.
    pub fn is_table(self) -> bool {
        matches!(self, Self::TableLocal)
    }

    /// A binding that can be read as an ordinary Lua value.
    pub fn is_guest_value(self) -> bool {
        matches!(
            self,
            Self::TableLocal | Self::ScalarLocal(_) | Self::ProvenStringLocal
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingPlan {
    pub id: BindingId,
    pub name: String,
    pub decl_span: ast::Span,
    pub scope_id: u32,
    pub kind: BindingKindPlan,
    pub visible_from: u32,
    pub visible_to: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOrigin {
    Compiler(CompilerOp),
    /// The sealed allocation safepoint's private constructor. It is not a
    /// `CompilerOp`: the ordinary operation enum keeps its exact original
    /// variants, and only the seal's own checked call record uses this origin.
    SafepointNewTable,
    RunningCallAllocation,
    RunningCallControl,
    ClosureQualification,
    SharedUpvalueQualification,
    TableFieldCallable,
    MethodCall,
    TableCall,
    /// Private catalog for the sealed `__index` read and `__newindex` write.
    IndexMeta,
    TableLengthCallback,
    TableIteration,
    NestedTableFieldChain,
    DetachedInnerCapture,
    MutableNumberUpvalue,
    Source(SiteId),
    StringLength,
    TableLength,
    UserdataCallableObserver,
    /// The compiler-private staged numeric-key read of a pending table.
    PendingTableRead,
    /// The real source-level `setmetatable` consumer, emitted directly from
    /// the staged read and the child's result.
    PendingTableConsume,
    /// The compiler-private numeric-key read for the weak-value entry check.
    WeakValueEntryRead,
    /// The compiler-private numeric-key read of a rooted weak table, nested
    /// as the receiver of one ordinary named nil write.
    RootedWeakLookupRead,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostCallPlan {
    pub id: HostCallId,
    pub span: ast::Span,
    pub line: u32,
    pub column: u32,
    pub origin: HostOrigin,
    pub target: HostTarget,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SitePlan {
    pub id: SiteId,
    pub span: ast::Span,
    pub callee_span: ast::Span,
    pub line: u32,
    pub column: u32,
    pub origin: SiteOrigin,
    pub call: HostCallId,
    pub callee: ExprPlan,
    pub args: Vec<ExprPlan>,
    pub decision: SiteDecision,
    /// Exact resolver bindings live at a collection decision. The emitter
    /// gathers only these slots; it never asks the AST about reachability.
    pub roots: Vec<BindingId>,
}

/// Physical line table built with the pinned lexer newline widths: a lone CR
/// and a lone LF each end one line, while CRLF and LFCR are one break.
/// A bounded diagnostic view of the G0 physical map, not a second scan.
#[derive(Clone, Debug)]
struct Positions {
    physical: PhysicalMap,
    source_len: u32,
}

impl Positions {
    fn diagnostic_position(&self, span: ast::Span) -> Position {
        let start = span.start.min(self.source_len);
        self.position(ast::Span { start, end: start })
            .expect("point lies within the source")
    }

    fn position(&self, span: ast::Span) -> Option<Position> {
        if span.start > span.end || span.end > self.source_len {
            return None;
        }
        Some(Position {
            line: self.physical.line_of(span.start),
            column: self.physical.column_of(span.start),
        })
    }
}

/// The planner can only read a G0-admitted typed AST and its resolver evidence.
pub struct Unit<'s> {
    admitted: AdmittedUnit<'s>,
    positions: Positions,
}

impl std::fmt::Debug for Unit<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Unit")
            .field("positions", &self.positions)
            .finish_non_exhaustive()
    }
}

impl Unit<'_> {
    pub fn source_len(&self) -> u32 {
        self.positions.source_len
    }

    pub fn chunk(&self) -> &ast::Chunk {
        self.admitted.unit().chunk()
    }

    pub fn resolution(&self) -> &resolve::Resolution {
        self.admitted.unit().resolution()
    }

    pub fn position(&self, span: ast::Span) -> Option<Position> {
        self.positions.position(span)
    }

    pub fn text(&self, span: ast::Span) -> &str {
        self.admitted
            .unit()
            .source()
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
    }

    fn use_at(&self, span: ast::Span) -> Option<&resolve::NameUse> {
        self.resolution()
            .uses
            .iter()
            .find(|use_site| use_site.span == span)
    }
}

fn diagnostic_position(unit: &Unit<'_>, span: ast::Span) -> Position {
    unit.positions.diagnostic_position(span)
}

fn error(unit: &Unit<'_>, phase: Phase, span: ast::Span, kind: PlanErrorKind) -> PlanError {
    let Position { line, column } = diagnostic_position(unit, span);
    PlanError {
        phase,
        span,
        line,
        column,
        kind,
    }
}

fn error_from_lines(
    lines: &Positions,
    span: ast::Span,
    phase: Phase,
    kind: PlanErrorKind,
) -> PlanError {
    let position = lines.diagnostic_position(span);
    error_with_position(position.line, position.column, span, phase, kind)
}

fn error_with_position(
    line: u32,
    column: u32,
    span: ast::Span,
    phase: Phase,
    kind: PlanErrorKind,
) -> PlanError {
    PlanError {
        phase,
        span,
        line,
        column,
        kind,
    }
}

/// Check the strict byte bound before G0 can allocate, lex or parse. The
/// original bytes and analysis are then used directly through admission.
#[cfg(test)]
pub fn analyze(source: &str) -> Result<Unit<'_>, PlanError> {
    analyze_with_caps(source, S1A_CAPS)
}

pub fn analyze_with_caps(source: &str, caps: Caps) -> Result<Unit<'_>, PlanError> {
    let source_len = u32::try_from(source.len()).unwrap_or(u32::MAX);
    if source.len() > caps.source_bytes as usize {
        return Err(error_with_position(
            1,
            1,
            ast::Span::new(0, source_len as usize),
            Phase::Analyze,
            PlanErrorKind::CapExceeded {
                cap: "source_bytes",
                used: source_len,
                limit: caps.source_bytes,
            },
        ));
    }
    let unit = analysis::analyze(source).map_err(|failure| {
        error_with_position(
            failure.physical_line,
            failure.physical_column,
            failure.span,
            Phase::Analyze,
            PlanErrorKind::Admission {
                message: failure.message,
            },
        )
    })?;
    let positions = Positions {
        source_len,
        physical: unit.physical().clone(),
    };
    // Strict S1a has no source imports. Use G0's resolver evidence for the
    // literal span, before admission can publish edges or a skip list.
    if let Some(import) = unit.resolution().imports.first() {
        return Err(error_from_lines(
            &positions,
            import.spec_span,
            Phase::Analyze,
            PlanErrorKind::ImportRefused {
                spec: String::from_utf8_lossy(&import.spec).into_owned(),
            },
        ));
    }
    let admitted = analysis::admit(
        unit,
        analysis::PRODUCTION_PROFILE,
        analysis::PRODUCTION_HOST_CATALOG,
    )
    .map_err(|failure| {
        error_from_lines(
            &positions,
            failure.span,
            Phase::Analyze,
            PlanErrorKind::Admission {
                message: failure.message,
            },
        )
    })?;
    debug_assert!(admitted.statements_to_skip().is_empty());
    debug_assert!(admitted.projected().is_empty());
    Ok(Unit {
        admitted,
        positions,
    })
}

/// Resolve one profile target against the exact immutable catalog.
pub fn resolve_target(
    catalog: &HostApiCatalog,
    profile: &Profile,
    name: &str,
    span: ast::Span,
    position: Position,
) -> Result<HostTarget, PlanError> {
    let failure =
        |kind| error_with_position(position.line, position.column, span, Phase::Plan, kind);
    let Some(spec) = profile.target_spec(name) else {
        return Err(failure(PlanErrorKind::MissingCatalogEntry {
            name: name.to_string(),
        }));
    };
    let private = match name {
        super::host_owner::READ_NAMED_NUMBER => Some(super::host_owner::named_number_catalog()),
        super::host_owner::PACK_TABLE => Some(super::host_owner::pack_table_catalog()),
        super::host_owner::PACK_TABLE_TEXT => Some(super::host_owner::pack_table_text_catalog()),
        super::host_owner::CONCAT_STRINGS => Some(super::host_owner::string_catalog()),
        super::host_owner::NEW_TABLE_AT_SAFEPOINT => {
            Some(super::host_owner::allocation_safepoint_catalog())
        }
        super::host_owner::GC_OPTION | super::host_owner::GC_OPTION_ABSENT => {
            Some(super::host_owner::scheduler_option_catalog())
        }
        super::host_owner::GC_STEP | super::host_owner::GC_STEP_ABSENT => {
            Some(super::host_owner::scheduler_step_catalog())
        }
        super::host_owner::FINALIZER_READ => Some(super::host_owner::finalizer_read_catalog()),
        super::host_owner::FINALIZER_FRESH_ALLOC
        | super::host_owner::FINALIZER_FRESH_CLEAR
        | super::host_owner::FINALIZER_FRESH_SELECT => {
            Some(super::host_owner::finalizer_fresh_catalog())
        }
        _ => None,
    }
    .transpose()
    .map_err(|_| {
        failure(PlanErrorKind::MissingCatalogEntry {
            name: name.to_string(),
        })
    })?;
    let catalog = private.as_deref().unwrap_or(catalog);
    match_target_spec(catalog, spec, name, span, position, Phase::Plan)
}

/// Validate one exact schema identity against one already-selected immutable
/// catalog. A private catalog is supplied by its owner, so this never consults
/// the profile or reclassifies a target by spelling.
fn match_target_spec(
    catalog: &HostApiCatalog,
    spec: &HostTargetSpec,
    name: &str,
    span: ast::Span,
    position: Position,
    phase: Phase,
) -> Result<HostTarget, PlanError> {
    let failure = |kind| error_with_position(position.line, position.column, span, phase, kind);
    let named = catalog.functions_named(name);
    let function: &HostFunctionSchema = match named.as_slice() {
        [] => {
            return Err(failure(PlanErrorKind::MissingCatalogEntry {
                name: name.to_string(),
            }));
        }
        [single] => single,
        _ => {
            return Err(failure(PlanErrorKind::DuplicateCatalogIdentity {
                name: name.to_string(),
            }));
        }
    };
    let expected_params = spec
        .params
        .iter()
        .map(|(name, ty)| format!("{name}:{ty:?}:Value"))
        .collect::<Vec<_>>()
        .join(",");
    let actual_params = function
        .params
        .iter()
        .map(|param| format!("{}:{:?}:{:?}", param.name, param.ty, param.passing))
        .collect::<Vec<_>>()
        .join(",");
    if function.params.len() != spec.params.len() {
        return Err(failure(PlanErrorKind::WrongArity {
            expected: u8::try_from(spec.params.len()).unwrap_or(u8::MAX),
            actual: function.params.len(),
        }));
    }
    let exact_params = spec
        .params
        .iter()
        .zip(&function.params)
        .all(|((name, ty), param)| {
            *name == param.name && *ty == param.ty && param.passing == vm::HostParamPassing::Value
        });
    if !exact_params || function.return_type != spec.return_type {
        return Err(failure(PlanErrorKind::CatalogSchemaMismatch {
            name: name.to_string(),
            expected: format!("({expected_params}) -> {:?}", spec.return_type),
            actual: format!("({actual_params}) -> {:?}", function.return_type),
        }));
    }
    Ok(HostTarget {
        name: function.name.clone(),
        params: function
            .params
            .iter()
            .map(|param| param.ty.clone())
            .collect(),
        return_type: function.return_type.clone(),
        schema: HostImportSchema::from_function(catalog, function),
    })
}

/// Resolve a module-owned exact specification against its private catalog.
pub(super) fn resolve_exact_target(
    unit: &Unit<'_>,
    spec: &HostTargetSpec,
    catalog: &HostApiCatalog,
    span: ast::Span,
    phase: Phase,
) -> Result<HostTarget, PlanError> {
    let position = diagnostic_position(unit, span);
    match_target_spec(catalog, spec, spec.name, span, position, phase)
}

fn cap_error(
    unit: &Unit<'_>,
    cap: &'static str,
    used: u32,
    limit: u32,
    span: ast::Span,
) -> PlanError {
    error(
        unit,
        Phase::Plan,
        span,
        PlanErrorKind::CapExceeded { cap, used, limit },
    )
}

impl Budget {
    fn add_block(&mut self, caps: Caps, span: ast::Span, unit: &Unit<'_>) -> Result<(), PlanError> {
        self.blocks = self.blocks.saturating_add(1);
        if self.blocks > caps.blocks {
            return Err(cap_error(unit, "blocks", self.blocks, caps.blocks, span));
        }
        Ok(())
    }

    fn add_binding(
        &mut self,
        caps: Caps,
        span: ast::Span,
        unit: &Unit<'_>,
    ) -> Result<(), PlanError> {
        self.bindings = self.bindings.saturating_add(1);
        if self.bindings > caps.bindings {
            return Err(cap_error(
                unit,
                "bindings",
                self.bindings,
                caps.bindings,
                span,
            ));
        }
        self.add_local(caps, span, unit)
    }

    fn add_local(&mut self, caps: Caps, span: ast::Span, unit: &Unit<'_>) -> Result<(), PlanError> {
        self.locals = self.locals.saturating_add(1);
        if self.locals > caps.locals {
            return Err(cap_error(unit, "locals", self.locals, caps.locals, span));
        }
        Ok(())
    }

    fn add_call_site(
        &mut self,
        caps: Caps,
        span: ast::Span,
        unit: &Unit<'_>,
    ) -> Result<(), PlanError> {
        self.call_sites = self.call_sites.saturating_add(1);
        if self.call_sites > caps.call_sites {
            return Err(cap_error(
                unit,
                "call_sites",
                self.call_sites,
                caps.call_sites,
                span,
            ));
        }
        Ok(())
    }

    fn add_host_call(
        &mut self,
        caps: Caps,
        span: ast::Span,
        unit: &Unit<'_>,
    ) -> Result<(), PlanError> {
        self.host_calls = self.host_calls.saturating_add(1);
        if self.host_calls > caps.host_calls_absolute {
            return Err(cap_error(
                unit,
                "host_calls",
                self.host_calls,
                caps.host_calls_absolute,
                span,
            ));
        }
        Ok(())
    }

    fn add_ast(&mut self, caps: Caps, span: ast::Span, unit: &Unit<'_>) -> Result<(), PlanError> {
        self.ast_nodes = self.ast_nodes.saturating_add(1);
        if self.ast_nodes > caps.ast_nodes {
            return Err(cap_error(
                unit,
                "ast_nodes",
                self.ast_nodes,
                caps.ast_nodes,
                span,
            ));
        }
        Ok(())
    }

    fn add_plan_node(
        &mut self,
        caps: Caps,
        span: ast::Span,
        unit: &Unit<'_>,
    ) -> Result<(), PlanError> {
        self.plan_nodes = self.plan_nodes.saturating_add(1);
        if self.plan_nodes > caps.plan_nodes {
            return Err(cap_error(
                unit,
                "plan_nodes",
                self.plan_nodes,
                caps.plan_nodes,
                span,
            ));
        }
        Ok(())
    }

    fn add_instruction(
        &mut self,
        caps: Caps,
        span: ast::Span,
        unit: &Unit<'_>,
    ) -> Result<(), PlanError> {
        self.instructions = self.instructions.saturating_add(1);
        if self.instructions > caps.instructions {
            return Err(cap_error(
                unit,
                "instructions",
                self.instructions,
                caps.instructions,
                span,
            ));
        }
        Ok(())
    }
}

/// A resolver-backed shadow gate over every direct call in the unit, including
/// calls inside function bodies that the strict profile refuses later. It uses
/// resolver binding identity, never spelling lookup of a scope.
fn scan_shadowed_builtin_calls(unit: &Unit<'_>, profile: &Profile) -> Result<(), PlanError> {
    scan_shadowed_builtin_calls_except(unit, profile, None)
}

/// The same shadow gate with one exact callee span exempted. The zero-argument
/// collecting seal has already proven that this terminal call invokes its own
/// declared lexical binding, so a nominal builtin spelling such as `rawlen` is
/// a name, not a shadowed builtin use. Every prefix and child call is still
/// classified.
fn scan_shadowed_builtin_calls_except(
    unit: &Unit<'_>,
    profile: &Profile,
    exempt: Option<ast::Span>,
) -> Result<(), PlanError> {
    fn walk_block(
        unit: &Unit<'_>,
        profile: &Profile,
        block: &ast::Block,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        for stmt in &block.stmts {
            walk_stmt(unit, profile, stmt, exempt)?;
        }
        Ok(())
    }

    fn walk_stmt(
        unit: &Unit<'_>,
        profile: &Profile,
        stmt: &ast::Stmt,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        match stmt {
            ast::Stmt::Do { body, .. } => walk_block(unit, profile, body, exempt),
            ast::Stmt::While { cond, body, .. } => {
                walk_expr(unit, profile, cond, exempt)?;
                walk_block(unit, profile, body, exempt)
            }
            ast::Stmt::Repeat { body, until, .. } => {
                walk_block(unit, profile, body, exempt)?;
                walk_expr(unit, profile, until, exempt)
            }
            ast::Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    walk_expr(unit, profile, &arm.cond, exempt)?;
                    walk_block(unit, profile, &arm.body, exempt)?;
                }
                if let Some(body) = else_body {
                    walk_block(unit, profile, body, exempt)?;
                }
                Ok(())
            }
            ast::Stmt::NumericFor {
                start,
                limit,
                step,
                body,
                ..
            } => {
                walk_expr(unit, profile, start, exempt)?;
                walk_expr(unit, profile, limit, exempt)?;
                if let Some(step) = step {
                    walk_expr(unit, profile, step, exempt)?;
                }
                walk_block(unit, profile, body, exempt)
            }
            ast::Stmt::GenericFor { iters, body, .. } => {
                for iter in &iters.exprs {
                    walk_expr(unit, profile, iter, exempt)?;
                }
                walk_block(unit, profile, body, exempt)
            }
            ast::Stmt::Local { values, .. } => {
                for value in &values.exprs {
                    walk_expr(unit, profile, value, exempt)?;
                }
                Ok(())
            }
            ast::Stmt::LocalFunction { func, .. } => walk_func(unit, profile, func, exempt),
            ast::Stmt::Function { body, .. } => walk_func(unit, profile, body, exempt),
            ast::Stmt::Assign {
                targets, values, ..
            } => {
                for target in targets {
                    walk_target(unit, profile, target, exempt)?;
                }
                for value in &values.exprs {
                    walk_expr(unit, profile, value, exempt)?;
                }
                Ok(())
            }
            ast::Stmt::CompoundAssign { target, value, .. } => {
                walk_target(unit, profile, target, exempt)?;
                walk_expr(unit, profile, value, exempt)
            }
            ast::Stmt::Call { call, .. } => walk_expr(unit, profile, call, exempt),
            ast::Stmt::Return { values, .. } => {
                for value in &values.exprs {
                    walk_expr(unit, profile, value, exempt)?;
                }
                Ok(())
            }
            ast::Stmt::Empty { .. }
            | ast::Stmt::Label { .. }
            | ast::Stmt::Goto { .. }
            | ast::Stmt::Break { .. }
            | ast::Stmt::Continue { .. } => Ok(()),
        }
    }

    fn walk_func(
        unit: &Unit<'_>,
        profile: &Profile,
        func: &ast::FuncBody,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        walk_block(unit, profile, &func.body, exempt)
    }

    fn walk_target(
        unit: &Unit<'_>,
        profile: &Profile,
        target: &ast::AssignTarget,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        match target {
            ast::AssignTarget::Name(_) => Ok(()),
            ast::AssignTarget::Index { table, key, .. } => {
                walk_expr(unit, profile, table, exempt)?;
                walk_expr(unit, profile, key, exempt)
            }
            ast::AssignTarget::Field { table, .. } => walk_expr(unit, profile, table, exempt),
        }
    }

    fn walk_expr(
        unit: &Unit<'_>,
        profile: &Profile,
        expr: &ast::Expr,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        if let ast::Expr::SuffixChain { base, steps, .. } = expr
            && let ast::Expr::Name { span, name } = base.as_ref()
            && let [
                ast::Suffix::Call {
                    args: ast::Args::List(list),
                    nav: false,
                    ..
                },
            ] = steps.as_slice()
        {
            let spelling = std::str::from_utf8(&name.bytes).ok();
            if let Some(spelling) = spelling
                && profile.is_builtin_spelling(spelling)
                && let Some(use_site) = unit.use_at(*span)
                && let Some(binding) = use_site.binding
                && exempt != Some(*span)
            {
                return Err(error(
                    unit,
                    Phase::Plan,
                    *span,
                    PlanErrorKind::ShadowedBuiltin {
                        spelling: spelling.to_string(),
                        binding,
                    },
                ));
            }
            for arg in &list.exprs {
                walk_expr(unit, profile, arg, exempt)?;
            }
            return Ok(());
        }
        match expr {
            ast::Expr::Paren { inner, .. } => walk_expr(unit, profile, inner, exempt),
            ast::Expr::Unary { expr, .. } => walk_expr(unit, profile, expr, exempt),
            ast::Expr::Binary { left, right, .. } => {
                walk_expr(unit, profile, left, exempt)?;
                walk_expr(unit, profile, right, exempt)
            }
            ast::Expr::BinaryChain { base, steps, .. } => {
                walk_expr(unit, profile, base, exempt)?;
                for step in steps {
                    walk_expr(unit, profile, &step.expr, exempt)?;
                }
                Ok(())
            }
            ast::Expr::Ternary {
                cond,
                then_expr,
                else_expr,
                ..
            } => {
                walk_expr(unit, profile, cond, exempt)?;
                walk_expr(unit, profile, then_expr, exempt)?;
                walk_expr(unit, profile, else_expr, exempt)
            }
            ast::Expr::SuffixChain { base, steps, .. } => {
                walk_expr(unit, profile, base, exempt)?;
                for step in steps {
                    match step {
                        ast::Suffix::Field { .. } => {}
                        ast::Suffix::Index { key, .. } => walk_expr(unit, profile, key, exempt)?,
                        ast::Suffix::Call { args, .. } | ast::Suffix::Method { args, .. } => {
                            match args {
                                ast::Args::List(list) => {
                                    for arg in &list.exprs {
                                        walk_expr(unit, profile, arg, exempt)?;
                                    }
                                }
                                ast::Args::String { .. } => {}
                                ast::Args::Table { fields, .. } => {
                                    for field in fields {
                                        walk_field(unit, profile, field, exempt)?;
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            ast::Expr::Function { body, .. } => walk_func(unit, profile, body, exempt),
            ast::Expr::ShortFunction { body, .. } => match body.as_ref() {
                ast::ShortBody::Expr(inner) => walk_expr(unit, profile, inner, exempt),
                ast::ShortBody::Block(block) => walk_block(unit, profile, block, exempt),
            },
            ast::Expr::Table { fields, .. } => {
                for field in fields {
                    walk_field(unit, profile, field, exempt)?;
                }
                Ok(())
            }
            ast::Expr::Nil { .. }
            | ast::Expr::Bool { .. }
            | ast::Expr::Number { .. }
            | ast::Expr::String { .. }
            | ast::Expr::Vararg { .. }
            | ast::Expr::Name { .. } => Ok(()),
        }
    }

    fn walk_field(
        unit: &Unit<'_>,
        profile: &Profile,
        field: &ast::Field,
        exempt: Option<ast::Span>,
    ) -> Result<(), PlanError> {
        match field {
            ast::Field::Index { key, value, .. } => {
                walk_expr(unit, profile, key, exempt)?;
                walk_expr(unit, profile, value, exempt)
            }
            ast::Field::Name { value, .. } | ast::Field::Item { value, .. } => {
                walk_expr(unit, profile, value, exempt)
            }
        }
    }

    walk_block(unit, profile, &unit.chunk().body, exempt)
}

const LOCAL_INITIALIZER_ALIAS: &str = "local initializer aliases another local";
const COUNT_VALUE_POSITION: &str =
    "collectgarbage('count') requires a terminal return or a local initializer";
const RAWGET_TERMINAL_RETURN: &str = "rawget requires a terminal return";
const RAWEQUAL_TERMINAL_RETURN: &str = "rawequal requires a terminal return";

#[derive(Clone, Copy)]
enum LoopKind {
    While,
    NumericFor,
    PairsSum,
}

impl LoopKind {
    fn quota_refusal(self, previous: Self) -> &'static str {
        match (self, previous) {
            (Self::While, Self::While) => "second while in chunk",
            (Self::NumericFor, Self::NumericFor) => "second numeric for in chunk",
            (Self::While, Self::NumericFor) => {
                "a numeric for already occupies the chunk's one loop"
            }
            (Self::NumericFor, Self::While) => "a while already occupies the chunk's one loop",
            (Self::PairsSum, _) | (_, Self::PairsSum) => "generic for",
        }
    }
}

struct Planner<'a, 'u> {
    unit: &'u Unit<'u>,
    catalog: &'a HostApiCatalog,
    profile: &'a Profile,
    budget: Budget,
    bindings: Vec<BindingPlan>,
    sites: Vec<SitePlan>,
    calls: Vec<HostCallPlan>,
    scopes: Vec<Vec<BindingId>>,
    block_depth: u32,
    /// One-armed `if` bodies do not nest: a second `if` inside a body would
    /// need a lowering certification does not model yet.
    if_depth: u32,
    loop_seen: Option<LoopKind>,
    allow_typed_table_reads: bool,
    ordinary_chunk: bool,
    pack_seen: bool,
    max_roots: u32,
    ignored_slot_charged: bool,
    /// One sealed penultimate table-constructor span, if this draft is the
    /// allocation-safepoint seal. `None` for every ordinary draft.
    safepoint_alloc: Option<ast::Span>,
    /// True while planning the body of a scalar-control numeric `for`: a body
    /// whose statement classes are judged by the scalar proof (it carries a
    /// source `break`, an `if`, or a `do` — with or without a `break`). It
    /// admits `Break` and routes `If` arms through the scalar recursion.
    /// `Do`/`If` do not clear it, and nested loops are refused before they can
    /// be planned, so it names the nearest source loop exactly.
    scalar_control_for: bool,
}

/// Private mutable plan. It has no public constructor, no public field and no
/// emitter input; `seal_draft` consumes it.
#[derive(Debug)]
struct PlanDraft<'u> {
    profile_id: &'static str,
    caps: Caps,
    chunk: BlockPlan,
    bindings: Vec<BindingPlan>,
    sites: Vec<SitePlan>,
    calls: Vec<HostCallPlan>,
    budget: Budget,
    positions: Positions,
    unit: &'u Unit<'u>,
    #[cfg(test)]
    target_overrides: Vec<(SiteId, HostTarget)>,
}

/// A validated plan. Fields are private and there is no mutable accessor, so
/// parent tests and the sibling emitter can only read it. The seal marker
/// cannot be named outside this module.
#[derive(Debug)]
pub struct PlannedUnit {
    #[cfg(test)]
    profile_id: &'static str,
    #[cfg(test)]
    caps: Caps,
    chunk: BlockPlan,
    #[cfg(test)]
    bindings: Vec<BindingPlan>,
    sites: Vec<SitePlan>,
    calls: Vec<HostCallPlan>,
    budget: Budget,
    positions: Positions,
    callable: Option<CallablePlan>,
    _seal: Seal,
}

#[derive(Debug)]
pub(super) enum CallablePlan {
    ClosureQualification(Box<closure_capture_gc::Witness>),
    SharedUpvalueQualification(Box<shared_upvalue_gc::Witness>),
    TableFieldCallable(Box<table_field_callable::Witness>),
    MethodCall(Box<method_call::Witness>),
    TableCall(Box<table_call::Witness>),
    IndexFallback(Box<index_fallback::Witness>),
    NewindexStore(Box<newindex_store::Witness>),
    TableLength(Box<table_length::Witness>),
    TableIteration(Box<table_iteration::Witness>),
    NextTableSum(Box<next_table_sum::Witness>),
    RecursiveSum(Box<recursive_sum::Witness>),
    RecursiveAccumulator(Box<recursive_accumulator::Witness>),
    TwoParamSum(Box<two_param_sum::Witness>),
    TerminalBranch(Box<terminal_branch::Witness>),
    TerminalEquality(Box<terminal_equality::Witness>),
    TerminalLessThan(Box<terminal_less_than::Witness>),
    TerminalNotEqual(Box<terminal_not_equal::Witness>),
    TerminalLocalArms(Box<terminal_local_arms::Witness>),
    TerminalLocalLiteral(Box<terminal_local_literal::Witness>),
    TerminalLeLiteral(Box<terminal_le_literal::Witness>),
    TerminalMixedArms(Box<terminal_mixed_arms::Witness>),
    TerminalTwoNameEquality(Box<terminal_two_name_equality::Witness>),
    TerminalTwoNameInequality(Box<terminal_two_name_inequality::Witness>),
    TerminalEqNameThen(Box<terminal_eq_name_then::Witness>),
    TerminalTwoNameLe(Box<terminal_two_name_le::Witness>),
    TerminalNotEqualLiteral(Box<terminal_not_equal_literal::Witness>),
    TerminalTwoNameLeLiteral(Box<terminal_two_name_le_literal::Witness>),
    TerminalTwoNameLtMixed(Box<terminal_two_name_lt_mixed::Witness>),
    TerminalTwoNameNeMixed(Box<terminal_two_name_ne_mixed::Witness>),
    TerminalTwoNameEqMixed(Box<terminal_two_name_eq_mixed::Witness>),
    TerminalTwoNameEqArms(Box<terminal_two_name_eq_arms::Witness>),
    TerminalTwoNameLeMixed(Box<terminal_two_name_le_mixed::Witness>),
    TerminalLeNameThen(Box<terminal_le_name_then::Witness>),
    TerminalNeNameThen(Box<terminal_ne_name_then::Witness>),
    TerminalGuardReturn(Box<terminal_guard_return::Witness>),
    TwoNameLocal(Box<two_name_local::Witness>),
    LocalSwap(Box<local_swap::Witness>),
    ReturnLocalAdd(Box<return_local_add::Witness>),
    ReturnLocalSub(Box<return_local_sub::Witness>),
    ReturnLocalProduct(Box<return_local_product::Witness>),
    ReturnTwoLocalSum(Box<return_two_local_sum::Witness>),
    ReturnLocalMinusLiteral(Box<return_local_minus_literal::Witness>),
    TerminalLocalMulAssign(Box<terminal_local_mul_assign::Witness>),
    TerminalLocalSelfAddAssign(Box<terminal_local_self_add_assign::Witness>),
    TerminalLocalAddAssign(Box<terminal_local_add_assign::Witness>),
    TerminalTwoLocalAddAssign(Box<terminal_two_local_add_assign::Witness>),
    TerminalLocalSubAssign(Box<terminal_local_sub_assign::Witness>),
    ReturnLocalTimesLiteral(Box<return_local_times_literal::Witness>),
    ReturnLocalDivLiteral(Box<return_local_div_literal::Witness>),
    ReturnLocalModLiteral(Box<return_local_mod_literal::Witness>),
    ReturnLocalSelfSum(Box<return_local_self_sum::Witness>),
    ReturnLocalSelfDiff(Box<return_local_self_diff::Witness>),
    ReturnLocalSelfProduct(Box<return_local_self_product::Witness>),
    ReturnLocalSelfQuotient(Box<return_local_self_quotient::Witness>),
    ReturnLocalSelfRemainder(Box<return_local_self_remainder::Witness>),
    TerminalLocalSelfMulAssign(Box<terminal_local_self_mul_assign::Witness>),
    TerminalLocalSelfSubAssign(Box<terminal_local_self_sub_assign::Witness>),
    TerminalLocalSelfDivAssign(Box<terminal_local_self_div_assign::Witness>),
    TerminalLocalSelfRemAssign(Box<terminal_local_self_rem_assign::Witness>),
    TerminalLocalModAssign(Box<terminal_local_mod_assign::Witness>),
    TerminalLocalDivAssign(Box<terminal_local_div_assign::Witness>),
    ReturnTwoLocalMod(Box<return_two_local_mod::Witness>),
    TerminalTwoLocalModAssign(Box<terminal_two_local_mod_assign::Witness>),
    TerminalTwoLocalDivAssign(Box<terminal_two_local_div_assign::Witness>),
    TerminalTwoLocalMulAssign(Box<terminal_two_local_mul_assign::Witness>),
    TerminalTwoLocalSubAssign(Box<terminal_two_local_sub_assign::Witness>),
    TerminalTwoLocalCmpAssign(Box<terminal_two_local_cmp_assign::Witness>),
    TerminalLocalSelfConcatAssign(Box<terminal_local_self_concat_assign::Witness>),
    TerminalLocalConcatAssign(Box<terminal_local_concat_assign::Witness>),
    TerminalTwoLocalConcatAssign(Box<terminal_two_local_concat_assign::Witness>),
    ReturnParenthesisedSelf(Box<return_parenthesised_self::Witness>),
    ReturnNegatedLocal(Box<return_negated_local::Witness>),
    ReturnDoubleParenthesisedSelf(Box<return_double_parenthesised_self::Witness>),
    ReturnNegatedParenthesisedLocal(Box<return_negated_parenthesised_local::Witness>),
    TerminalLocalNegAssign(Box<terminal_local_neg_assign::Witness>),
    TerminalLocalParenAssign(Box<terminal_local_paren_assign::Witness>),
    NestedTableFieldChain(Box<nested_table_field_chain::Witness>),
    DetachedInnerCapture(Box<nested_table_field_chain::detached_inner_capture::Witness>),
    MutableNumberUpvalue(Box<mutable_number_upvalue::Witness>),
    FloatProducer(producer::Producer),
    UserdataBool(userdata_callable::UserdataCallable, HostCallId),
    UserdataCompletion(
        userdata_callable::UserdataCallable,
        userdata_callable::NormalResult,
    ),
    UserdataResult(
        userdata_callable::UserdataCallable,
        userdata_callable::CallableResult,
    ),
    UserdataFinalizer(
        userdata_callable::UserdataCallable,
        userdata_callable::CallableResult,
        Box<userdata_callable::FinalizerInstall>,
    ),
    ZeroArgCollect(zero_arg_collect::ZeroArgCollect),
    LexicalTableResult(lexical_table_result::LexicalTableResult),
    RunningCallGc(Box<running_call_gc::RunningCallGc>),
    ParallelAssignmentGc(Box<parallel_assignment_gc::ParallelAssignmentGc>),
    AllocationSafepoint(allocation_safepoint::AllocationSafepoint),
    PendingTableArgument(pending_table_argument::PendingTableArgument),
    DynamicCall(Box<dynamic_call::Witness>),
    DynamicCallMissingArgument(Box<dynamic_call::MissingArgument>),
    DynamicCallParenthesized(Box<dynamic_call::ParenthesizedSingleValue>),
    DynamicCallTailCollect(Box<dynamic_call::TailCollect>),
    ReturnLiteralQuotient(Box<return_literal_quotient::Witness>),
    ReturnLiteralConcatChain(Box<return_literal_concat_chain::Witness>),
    ReturnNegatedLiteralMod(Box<return_negated_literal_mod::Witness>),
    ReturnNegatedPower(Box<return_negated_power::Witness>),
    ReturnRightPower(Box<return_right_power::Witness>),
    ReturnTwoLiteralPower(Box<return_two_literal_power::Witness>),
    ReturnZeroAndString(Box<return_zero_and_string::Witness>),
    ReturnNilOrString(Box<return_nil_or_string::Witness>),
    ReturnFalseOrString(Box<return_false_or_string::Witness>),
    ReturnTrueOrString(Box<return_true_or_string::Witness>),
    ReturnZeroOrString(Box<return_zero_or_string::Witness>),
    ReturnTrueAndString(Box<return_true_and_string::Witness>),
    ReturnFalseAndString(Box<return_false_and_string::Witness>),
    ReturnNotFalse(Box<return_not_false::Witness>),
    ReturnNotTrue(Box<return_not_true::Witness>),
    ReturnOneLtTwo(Box<return_one_lt_two::Witness>),
    ReturnTwoLtOne(Box<return_two_lt_one::Witness>),
    ReturnOneGtTwo(Box<return_one_gt_two::Witness>),
    ReturnTwoGtOne(Box<return_two_gt_one::Witness>),
    ReturnOneGeTwo(Box<return_one_ge_two::Witness>),
    ReturnTwoGeOne(Box<return_two_ge_one::Witness>),
    ReturnOneLeTwo(Box<return_one_le_two::Witness>),
    ReturnTwoLeOne(Box<return_two_le_one::Witness>),
    ReturnOneEqTwo(Box<return_one_eq_two::Witness>),
    ReturnListIndex(Box<return_list_index::Witness>),
    ReturnAliasWrite(Box<return_alias_write::Witness>),
    ObjectKeyAlias(Box<object_key_alias::Witness>),
    ReturnParallelIndexSwap(Box<return_parallel_index_swap::Witness>),
    ParallelIndexValueSwap(Box<parallel_index_value_swap::Witness>),
    ParallelIndexSavedIndex(Box<parallel_index_saved_index::Witness>),
    MissingKeyRead(Box<missing_key_read::Witness>),
    ReturnLocalIndex(Box<return_local_index::Witness>),
    ExecCalls(Box<exec_calls::Witness>),
    ProtectedCall(Box<protected_call::Witness>),
    ShortCircuit(Box<short_circuit::Witness>),
}

#[derive(Debug)]
struct Seal;

impl PlannedUnit {
    pub(super) fn callable(&self) -> Option<&CallablePlan> {
        self.callable.as_ref()
    }

    #[cfg(test)]
    pub fn profile_id(&self) -> &'static str {
        self.profile_id
    }

    #[cfg(test)]
    pub fn caps(&self) -> Caps {
        self.caps
    }

    pub fn chunk(&self) -> &BlockPlan {
        &self.chunk
    }

    #[cfg(test)]
    pub fn bindings(&self) -> &[BindingPlan] {
        &self.bindings
    }

    pub fn sites(&self) -> &[SitePlan] {
        &self.sites
    }

    #[cfg(test)]
    pub fn calls(&self) -> &[HostCallPlan] {
        &self.calls
    }

    pub fn budget(&self) -> Budget {
        self.budget
    }

    pub fn position(&self, span: ast::Span) -> Option<Position> {
        self.positions.position(span)
    }

    pub fn call(&self, call: HostCallId) -> Option<&HostCallPlan> {
        self.calls
            .get(call as usize)
            .filter(|candidate| candidate.id == call)
    }

    /// Project the exact import list from the planned host calls, in first-use
    /// order. Same name with a different exact schema is refused rather than
    /// collapsed by name or arity.
    pub fn project_imports(&self) -> Result<Vec<PlannedImport>, PlanError> {
        project_imports(&self.calls, &self.positions)
    }
}

/// The only production planning entry: no draft escapes to the caller.
pub(super) fn seal_source(
    source: &str,
    catalog: &HostApiCatalog,
) -> Result<PlannedUnit, PlanError> {
    let profile = s1a_profile();
    let unit = analyze_with_caps(source, profile.caps)?;
    if let Some(witness) = method_call::derive(&unit) {
        return method_call::seal(&unit, catalog, profile, witness);
    }
    // Two empty table locals, one `__call` function-value assignment,
    // `setmetatable`, and a one-literal call of the first local. The
    // colon-method seal above requires a method statement, so it cannot own
    // this chunk. The check is before the producer prefix gate: that gate
    // refuses a local function it does not plan, and this function is an
    // expression, not a statement the gate owns.
    if let Some(witness) = table_call::derive(&unit) {
        return table_call::seal(&unit, catalog, profile, witness);
    }
    // `{ n = 7 }`, two empty tables, `mt.__index = fallback`, `setmetatable`,
    // and `return obj.n`. The constructor is refused by the ordinary planner,
    // so this seal runs before that refusal. A missing metatable, another
    // literal, or a function `__index` does not match.
    if let Some(witness) = index_fallback::derive(&unit) {
        return index_fallback::seal(&unit, catalog, profile, witness);
    }
    // Three empty tables, `mt.__newindex = store`, `setmetatable`, `obj.n = 9`,
    // and `return store.n`. The return is refused by the ordinary planner.
    // Another literal or a function `__newindex` does not match.
    if let Some(witness) = newindex_store::derive(&unit) {
        return newindex_store::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = table_iteration::derive(&unit) {
        return table_iteration::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = table_length::derive(&unit) {
        return table_length::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = table_field_callable::derive(&unit) {
        return table_field_callable::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = nested_table_field_chain::derive(&unit) {
        return nested_table_field_chain::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = nested_table_field_chain::detached_inner_capture::derive(&unit) {
        return nested_table_field_chain::detached_inner_capture::seal(
            &unit, catalog, profile, witness,
        );
    }
    if userdata_callable::has_metatable_root_shape(&unit) {
        return userdata_callable::seal_metatable_root(&unit, catalog, profile);
    }
    if userdata_callable::has_scoped_finalizer_shape(&unit) {
        use ast::Stmt::{Call, Do, Return};
        use userdata_callable::is_empty_do_marker;

        let stmts = unit.chunk().body.stmts.as_slice();
        // Only a complete continuation can select a lifecycle seal. The
        // seals still check bindings, operands, and budgets before emission.
        if let [
            Do { .. },
            Call { .. },
            handoff,
            invoke,
            complete,
            tail @ ..,
            Return { values, .. },
        ] = stmts
            && values.exprs.is_empty()
            && is_empty_do_marker(handoff, 1)
            && is_empty_do_marker(invoke, 2)
            && is_empty_do_marker(complete, 3)
        {
            match tail {
                [] => {
                    if userdata_callable::has_child_metatable_write_shape(&unit) {
                        return userdata_callable::seal_child_metatable_write(
                            &unit, catalog, profile,
                        );
                    }
                    return userdata_callable::seal_finalizer_completion(&unit, catalog, profile);
                }
                [retire] if is_empty_do_marker(retire, 4) => {
                    return userdata_callable::seal_finalizer_retirement(&unit, catalog, profile);
                }
                [retire, Call { .. }] if is_empty_do_marker(retire, 4) => {
                    return userdata_callable::seal_finalizer_reclaim(&unit, catalog, profile);
                }
                _ => {}
            }
        }
        match stmts {
            [Do { body, .. }, Call { .. }, handoff, Return { .. }]
                if is_empty_do_marker(handoff, 1) =>
            {
                if body.stmts.len() == 6 {
                    return userdata_callable::seal_table_exclusion(&unit, catalog, profile);
                }
                return userdata_callable::seal_handoff(&unit, catalog, profile);
            }
            [Do { .. }, Call { .. }, Do { .. }, Do { .. }, Return { .. }] => {
                return userdata_callable::seal_invocation(&unit, catalog, profile);
            }
            [Do { .. }, Call { .. }, Return { .. }] => {
                return userdata_callable::seal_publication(&unit, catalog, profile);
            }
            _ => {}
        }
    }
    // A declaration without the surrounding callable shape belongs to the
    // ordinary planner, which reports the local function at its own span.
    if userdata_callable::has_callable_root_shape(&unit) {
        return userdata_callable::seal(&unit, catalog, profile);
    }
    if parallel_assignment_gc::has_shape(&unit) {
        return parallel_assignment_gc::seal(&unit, catalog, profile);
    }
    if running_call_gc::has_shape(&unit) {
        return running_call_gc::seal(&unit, catalog, profile);
    }
    if let Some(witness) = shared_upvalue_gc::derive(&unit) {
        return shared_upvalue_gc::seal(&unit, catalog, profile, witness);
    }
    // The missing-argument dynamic call must be selected before the producer
    // prefix gate: `producer::has_producer_shape` admits any later call to a
    // two-parameter local function, including the one-argument call this seal
    // owns, and the producer seal would refuse it. This check is exact, so
    // every source the producer gate owns still reaches it unchanged.
    if dynamic_call::has_missing_shape(&unit, profile) {
        return dynamic_call::seal_missing(&unit, catalog, profile);
    }
    // The parenthesized-call shape is disjoint from the leading structural
    // gates (it has no `Do` block, no field/index step and a zero-parameter
    // callee). It is checked here so the exact seal is reached before the
    // generic producer/collect gates, which would refuse a local function
    // statement they do not own.
    if dynamic_call::has_parenthesized_shape(&unit, profile) {
        return dynamic_call::seal_parenthesized(&unit, catalog, profile);
    }
    // The tail-forwarding shape is disjoint from the same leading gates: two
    // zero-parameter local functions, one captured local call in a tail
    // position and a two-name local assignment. It is checked here, before the
    // generic producer/collect gates, for the same reason as the parenthesized
    // shape.
    if dynamic_call::has_tail_collect_shape(&unit, profile) {
        return dynamic_call::seal_tail_collect(&unit, catalog, profile);
    }
    // The select-count shape is five statements: two zero-parameter local
    // functions, two unbound `select("#", ...)` bindings and one product.
    // It has no table, no field step and no two-parameter callee, so the
    // dynamic-call seals and the producer prefix gate do not own it. It is
    // checked here, before that gate, because the gate refuses a local
    // function it does not plan.
    if let Some(witness) = exec_calls::derive(&unit) {
        return exec_calls::seal(&unit, catalog, profile, witness);
    }
    // pcall/xpcall completions are exact local-function shapes. They have no
    // table and no two-parameter producer callee, so they are not owned by
    // the dynamic-call seals or the producer prefix gate. Dispatch is before
    // that gate because the gate refuses a local function it does not plan.
    if let Some(witness) = protected_call::derive(&unit) {
        return protected_call::seal(&unit, catalog, profile, witness);
    }
    // The `next`-driven generic-for sum is a five-statement chunk with no
    // `local function`, field or index step, so every structural gate above
    // and the `__pairs` iteration seal refuse it. It is dispatched before the
    // producer prefix gate, which admits only later calls to a two-parameter
    // local function and would otherwise refuse a generic-for statement it
    // cannot plan. This check is exact, so every source the producer gate owns
    // still reaches it unchanged.
    if let Some(witness) = next_table_sum::derive(&unit) {
        return next_table_sum::seal(&unit, catalog, profile, witness);
    }
    // A one-parameter local function that calls its own binding is refused by
    // the ordinary planner at `Stmt::LocalFunction`, and `plan_call_expr`
    // refuses the lexically bound callee. The producer prefix gate admits only
    // a later call to a two-parameter local function, so it does not own this
    // chunk and would leave it to that refusal. Dispatch the exact recursive
    // sum before that gate. The check is exact, so every source the producer
    // gate owns still reaches it unchanged.
    if let Some(witness) = recursive_sum::derive(&unit) {
        return recursive_sum::seal(&unit, catalog, profile, witness);
    }
    // A two-parameter local function that returns its own binding is also
    // refused by the ordinary planner at `Stmt::LocalFunction`. The
    // one-parameter sum above cannot own it: that seal requires exactly one
    // parameter. The producer prefix gate admits only a later local assignment
    // or while-body call of a two-parameter function, not this terminal
    // two-literal return. Dispatch the exact accumulator here, before that
    // gate. The check requires two parameters and the pinned tail, so it
    // cannot capture the one-parameter sum or any source the producer gate
    // owns.
    if let Some(witness) = recursive_accumulator::derive(&unit) {
        return recursive_accumulator::seal(&unit, catalog, profile, witness);
    }
    // A two-parameter local function whose body is exactly `return first +
    // second` and whose chunk ends with a two-literal call of that binding is
    // refused by the ordinary planner at `Stmt::LocalFunction`. The
    // one-parameter sum requires one parameter. The accumulator requires an
    // `if` and a recursive tail. The producer prefix gate admits only a later
    // local assignment or while-body call, not this terminal two-literal
    // return. Dispatch the exact sum here, before that gate. The check
    // requires two parameters, one add of those parameters, and a terminal
    // two-literal call, so it cannot capture either recursive seal or any
    // source the producer gate owns.
    if let Some(witness) = two_param_sum::derive(&unit) {
        return two_param_sum::seal(&unit, catalog, profile, witness);
    }
    // A chunk whose two arms each return a scalar is refused by the ordinary
    // planner at the then `return`. Neither recursive seal can own it, and the
    // two-parameter sum cannot either: all three require a local function, and
    // this check requires a local plus an if.
    // Those seals run first and keep their pins. Dispatch the exact terminal
    // branch here, before the ordinary statement planner. The check is exact,
    // so every source those seals or the producer gate own still reaches them
    // unchanged.
    if let Some(witness) = terminal_branch::derive(&unit) {
        return terminal_branch::seal(&unit, catalog, profile, witness);
    }
    if producer::has_producer_shape(&unit) {
        return producer::seal(&unit, catalog, profile);
    }
    if lexical_table_result::has_shape(&unit, profile) {
        return lexical_table_result::seal(&unit, catalog);
    }
    // `return observed[1]` makes the collect seal's `has_shape` true, and that
    // seal then refuses this chunk. The short-circuit witness is exact (five
    // statements, one increment, one literal gate), so the collect seal still
    // owns its own tails. Dispatch before that refusal.
    if let Some(witness) = short_circuit::derive(&unit, profile) {
        return short_circuit::seal(&unit, catalog, profile, witness);
    }
    if zero_arg_collect::has_shape(&unit) {
        return zero_arg_collect::seal(&unit, catalog, profile);
    }
    if pending_table_argument::has_shape(&unit) {
        return pending_table_argument::seal(&unit, catalog, profile);
    }
    if allocation_safepoint::has_shape(&unit) {
        // A source the seal cannot own keeps the completely original strict
        // path below: its plan, diagnostics and imports are unchanged.
        if let Some(planned) = allocation_safepoint::try_seal(&unit, catalog)? {
            return Ok(planned);
        }
    }
    if closure_capture_gc::has_shape(&unit) {
        return closure_capture_gc::seal(&unit, catalog, profile);
    }
    if let Some(witness) = mutable_number_upvalue::derive(&unit) {
        return mutable_number_upvalue::seal(&unit, catalog, profile, witness);
    }
    if dynamic_call::has_shape(&unit, profile) {
        return dynamic_call::seal(&unit, catalog, profile);
    }
    // A two-name numeric local is refused by the ordinary planner as
    // "local declaration width" before any later statement is planned. The
    // exact three-statement sum has no function, call, table, if or do, so
    // every seal above declines it. Dispatch it here, after those seals and
    // before the ordinary planner. A near-miss falls through and keeps the
    // width refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = two_name_local::derive(&unit) {
        return two_name_local::seal(&unit, catalog, profile, witness);
    }
    // A two-local numeric swap is refused by the ordinary planner as
    // "assignment width" before the values are planned. The exact
    // four-statement exchange has no function, call, table, if or do, so
    // every seal above declines it. Dispatch it here, after those seals and
    // before the ordinary planner. A near-miss falls through and keeps that
    // width refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = local_swap::derive(&unit) {
        return local_swap::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name + literal` is refused by the ordinary planner
    // as "non-call return value" over the whole add. The exact chunk is that
    // return plus the returned local's declaration and at most one other
    // numeric local. It has no function, call, table, if, do or assignment,
    // so every seal above declines it. The two-name local requires a
    // two-name declaration and the swap requires an assignment, so this
    // check cannot capture those chunks. A sum of two distinct numeric locals
    // falls through here and is owned by the later two-local-sum seal. Every
    // other near-miss falls through and keeps the original refusal. This check
    // is exact, so every source an earlier seal owns still reaches that seal
    // unchanged.
    if let Some(witness) = return_local_add::derive(&unit) {
        return return_local_add::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return left - right` of two numeric chunk locals is refused
    // by the ordinary planner as "non-call return value" over the whole
    // subtraction. The exact chunk is that return plus exactly two one-name
    // numeric local declarations. It has no function, call, table, if, do or
    // assignment, so every seal above declines it. The return-add seal
    // requires `+` against a literal, the two-name local requires a two-name
    // declaration, and the swap requires an assignment, so this check cannot
    // capture those chunks. It also cannot own the equality chunk: that seal
    // requires `==` and an if, and this check requires one subtraction of two
    // names and no other statement. A sum of two distinct numeric locals falls
    // through here and is owned by the later two-local-sum seal. Every other
    // near-miss falls through and keeps the original refusal. This check is
    // exact, so every source an earlier seal owns still reaches that seal
    // unchanged.
    if let Some(witness) = return_local_sub::derive(&unit) {
        return return_local_sub::seal(&unit, catalog, profile, witness);
    }
    // A terminal equality branch is refused by the ordinary planner at the
    // then `return`. The at-most-zero seal requires `<=` against `0` and
    // already ran, so it keeps that chunk and its pins. This check requires
    // `==` between the local and a canonical decimal integer, so it cannot
    // own the at-most-zero chunk. Every seal above declines a chunk with no
    // function, call, table or assignment. Dispatch it here, after those
    // seals and before the ordinary planner. A near-miss falls through and
    // keeps the original refusal, including `return in if/else arm`. This
    // check is exact, so every source an earlier seal owns still reaches
    // that seal unchanged.
    if let Some(witness) = terminal_equality::derive(&unit) {
        return terminal_equality::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than of two numeric chunk locals is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and one local, and already ran, so it keeps that chunk
    // and its pins. The equality seal requires `==` between one local and a
    // canonical decimal integer, and already ran, so it keeps that chunk and
    // its pins. This check requires three statements and `<` between those
    // two locals, so it cannot own either chunk. Neither earlier check can
    // own this one: both require two statements and a literal operand.
    // Dispatch it here, after those seals and before the ordinary planner.
    // A near-miss falls through and keeps the original refusal, including
    // `return in if/else arm`. This check is exact, so every source an
    // earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_less_than::derive(&unit) {
        return terminal_less_than::seal(&unit, catalog, profile, witness);
    }
    // A terminal not-equal of two numeric chunk locals is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and one local, and already ran, so it keeps that chunk
    // and its pins. The equality seal requires `==` between one local and a
    // canonical decimal integer, and already ran, so it keeps that chunk and
    // its pins. The less-than seal requires `<` between two locals, and
    // already ran, so it keeps that chunk and its pins. This check requires
    // three statements and `~=` between those two locals, so it cannot own
    // any of those chunks. None of the earlier checks can own this one: the
    // first two require two statements and a literal operand, and less-than
    // requires `<`. Dispatch it here, after those seals and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal, including `return in if/else arm` and `if condition does not
    // support the ~= operator`. This check is exact, so every source an
    // earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_not_equal::derive(&unit) {
        return terminal_not_equal::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than whose arms each return one of the two numeric
    // chunk locals is refused by the ordinary planner at the then `return`.
    // The at-most-zero seal requires `<=` against `0` and one local, and
    // already ran, so it keeps that chunk and its pins. The equality seal
    // requires `==` between one local and a canonical decimal integer, and
    // already ran, so it keeps that chunk and its pins. The less-than seal
    // requires literal arm values, and already ran, so it keeps that chunk
    // and its pins. The not-equal seal requires `~=` between those two
    // locals, and already ran, so it keeps that chunk and its pins. This
    // check requires three statements, `<` between those two locals, and a
    // return of one of those bindings in each arm, so it cannot own any of
    // those chunks. None of the earlier checks can own this one: the first
    // two require two statements and a literal operand, less-than requires
    // literal arms, and not-equal requires `~=`. The product seal requires
    // no `if`. Dispatch it here, after those seals and before the ordinary
    // planner. A near-miss falls through and keeps the original refusal,
    // including `return in if/else arm`. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_arms::derive(&unit) {
        return terminal_local_arms::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than of one numeric chunk local against a canonical
    // decimal integer is refused by the ordinary planner at the then
    // `return`. The at-most-zero seal requires `<=` against `0` and an else
    // local, and already ran. The equality seal requires `==` between one
    // local and a canonical decimal integer, and already ran. The less-than
    // seal requires `<` between two locals and literal arms, and already ran.
    // The not-equal seal requires `~=` between two locals, and already ran.
    // The local-arms seal requires `<` between two locals and a return of one
    // of those bindings in each arm, and already ran. This check requires two
    // statements, `<` between that one local and a canonical decimal integer,
    // and a literal return in each arm, so it cannot own any of those chunks.
    // None of the earlier checks can own this one: the first requires `<=`
    // against `0`, equality requires `==`, and the other three require three
    // statements and two locals. The product seal requires no `if`. Dispatch
    // it here, after those seals and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal, including `return in
    // if/else arm`. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = terminal_local_literal::derive(&unit) {
        return terminal_local_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than of one numeric chunk local against a canonical
    // decimal integer, with one arm returning that local and the other a
    // canonical integer, is refused by the ordinary planner at the then
    // `return`. The at-most-zero seal requires `<=` against `0` and an else
    // local, and already ran. The equality seal requires `==` and a literal
    // in each arm, and already ran. The less-than seal requires `<` between
    // two locals and literal arms, and already ran. The not-equal seal
    // requires `~=` between two locals, and already ran. The local-arms seal
    // requires `<` between two locals and a return of one of those bindings
    // in each arm, and already ran. The local-literal seal requires `<`
    // between one local and a canonical decimal integer and a literal return
    // in each arm, and already ran. This check requires two statements, `<`
    // between that one local and a canonical decimal integer, and exactly one
    // arm returning that binding with the other returning a canonical
    // integer, so it cannot own any of those chunks. None of the earlier
    // checks can own this one: the first requires `<=` against `0`, equality
    // requires `==` and literal arms, less-than, not-equal and local-arms
    // require three statements and two locals, and local-literal requires a
    // literal in each arm. The product seal requires no `if`. Dispatch it
    // here, after those seals and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal, including `return in
    // if/else arm`. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = terminal_mixed_arms::derive(&unit) {
        return terminal_mixed_arms::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return left * right` or `return left / right` of two numeric
    // chunk locals is refused by the ordinary planner as "non-call return
    // value" over the whole product. The exact chunk is that return plus
    // exactly two one-name numeric local declarations. It has no function,
    // call, table, if, do or assignment, so every seal above declines it.
    // The return-add seal requires `+` against a literal. The return-sub
    // seal requires `-` of two names. The equality, less-than and not-equal
    // seals require an `if` and their own operator. This check requires one
    // `*` or `/` of those two names, so it cannot own any of those chunks,
    // and none of them can own this one. Dispatch it here, after those seals
    // and before the ordinary planner. A sum of two distinct numeric locals
    // falls through here and is owned by the later two-local-sum seal. Every
    // other near-miss falls through and keeps the original refusal. This check
    // is exact, so every source an earlier seal owns still reaches that seal
    // unchanged.
    if let Some(witness) = return_local_product::derive(&unit) {
        return return_local_product::seal(&unit, catalog, profile, witness);
    }
    // A terminal equality of two numeric chunk locals is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and one local, and already ran. The equality seal
    // requires `==` between one local and a canonical decimal integer, and
    // already ran. The less-than seal requires `<` between two locals and
    // literal arms, and already ran. The not-equal seal requires `~=` between
    // two locals, and already ran. The local-arms seal requires `<` and a
    // return of one of those bindings in each arm, and already ran. The
    // local-literal seal requires `<` between one local and a canonical
    // decimal integer, and already ran. The mixed-arms seal requires `<` and
    // exactly one arm returning that binding, and already ran. The product
    // seal requires no `if` and one `*` or `/`, and already ran. This check
    // requires three statements, `==` between those two locals, and a
    // canonical integer in each arm, so it cannot own any of those chunks.
    // None of them can own this one: the first two require a literal operand,
    // less-than, local-arms, local-literal and mixed-arms require `<`,
    // not-equal requires `~=`, and the product seal requires no `if`.
    // Dispatch it here, after those seals and before the ordinary planner.
    // A near-miss falls through and keeps the original refusal, including
    // `return in if/else arm`. This check is exact, so every source an
    // earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_equality::derive(&unit) {
        return terminal_two_name_equality::seal(&unit, catalog, profile, witness);
    }
    // A terminal not-equal whose arms each return one of the two numeric
    // chunk locals is refused by the ordinary planner at the then `return`.
    // The at-most-zero seal requires `<=` against `0` and one local, and
    // already ran. The equality seal requires `==` between one local and a
    // canonical decimal integer, and already ran. The less-than seal requires
    // `<` and literal arms, and already ran. The not-equal seal requires `~=`
    // and literal arms, and already ran. The local-arms seal requires `<` and
    // a return of one of those bindings in each arm, and already ran. The
    // local-literal seal requires `<` between one local and a canonical
    // decimal integer and a literal in each arm, and already ran. The
    // mixed-arms seal requires `<` and exactly one arm returning that binding,
    // and already ran. The product seal requires no `if` and one `*` or `/`,
    // and already ran. The two-name equality seal requires `==` and a
    // canonical integer in each arm, and already ran. This check requires
    // three statements, `~=` between those two locals, and a return of one of
    // those bindings in each arm, so it cannot own any of those chunks. None
    // of them can own this one: the first two require a literal operand,
    // less-than, local-arms, local-literal and mixed-arms require `<`,
    // not-equal requires literal arms, two-name equality requires `==`, and
    // the product seal requires no `if`. Dispatch it here, after those
    // seals and before the ordinary planner. A near-miss falls through and
    // keeps the original refusal, including `return in if/else arm`. This
    // check is exact, so every source an earlier seal owns still reaches that
    // seal unchanged.
    if let Some(witness) = terminal_two_name_inequality::derive(&unit) {
        return terminal_two_name_inequality::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-or-equal of one numeric chunk local against a canonical
    // decimal integer, with a canonical integer in each arm, is refused by
    // the ordinary planner at the then `return`. The at-most-zero seal
    // requires `<=` against `0` and an else local, and already ran. The
    // equality seal requires `==` and already ran. The less-than seal
    // requires `<` between two locals and literal arms, and already ran. The
    // not-equal seal requires `~=` between two locals, and already ran. The
    // local-arms seal requires `<` and a return of one of those bindings in
    // each arm, and already ran. The local-literal seal requires `<` between
    // one local and a canonical decimal integer and a literal in each arm,
    // and already ran. The mixed-arms seal requires `<` and exactly one arm
    // returning that binding, and already ran. The two-name equality seal
    // requires `==` between two locals, and already ran. The two-name
    // inequality seal requires `~=` and a return of one of those bindings in
    // each arm, and already ran. This check requires two statements, `<=`
    // between that one local and a canonical decimal integer, and a canonical
    // integer in each arm, so it cannot own any of those chunks. None of them
    // can own this one: the first requires an else return of the local,
    // equality and two-name equality require `==`, less-than, local-arms,
    // local-literal and mixed-arms require `<`, and not-equal and two-name
    // inequality require `~=`. The product seal requires no `if`. Dispatch it
    // here, after those seals and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal, including `return in
    // if/else arm` and, for an empty then arm with no else, `if condition
    // does not support the <= operator`. This check is exact, so every source
    // an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_le_literal::derive(&unit) {
        return terminal_le_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal equality whose then arm returns the local and whose else arm
    // returns a canonical integer is refused by the ordinary planner at the
    // then `return`. The at-most-zero seal requires `<=` against `0` and an
    // else local, and already ran. The equality seal requires `==` and a
    // literal then arm, and already ran. The less-than seal requires `<`
    // between two locals and literal arms, and already ran. The not-equal
    // seal requires `~=` between two locals, and already ran. The local-arms
    // seal requires `<` and a return of one of those bindings in each arm,
    // and already ran. The local-literal seal requires `<` between one local
    // and a canonical decimal integer and a literal in each arm, and already
    // ran. The mixed-arms seal requires `<` and exactly one arm returning
    // that binding, and already ran. The product seal requires no `if`, and
    // already ran. The two-name equality seal requires `==` between two
    // locals and a canonical integer in each arm, and already ran. The
    // two-name inequality seal requires `~=` and a return of one of those
    // bindings in each arm, and already ran. The less-or-equal literal seal
    // requires `<=` and a canonical integer in each arm, and already ran.
    // This check requires two statements, `==` between that one local and a
    // canonical decimal integer, the then arm returning that binding and the
    // else arm returning a canonical integer, so it cannot own any of those
    // chunks. None of them can own this one: equality requires a literal
    // then, mixed-arms and the less-than family require `<`, the at-most-zero
    // and less-or-equal seals require `<=`, not-equal and two-name inequality
    // require `~=`, two-name equality requires two locals, and the product
    // seal requires no `if`. An empty then arm with no else and a trailing
    // return is three statements, so this check declines
    // `local n = 2` / `if n == 3 then end` / `return n` and the ordinary
    // planner keeps `if condition compares against a non-nil value`. Dispatch
    // it here, after those seals and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal, including `return in
    // if/else arm`. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = terminal_eq_name_then::derive(&unit) {
        return terminal_eq_name_then::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-or-equal of two numeric chunk locals, each arm returning
    // one of those bindings, is refused by the ordinary planner at the then
    // `return`. The at-most-zero seal requires `<=` against `0` and an else
    // local, and already ran. The equality seal requires `==` and a literal
    // then, and already ran. The less-than seal requires `<` and literal
    // arms, and already ran. The not-equal seal requires `~=` and literal
    // arms, and already ran. The local-arms seal requires `<` and a return of
    // one of those bindings in each arm, and already ran. The local-literal
    // seal requires `<` between one local and a canonical integer, and already
    // ran. The mixed-arms seal requires `<` and exactly one named arm, and
    // already ran. The product seal requires no `if`, and already ran. The
    // two-name equality seal requires `==` and a canonical integer in each
    // arm, and already ran. The two-name inequality seal requires `~=` and a
    // return of one of those bindings in each arm, and already ran. The
    // less-or-equal literal seal requires `<=` against one canonical integer
    // and a canonical integer in each arm, and already ran. The equality
    // name-then seal requires `==` and a named then, and already ran. This
    // check requires three statements, `<=` between those two locals, and a
    // return of one of those bindings in each arm, so it cannot own any of
    // those chunks. None of them can own this one: the first requires an else
    // return of the local against `0`, equality, eq-name-then and two-name
    // equality require `==`, less-than, local-arms, local-literal and
    // mixed-arms require `<`, not-equal and two-name inequality require `~=`,
    // and the less-or-equal literal seal requires one local and literal arms.
    // An empty then arm with no else and a trailing return is not this shape,
    // so this check declines `local n = 2` / `if n <= 3 then end` /
    // `return n` and the ordinary planner keeps `if condition does not
    // support the <= operator`. Dispatch it here, after those eleven terminal
    // seals and before the ordinary planner. A near-miss falls through and
    // keeps the original refusal, including `return in if/else arm`. This
    // check is exact, so every source an earlier seal owns still reaches that
    // seal unchanged.
    if let Some(witness) = terminal_two_name_le::derive(&unit) {
        return terminal_two_name_le::seal(&unit, catalog, profile, witness);
    }
    // A terminal not-equal of one numeric chunk local against a canonical
    // decimal integer, with a canonical integer in each arm, is refused by
    // the ordinary planner at the then `return`. The at-most-zero seal
    // requires `<=` against `0` and an else local, and already ran. The
    // equality seal requires `==` and a literal then, and already ran. The
    // less-than seal requires `<` between two locals and literal arms, and
    // already ran. The not-equal seal requires `~=` between two locals and
    // literal arms, and already ran. The local-arms seal requires `<` and a
    // return of one of those bindings in each arm, and already ran. The
    // local-literal seal requires `<` between one local and a canonical
    // decimal integer and a literal in each arm, and already ran. The
    // mixed-arms seal requires `<` and exactly one arm returning that
    // binding, and already ran. The product seal requires no `if`, and
    // already ran. The two-name equality seal requires `==` between two
    // locals, and already ran. The two-name inequality seal requires `~=`
    // and a return of one of those bindings in each arm, and already ran.
    // The less-or-equal literal seal requires `<=` and a canonical integer
    // in each arm, and already ran. The equality name-then seal requires
    // `==` and a named then, and already ran. The two-name less-or-equal
    // seal requires `<=` between two locals and a return of one of those
    // bindings in each arm, and already ran. This check requires two
    // statements, `~=` between that one local and a canonical decimal
    // integer, and a canonical integer in each arm, so it cannot own any of
    // those chunks. None of them can own this one: the at-most-zero seal
    // requires an else return of the local against `0`, equality,
    // eq-name-then and two-name equality require `==`, less-than, local-arms,
    // local-literal and mixed-arms require `<`, the less-or-equal seals
    // require `<=`, not-equal and two-name inequality require two locals, and
    // the product seal requires no `if`. An empty then arm with no else and a
    // trailing return is three statements and uses `==`, so this check
    // declines `local n = 2` / `if n == 3 then end` / `return n` and the
    // ordinary planner keeps `if condition compares against a non-nil value`.
    // Dispatch it here, after those twelve terminal seals and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal, including `return in if/else arm`. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_not_equal_literal::derive(&unit) {
        return terminal_not_equal_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-or-equal of two numeric chunk locals, each arm returning
    // a canonical integer, is refused by the ordinary planner at the then
    // `return`. The at-most-zero seal requires `<=` against `0` and an else
    // local, and already ran. The equality seal requires `==` and a literal
    // then, and already ran. The less-than seal requires `<` between two
    // locals and literal arms, and already ran. The not-equal seal requires
    // `~=` between two locals and literal arms, and already ran. The
    // local-arms seal requires `<` and a return of one of those bindings in
    // each arm, and already ran. The local-literal seal requires `<` between
    // one local and a canonical integer and a literal in each arm, and already
    // ran. The mixed-arms seal requires `<` and exactly one named arm, and
    // already ran. The product seal requires no `if`, and already ran. The
    // two-name equality seal requires `==` and a canonical integer in each
    // arm, and already ran. The two-name inequality seal requires `~=` and a
    // return of one of those bindings in each arm, and already ran. The
    // less-or-equal literal seal requires `<=` against one canonical integer
    // and a canonical integer in each arm, and already ran. The equality
    // name-then seal requires `==` and a named then, and already ran. The
    // two-name less-or-equal seal requires `<=` between two locals and a
    // return of one of those bindings in each arm, and already ran. The
    // not-equal literal seal requires `~=` against one canonical integer and a
    // canonical integer in each arm, and already ran. This check requires
    // three statements, `<=` between those two locals, and a canonical integer
    // in each arm, so it cannot own any of those chunks. None of them can own
    // this one: the at-most-zero seal requires an else return of the local
    // against `0`, equality, eq-name-then and two-name equality require `==`,
    // less-than, local-arms, local-literal and mixed-arms require `<`,
    // not-equal, two-name inequality and not-equal literal require `~=`, the
    // less-or-equal literal seal requires one local, and the two-name
    // less-or-equal seal requires named arms. An empty then arm with no else
    // and a trailing return is not this shape, so this check declines
    // `local n = 2` / `if n <= 3 then end` / `return n` and the ordinary
    // planner keeps `if condition does not support the <= operator`. Dispatch
    // it here, after those thirteen terminal seals and before the ordinary
    // planner. A near-miss falls through and keeps the original refusal,
    // including `return in if/else arm`. This check is exact, so every source
    // an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_le_literal::derive(&unit) {
        return terminal_two_name_le_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than of two numeric chunk locals, one arm returning one
    // of those bindings and the other a canonical integer, is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and an else local, and already ran. The equality seal
    // requires `==` and a literal then, and already ran. The less-than seal
    // requires `<` between two locals and literal arms, and already ran. The
    // not-equal seal requires `~=` between two locals and literal arms, and
    // already ran. The local-arms seal requires `<` and a return of one of
    // those bindings in each arm, and already ran. The local-literal seal
    // requires `<` between one local and a canonical integer and a literal in
    // each arm, and already ran. The mixed-arms seal requires `<` between one
    // local and a canonical integer and exactly one named arm, and already
    // ran. The product seal requires no `if`, and already ran. The two-name
    // equality seal requires `==` and a canonical integer in each arm, and
    // already ran. The two-name inequality seal requires `~=` and a return of
    // one of those bindings in each arm, and already ran. The less-or-equal
    // literal seal requires `<=` against one canonical integer and a canonical
    // integer in each arm, and already ran. The equality name-then seal
    // requires `==` and a named then, and already ran. The two-name
    // less-or-equal seal requires `<=` between two locals and a return of one
    // of those bindings in each arm, and already ran. The not-equal literal
    // seal requires `~=` against one canonical integer and a canonical integer
    // in each arm, and already ran. The two-name less-or-equal literal seal
    // requires `<=` between two locals and a canonical integer in each arm,
    // and already ran. This check requires three statements, `<` between those
    // two locals, and exactly one arm returning one of those bindings with the
    // other returning a canonical integer, so it cannot own any of those
    // chunks. None of them can own this one: the at-most-zero seal requires an
    // else return of the local against `0`, equality, eq-name-then and
    // two-name equality require `==`, less-than and the two-name less-or-equal
    // literal seal require literal arms, local-arms and two-name less-or-equal
    // require a name in each arm, local-literal and mixed-arms require one
    // local, not-equal, two-name inequality and not-equal literal require
    // `~=`, the less-or-equal seals require `<=`, and the product seal requires
    // no `if`. An empty then arm with no else and a trailing return is not
    // this shape, so this check declines `local n = 2` / `if n <= 3 then end`
    // / `return n` and the ordinary planner keeps `if condition does not
    // support the <= operator`. Dispatch it here, after those fourteen
    // terminal seals and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal, including `return in if/else
    // arm`. This check is exact, so every source an earlier seal owns still
    // reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_lt_mixed::derive(&unit) {
        return terminal_two_name_lt_mixed::seal(&unit, catalog, profile, witness);
    }
    // A terminal not-equal of two numeric chunk locals, one arm returning one
    // of those bindings and the other a canonical integer, is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and an else local, and already ran. The equality seal
    // requires `==` and a literal then, and already ran. The less-than seal
    // requires `<` between two locals and literal arms, and already ran. The
    // not-equal seal requires `~=` between two locals and literal arms, and
    // already ran. The local-arms seal requires `<` and a return of one of
    // those bindings in each arm, and already ran. The local-literal seal
    // requires `<` between one local and a canonical integer and a literal in
    // each arm, and already ran. The mixed-arms seal requires `<` between one
    // local and a canonical integer and exactly one named arm, and already
    // ran. The product seal requires no `if`, and already ran. The two-name
    // equality seal requires `==` and a canonical integer in each arm, and
    // already ran. The two-name inequality seal requires `~=` and a return of
    // one of those bindings in each arm, and already ran. The less-or-equal
    // literal seal requires `<=` against one canonical integer and a canonical
    // integer in each arm, and already ran. The equality name-then seal
    // requires `==` and a named then, and already ran. The two-name
    // less-or-equal seal requires `<=` between two locals and a return of one
    // of those bindings in each arm, and already ran. The not-equal literal
    // seal requires `~=` against one canonical integer and a canonical integer
    // in each arm, and already ran. The two-name less-or-equal literal seal
    // requires `<=` between two locals and a canonical integer in each arm,
    // and already ran. The two-name less-than mixed-arms seal requires `<`
    // between two locals and exactly one named arm, and already ran. This
    // check requires three statements, `~=` between those two locals, and
    // exactly one arm returning one of those bindings with the other returning
    // a canonical integer, so it cannot own any of those chunks. None of them
    // can own this one: the at-most-zero seal requires an else return of the
    // local against `0`, equality, eq-name-then and two-name equality require
    // `==`, less-than and the two-name less-or-equal literal seal require
    // literal arms, local-arms and two-name less-or-equal and two-name
    // inequality require a name in each arm, local-literal and mixed-arms
    // require one local, not-equal and not-equal literal require literal arms,
    // the less-or-equal seals require `<=`, the two-name less-than mixed-arms
    // seal requires `<`, and the product seal requires no `if`. An empty then
    // arm with no else and a trailing return is not this shape, so this check
    // declines `local n = 2` / `if n == 3 then end` / `return n` and the
    // ordinary planner keeps `if condition compares against a non-nil value`.
    // Dispatch it here, after those fifteen terminal seals and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal, including `return in if/else arm`. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_ne_mixed::derive(&unit) {
        return terminal_two_name_ne_mixed::seal(&unit, catalog, profile, witness);
    }
    // A terminal equality of two numeric chunk locals, one arm returning one
    // of those bindings and the other a canonical integer, is refused by the
    // ordinary planner at the then `return`. The at-most-zero seal requires
    // `<=` against `0` and an else local, and already ran. The equality seal
    // requires `==` and a literal then, and already ran. The less-than seal
    // requires `<` between two locals and literal arms, and already ran. The
    // not-equal seal requires `~=` between two locals and literal arms, and
    // already ran. The local-arms seal requires `<` and a return of one of
    // those bindings in each arm, and already ran. The local-literal seal
    // requires `<` between one local and a canonical integer and a literal in
    // each arm, and already ran. The mixed-arms seal requires `<` between one
    // local and a canonical integer and exactly one named arm, and already
    // ran. The product seal requires no `if`, and already ran. The two-name
    // equality seal requires `==` and a canonical integer in each arm, and
    // already ran. The two-name inequality seal requires `~=` and a return of
    // one of those bindings in each arm, and already ran. The less-or-equal
    // literal seal requires `<=` against one canonical integer and a canonical
    // integer in each arm, and already ran. The equality name-then seal
    // requires `==` and a named then of one local, and already ran. The
    // two-name less-or-equal seal requires `<=` between two locals and a
    // return of one of those bindings in each arm, and already ran. The
    // not-equal literal seal requires `~=` against one canonical integer and a
    // canonical integer in each arm, and already ran. The two-name
    // less-or-equal literal seal requires `<=` between two locals and a
    // canonical integer in each arm, and already ran. The two-name less-than
    // mixed-arms seal requires `<` between two locals and exactly one named
    // arm, and already ran. The two-name not-equal mixed-arms seal requires
    // `~=` between two locals and exactly one named arm, and already ran. This
    // check requires three statements, `==` between those two locals, and
    // exactly one arm returning one of those bindings with the other returning
    // a canonical integer, so it cannot own any of those chunks. None of them
    // can own this one: the at-most-zero seal requires an else return of the
    // local against `0`, equality requires one local and a literal then,
    // two-name equality requires literal arms, eq-name-then requires one local,
    // less-than and the two-name less-or-equal literal seal require literal
    // arms, local-arms, two-name less-or-equal and two-name inequality require
    // a name in each arm, local-literal and mixed-arms require one local,
    // not-equal, not-equal literal and two-name not-equal mixed-arms require
    // `~=`, the less-or-equal seals require `<=`, the two-name less-than
    // mixed-arms seal requires `<`, and the product seal requires no `if`. An
    // empty then arm with no else and a trailing return is not this shape, so
    // this check declines `local n = 2` / `if n == 3 then end` / `return n`
    // and the ordinary planner keeps `if condition compares against a non-nil
    // value`. Dispatch it here, after those sixteen terminal seals and before
    // the ordinary planner. A near-miss falls through and keeps the original
    // refusal, including `return in if/else arm`. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_eq_mixed::derive(&unit) {
        return terminal_two_name_eq_mixed::seal(&unit, catalog, profile, witness);
    }
    // A terminal equality of two numeric chunk locals whose arms each return
    // one of those bindings is refused by the ordinary planner at the then
    // `return`. The two-name equality seal requires a canonical integer in
    // each arm, and already ran. The equality name-then seal requires one
    // local and a literal else arm, and already ran. The two-name equality
    // mixed-arms seal requires exactly one named arm, and already ran. The
    // local-arms seal requires `<`. The two-name inequality seal requires
    // `~=`. This check requires three statements, `==` between those two
    // locals, and a return of one of those bindings in each arm, so it cannot
    // own any of those chunks. None of them can own this one: two-name
    // equality requires literal arms, eq-name-then requires one local,
    // two-name equality mixed-arms requires one literal arm, local-arms
    // requires `<`, and two-name inequality requires `~=`. A near-miss falls
    // through and keeps the original refusal, including `return in if/else
    // arm`. This check is exact, so every source an earlier seal owns still
    // reaches that seal unchanged. The frozen `if n < 1` arm that returns `n`
    // is not this shape.
    if let Some(witness) = terminal_two_name_eq_arms::derive(&unit) {
        return terminal_two_name_eq_arms::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-or-equal of two numeric chunk locals, one arm returning
    // one of those bindings and the other a canonical integer, is refused by
    // the ordinary planner at the then `return`. The at-most-zero seal
    // requires `<=` against `0` and an else local, and already ran. The
    // equality seal requires `==` and a literal then, and already ran. The
    // less-than seal requires `<` between two locals and literal arms, and
    // already ran. The not-equal seal requires `~=` between two locals and
    // literal arms, and already ran. The local-arms seal requires `<` and a
    // return of one of those bindings in each arm, and already ran. The
    // local-literal seal requires `<` between one local and a canonical
    // integer and a literal in each arm, and already ran. The mixed-arms seal
    // requires `<` between one local and a canonical integer and exactly one
    // named arm, and already ran. The product seal requires no `if`, and
    // already ran. The two-name equality seal requires `==` and a canonical
    // integer in each arm, and already ran. The two-name inequality seal
    // requires `~=` and a return of one of those bindings in each arm, and
    // already ran. The less-or-equal literal seal requires `<=` against one
    // canonical integer and a canonical integer in each arm, and already ran.
    // The equality name-then seal requires `==` and a named then of one local,
    // and already ran. The two-name less-or-equal seal requires `<=` between
    // two locals and a return of one of those bindings in each arm, and
    // already ran. The not-equal literal seal requires `~=` against one
    // canonical integer and a canonical integer in each arm, and already ran.
    // The two-name less-or-equal literal seal requires `<=` between two locals
    // and a canonical integer in each arm, and already ran. The two-name
    // less-than mixed-arms seal requires `<` between two locals and exactly
    // one named arm, and already ran. The two-name not-equal mixed-arms seal
    // requires `~=` between two locals and exactly one named arm, and already
    // ran. The two-name equality mixed-arms seal requires `==` between two
    // locals and exactly one named arm, and already ran. This check requires
    // three statements, `<=` between those two locals, and exactly one arm
    // returning one of those bindings with the other returning a canonical
    // integer, so it cannot own any of those chunks. None of them can own
    // this one: the at-most-zero seal requires an else return of the local
    // against `0`, equality requires one local and a literal then, two-name
    // equality and the two-name less-or-equal literal seal require literal
    // arms, eq-name-then requires one local, less-than requires literal arms,
    // local-arms, two-name less-or-equal and two-name inequality require a
    // name in each arm, local-literal and mixed-arms require one local,
    // not-equal, not-equal literal and two-name not-equal mixed-arms require
    // `~=`, the less-or-equal literal seal requires one local, the two-name
    // less-than mixed-arms seal requires `<`, the two-name equality mixed-arms
    // seal requires `==`, and the product seal requires no `if`. An empty then
    // arm with no else and a trailing return is not this shape, so this check
    // declines `local n = 2` / `if n <= 3 then end` / `return n` and the
    // ordinary planner keeps `if condition does not support the <= operator`.
    // Dispatch it here, after those seventeen terminal seals and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal, including `return in if/else arm`. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_name_le_mixed::derive(&unit) {
        return terminal_two_name_le_mixed::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-or-equal of one numeric chunk local and a canonical
    // integer, whose then arm returns that local and whose else arm returns a
    // canonical integer, is refused by the ordinary planner at the then
    // `return`. The at-most-zero seal requires `<=` against `0` and an else
    // return of the local, and already ran. The equality seal requires `==`
    // and a literal then, and already ran. The less-than seal requires `<`
    // between two locals and literal arms, and already ran. The not-equal
    // seal requires `~=` between two locals and literal arms, and already
    // ran. The local-arms seal requires `<` and a return of one of those
    // bindings in each arm, and already ran. The local-literal seal requires
    // `<` between one local and a canonical integer and a literal in each
    // arm, and already ran. The mixed-arms seal requires `<` between one
    // local and a canonical integer and exactly one named arm, and already
    // ran. The product seal requires no `if`, and already ran. The two-name
    // equality seal requires `==` and a canonical integer in each arm, and
    // already ran. The two-name inequality seal requires `~=` and a return of
    // one of those bindings in each arm, and already ran. The less-or-equal
    // literal seal requires `<=` against one canonical integer and a canonical
    // integer in each arm, and already ran. The equality name-then seal
    // requires `==` and a named then of one local, and already ran. The
    // two-name less-or-equal seal requires `<=` between two locals and a
    // return of one of those bindings in each arm, and already ran. The
    // not-equal literal seal requires `~=` against one canonical integer and
    // a canonical integer in each arm, and already ran. The two-name
    // less-or-equal literal seal requires `<=` between two locals and a
    // canonical integer in each arm, and already ran. The two-name less-than
    // mixed-arms seal requires `<` between two locals and exactly one named
    // arm, and already ran. The two-name not-equal mixed-arms seal requires
    // `~=` between two locals and exactly one named arm, and already ran. The
    // two-name equality mixed-arms seal requires `==` between two locals and
    // exactly one named arm, and already ran. The two-name less-or-equal
    // mixed-arms seal requires `<=` between two locals and exactly one named
    // arm, and already ran. This check requires two statements, `<=` between
    // one local and a canonical integer, a then return of that local and an
    // else return of a canonical integer, so it cannot own any of those
    // chunks. None of them can own this one: the at-most-zero seal requires
    // an else return of the local against `0`, the less-or-equal literal seal
    // requires a literal then, equality and eq-name-then and the two-name
    // equality seals require `==`, less-than, local-arms, local-literal,
    // mixed-arms and the two-name less-than mixed-arms seal require `<`,
    // not-equal, not-equal literal and the two-name not-equal mixed-arms seal
    // require `~=`, and the two-local seals require two locals. The product
    // seal requires no `if`. An empty then arm with no else and a trailing
    // return is not this shape, so this check declines `local n = 2` /
    // `if n <= 3 then end` / `return n` and the ordinary planner keeps `if
    // condition does not support the <= operator`. Dispatch it here, after
    // those eighteen terminal seals and before the ordinary planner. A
    // near-miss falls through and keeps the original refusal, including
    // `return in if/else arm`. This check is exact, so every source an earlier
    // seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_le_name_then::derive(&unit) {
        return terminal_le_name_then::seal(&unit, catalog, profile, witness);
    }
    // A terminal not-equal of one numeric chunk local against a canonical
    // decimal integer, whose then arm returns that local and whose else arm
    // returns a canonical integer, is refused by the ordinary planner at the
    // then `return`. The at-most-zero seal requires `<=` against `0` and an
    // else return of the local, and already ran. The equality seal requires
    // `==` and a literal then, and already ran. The less-than seal requires
    // `<` between two locals and literal arms, and already ran. The not-equal
    // seal requires `~=` between two locals and literal arms, and already
    // ran. The local-arms seal requires `<` and a return of one of those
    // bindings in each arm, and already ran. The local-literal seal requires
    // `<` between one local and a canonical integer and a literal in each
    // arm, and already ran. The mixed-arms seal requires `<` between one
    // local and a canonical integer and exactly one named arm, and already
    // ran. The product seal requires no `if`, and already ran. The two-name
    // equality seal requires `==` and a canonical integer in each arm, and
    // already ran. The two-name inequality seal requires `~=` and a return of
    // one of those bindings in each arm, and already ran. The less-or-equal
    // literal seal requires `<=` and a canonical integer in each arm, and
    // already ran. The equality name-then seal requires `==` and a named then
    // of one local, and already ran. The two-name less-or-equal seal requires
    // `<=` between two locals and a return of one of those bindings in each
    // arm, and already ran. The not-equal literal seal requires `~=` against
    // one canonical integer and a canonical integer in each arm, and already
    // ran. The two-name less-or-equal literal seal requires `<=` between two
    // locals and a canonical integer in each arm, and already ran. The
    // two-name less-than mixed-arms seal requires `<` between two locals and
    // exactly one named arm, and already ran. The two-name not-equal
    // mixed-arms seal requires `~=` between two locals and exactly one named
    // arm, and already ran. The two-name equality mixed-arms seal requires
    // `==` between two locals and exactly one named arm, and already ran. The
    // two-name less-or-equal mixed-arms seal requires `<=` between two locals
    // and exactly one named arm, and already ran. The less-or-equal name-then
    // seal requires `<=` and a named then of one local, and already ran. This
    // check requires two statements, `~=` between one local and a canonical
    // integer, a then return of that local and an else return of a canonical
    // integer, so it cannot own any of those chunks. None of them can own
    // this one: the at-most-zero seal requires an else return of the local
    // against `0`, the not-equal literal seal requires a literal then,
    // equality and eq-name-then and the two-name equality seals require `==`,
    // less-than, local-arms, local-literal, mixed-arms and the two-name
    // less-than mixed-arms seal require `<`, the less-or-equal seals require
    // `<=`, and the two-local not-equal seals require two locals. The product
    // seal requires no `if`. An empty then arm with no else and a trailing
    // return is not this shape, so this check declines `local n = 2` /
    // `if n == 3 then end` / `return n` and the ordinary planner keeps `if
    // condition compares against a non-nil value`. Dispatch it here, after
    // those nineteen terminal seals and before the ordinary planner. A
    // near-miss falls through and keeps the original refusal, including
    // `return in if/else arm`. This check is exact, so every source an earlier
    // seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_ne_name_then::derive(&unit) {
        return terminal_ne_name_then::seal(&unit, catalog, profile, witness);
    }
    // A terminal less-than of one numeric chunk local against a canonical
    // decimal integer, whose sole arm returns a canonical integer and which
    // has no else, is refused by the ordinary planner at the then `return`
    // (`return inside if`). The at-most-zero seal requires `<=` against `0`
    // and an else return of the local, and already ran. The equality seal
    // requires `==` and an else, and already ran. The less-than seal requires
    // `<` between two locals and an else, and already ran. The not-equal seal
    // requires `~=` between two locals and an else, and already ran. The
    // local-arms seal requires `<` and a named return in each arm, and already
    // ran. The local-literal seal requires `<` and a canonical integer in each
    // arm, and already ran. The mixed-arms seal requires `<` and exactly one
    // named arm, and already ran. The product seal requires no `if`, and
    // already ran. The two-name equality seal requires `==` and two locals,
    // and already ran. The two-name inequality seal requires `~=` and two
    // locals, and already ran. The less-or-equal literal seal requires `<=`
    // and an else, and already ran. The equality name-then seal requires `==`
    // and an else, and already ran. The two-name less-or-equal seal requires
    // `<=` between two locals, and already ran. The not-equal literal seal
    // requires `~=` and an else, and already ran. The two-name less-or-equal
    // literal seal requires `<=` between two locals, and already ran. The
    // two-name less-than mixed-arms seal requires `<` between two locals, and
    // already ran. The two-name not-equal mixed-arms seal requires `~=`
    // between two locals, and already ran. The two-name equality mixed-arms
    // seal requires `==` between two locals, and already ran. The two-name
    // less-or-equal mixed-arms seal requires `<=` between two locals, and
    // already ran. The less-or-equal name-then seal requires `<=` and an else,
    // and already ran. The not-equal name-then seal requires `~=` and an else,
    // and already ran. This check requires two statements, no else, `<`
    // between one local and a canonical integer, and a then return of a
    // canonical integer, so it cannot own any of those chunks. None of them
    // can own this one: every earlier terminal seal requires an else, and the
    // two-local seals also require two locals. The product seal requires no
    // `if`. An empty then arm with no else and a trailing return is not this
    // shape, so this check declines `local n = 2` / `if n == 3 then end` /
    // `return n` and `local n = 2` / `if n <= 3 then end` / `return n`, and
    // the ordinary planner keeps `if condition compares against a non-nil
    // value` and `if condition does not support the <= operator`. Dispatch it
    // here, after those twenty terminal seals and before the ordinary planner.
    // A near-miss falls through and keeps the original refusal, including
    // `return inside if`. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = terminal_guard_return::derive(&unit) {
        return terminal_guard_return::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return left + right` of two numeric chunk locals is refused
    // by the ordinary planner as "non-call return value" over the whole add.
    // The exact chunk is that return plus exactly two one-name numeric local
    // declarations. It has no function, call, table, if, do or assignment, so
    // every seal above declines it. The return-add seal requires `+` against
    // a literal. The return-sub seal requires `-` of two names. The
    // return-product seal requires `*` or `/` of two names. Every one of the
    // twenty-one terminal seals requires an `if`. This check requires one `+`
    // of those two names and no other statement, so it cannot own any of those
    // chunks, and none of them can own this one. A statement after an `if` is
    // not this shape, so the empty-then trailing-return pins stay with the
    // ordinary planner. Dispatch it here, after those twenty-one terminal
    // seals and before the ordinary planner. A near-miss falls through and
    // keeps the original refusal. This check is exact, so every source an
    // earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_two_local_sum::derive(&unit) {
        return return_two_local_sum::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name - literal` or `return literal - name` is refused
    // by the ordinary planner as "non-call return value" over the whole
    // subtraction. The exact chunk is that return plus exactly one one-name
    // numeric local declared from a canonical decimal integer. It has no
    // function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+`. The return-sub seal
    // requires `-` of two names and two declarations. The return-product seal
    // requires `*` or `/` of two names. The two-local-sum seal requires `+`
    // of two names. A comparison branch requires an `if`. This check requires
    // one `-` of that one name and one canonical integer, and no other
    // statement, so it cannot own any of those chunks, and none of them can
    // own this one. A statement after an `if` is not this shape, so the
    // empty-then trailing-return pins stay with the ordinary planner.
    // Dispatch it here, after those terminal and return seals and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = return_local_minus_literal::derive(&unit) {
        return return_local_minus_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x * literal` or `x = literal * x`, then `return x`, is
    // refused by the ordinary planner as "binary chain operator is not
    // addition or subtraction" over the multiply. The exact chunk is that
    // assignment plus the assigned local's declaration and a return of that
    // binding. It has no function, call, table, if or do, so every seal above
    // declines it. The return-add seal requires `+` in a return and no
    // assignment. The return-sub and local-minus-literal seals require `-`.
    // The return-product seal requires `*` or `/` of two names in a return.
    // The two-local-sum seal requires `+` of two names.
    // The swap requires four statements. This check requires one assignment of
    // one `*` of one name and one integer, then a return of that name, so it
    // cannot own any of those chunks, and none of them can own this one. A
    // statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after those seals and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_mul_assign::derive(&unit) {
        return terminal_local_mul_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name * literal` or `return literal * name` is refused
    // by the ordinary planner as "non-call return value" over the whole
    // product. The exact chunk is that return plus exactly one one-name
    // numeric local declared from a canonical decimal integer. It has no
    // function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+`. The return-sub seal
    // requires `-` of two names. The return-product seal requires `*` or `/`
    // of two names. The two-local-sum seal requires `+` of two names. The
    // local-minus-literal seal requires `-`. The mul-assign seal requires an
    // assignment of `*` and a return of the name. Every terminal comparison
    // seal requires an `if`. This check requires one `*` of that one name and one canonical
    // integer, and no other statement, so it cannot own any of those chunks,
    // and none of them can own this one. A statement after an `if` is not this
    // shape, so the empty-then trailing-return pins stay with the ordinary
    // planner. Dispatch it here, after the seals above and before the ordinary
    // planner. A near-miss falls through and
    // keeps the original refusal. This check is exact, so every source an
    // earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_local_times_literal::derive(&unit) {
        return return_local_times_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name / literal` or `return literal / name` is refused
    // by the ordinary planner as "non-call return value" over the whole
    // quotient. The exact chunk is that return plus exactly one one-name
    // numeric local declared from a canonical decimal integer. It has no
    // function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+`. The return-sub seal
    // requires `-` of two names. The return-product seal requires `*` or `/`
    // of two names. The two-local-sum seal requires `+` of two names. The
    // local-minus-literal seal requires `-`. The mul-assign seal requires an
    // assignment of `*` and a return of the name. The local-times-literal seal
    // requires `*`. A comparison branch requires an `if`. This check requires
    // one `/` of that one name and one canonical integer, and no other
    // statement, so it cannot own any of those chunks, and none of them can
    // own this one. Division is not commutative: the witness records which
    // source side the literal is on, and the emitter loads that order. A
    // statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above and before the ordinary planner. A near-miss falls
    // through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = return_local_div_literal::derive(&unit) {
        return return_local_div_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name % literal` or `return literal % name` is refused
    // by the ordinary planner as "non-call return value" over the whole
    // remainder. The exact chunk is that return plus exactly one one-name
    // numeric local declared from a canonical decimal integer. It has no
    // function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+`. The return-sub seal
    // requires `-` of two names. The return-product seal requires `*` or `/`
    // of two names. The two-local-sum seal requires `+` of two names. The
    // local-minus-literal seal requires `-`. The mul-assign seal requires an
    // assignment of `*` and a return of the name. The local-times-literal seal
    // requires `*`. The local-div-literal seal requires `/`. Every one of the
    // twenty-one terminal comparison seals requires an `if`. This check
    // requires one `%` of that one name and one canonical integer, and no
    // other statement, so it cannot own any of those chunks, and none of them
    // can own this one. The twenty-one terminal seals through the guard-return
    // seal, plus the two-local-sum, local-minus-literal, mul-assign,
    // local-times-literal and local-div-literal seals, are the twenty-six
    // existing terminal and return seals. The earlier return-add, return-sub
    // and return-product seals are also above and decline this chunk by
    // operator. Modulo is not commutative: the witness records which source
    // side the literal is on, and the emitter loads that order. A statement
    // after an `if` is not this shape, so the empty-then trailing-return pins
    // stay with the ordinary planner. Dispatch it here, after those
    // twenty-six seals and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_local_mod_literal::derive(&unit) {
        return return_local_mod_literal::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name + name` of one numeric chunk local added to
    // itself is refused by the ordinary planner as "non-call return value"
    // over the whole add. The exact chunk is that return plus exactly one
    // one-name numeric local declared from a canonical decimal integer. It
    // has no function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+` against a literal. The
    // return-sub seal requires `-` of two names. The return-product seal
    // requires `*` or `/` of two names. The two-local-sum seal requires `+`
    // of two distinct names and three statements. The local-minus-literal,
    // local-times-literal, local-div-literal and local-mod-literal seals
    // require their operator and a literal operand. The mul-assign seal
    // requires an assignment. Every one of the twenty-one terminal comparison
    // seals requires an `if`. The twenty-one terminal seals through the
    // guard-return seal, plus the two-local-sum, local-minus-literal,
    // mul-assign, local-times-literal and local-div-literal seals, are the
    // twenty-six terminal and return seals named above the modulo seal. The
    // modulo seal is the last of those return seals and already ran. This
    // check requires one `+` of one name with itself, and no other statement,
    // so it cannot own any of those chunks, and none of them can own this
    // one. A statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after those twenty-six seals and the modulo seal, and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = return_local_self_sum::derive(&unit) {
        return return_local_self_sum::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name - name` of one numeric chunk local subtracted
    // from itself is refused by the ordinary planner as "non-call return
    // value" over the whole subtraction. The exact chunk is that return plus
    // exactly one one-name numeric local declared from a canonical decimal
    // integer. It has no function, call, table, if, do or assignment, so every
    // seal above declines it. The return-add seal requires `+` against a
    // literal. The return-sub seal requires `-` of two distinct names and
    // three statements. The return-product seal requires `*` or `/` of two
    // names. The two-local-sum seal requires `+` of two distinct names. The
    // local-minus-literal, local-times-literal, local-div-literal and
    // local-mod-literal seals require their operator and a literal operand.
    // The mul-assign seal requires an assignment. The self-sum seal requires
    // `+` of one name with itself. Every one of the twenty-one terminal
    // comparison seals requires an `if`. The twenty-one terminal seals through
    // the guard-return seal, plus the two-local-sum, local-minus-literal,
    // mul-assign, local-times-literal, local-div-literal and local-mod-literal
    // seals, are the twenty-seven existing terminal and return seals named
    // before the self-sum seal. The self-sum seal is the last of the return
    // seals and already ran. This check requires one `-` of one name with
    // itself, and no other statement, so it cannot own any of those chunks,
    // and none of them can own this one. A statement after an `if` is not this
    // shape, so the empty-then trailing-return pins stay with the ordinary
    // planner. Dispatch it here, after those twenty-seven seals and the
    // self-sum seal, and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_local_self_diff::derive(&unit) {
        return return_local_self_diff::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name * name` of one numeric chunk local multiplied by
    // itself is refused by the ordinary planner as "non-call return value"
    // over the whole product. The exact chunk is that return plus exactly one
    // one-name numeric local declared from a canonical decimal integer. It has
    // no function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+` against a literal. The
    // return-sub seal requires `-` of two distinct names and three statements.
    // The return-product seal requires `*` or `/` of two distinct names and
    // three statements. The two-local-sum seal requires `+` of two distinct
    // names. The local-minus-literal, local-times-literal, local-div-literal
    // and local-mod-literal seals require their operator and a literal
    // operand. The mul-assign seal requires an assignment. The self-sum seal
    // requires `+` of one name with itself. The self-diff seal requires `-` of
    // one name with itself. A comparison branch requires an `if`.
    // The earlier terminal and return seals already ran. This check requires
    // one `*` of one name with itself, and no other statement, so it cannot
    // own any of those chunks, and none of them can own this one. A statement
    // after an `if` is not this shape, so the empty-then trailing-return pins
    // stay with the ordinary planner. Dispatch it here, after the seals above
    // and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_local_self_product::derive(&unit) {
        return return_local_self_product::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name / name` of one numeric chunk local divided by
    // itself is refused by the ordinary planner as "non-call return value"
    // over the whole quotient. The exact chunk is that return plus exactly
    // one one-name numeric local declared from a canonical decimal integer.
    // It has no function, call, table, if, do or assignment, so every seal
    // above declines it. The return-add seal requires `+` against a literal.
    // The return-sub seal requires `-` of two distinct names and three
    // statements. The return-product seal requires `*` or `/` of two distinct
    // names and three statements. The two-local-sum seal requires `+` of two
    // distinct names. The local-minus-literal, local-times-literal,
    // local-div-literal and local-mod-literal seals require their operator
    // and a literal operand. The mul-assign seal requires an assignment. The
    // self-sum seal requires `+` of one name with itself. The self-diff seal
    // requires `-` of one name with itself. The self-product seal requires
    // `*` of one name with itself. A comparison branch requires an
    // `if`. The earlier terminal and return seals already ran. This check
    // requires one `/` of one name with itself, and no other statement, so it
    // cannot own any of those chunks, and none of them can own this one.
    // Division is not folded: the emitter loads the slot twice and divides
    // the first load by the second into a fresh return slot. `0 / 0` is NaN,
    // not 1. A statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_local_self_quotient::derive(&unit) {
        return return_local_self_quotient::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return name % name` of one numeric chunk local modulo itself
    // is refused by the ordinary planner as "non-call return value" over the
    // whole remainder. The exact chunk is that return plus exactly one
    // one-name numeric local declared from a canonical decimal integer. It has
    // no function, call, table, if, do or assignment, so every seal above
    // declines it. The return-add seal requires `+` against a literal. The
    // return-sub seal requires `-` of two distinct names and three statements.
    // The return-product seal requires `*` or `/` of two distinct names and
    // three statements. The two-local-sum seal requires `+` of two distinct
    // names. The local-minus-literal, local-times-literal, local-div-literal
    // and local-mod-literal seals require their operator and a literal
    // operand. The mul-assign seal requires an assignment. The self-sum seal
    // requires `+` of one name with itself. The self-diff seal requires `-` of
    // one name with itself. The self-product seal requires `*` of one name
    // with itself. The self-quotient seal requires `/` of one name with
    // itself. A comparison branch requires an `if`. This check
    // requires one `%` of one name with itself, and no other statement, so it
    // cannot own any of those chunks, and none of them can own this one. A
    // remainder of two distinct locals is not this shape. The three-statement
    // form is owned by the two-local modulo seal below. A remainder with
    // another statement stays an ordinary refusal. Modulo is not folded: the
    // emitter loads the slot twice and applies modulo of the first load by the
    // second into a fresh return slot. Nonzero values all give 0; `0 % 0` is
    // NaN, not 0. A statement after an `if` is not this shape, so the
    // empty-then trailing-return pins stay with the ordinary planner. Dispatch
    // it here, after the seals above, including the self-quotient seal, and
    // before the ordinary planner. A near-miss falls through and keeps the
    // original refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = return_local_self_remainder::derive(&unit) {
        return return_local_self_remainder::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x * x`, then `return x`, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the multiply. The exact chunk is that assignment plus the assigned
    // local's declaration and a return of that binding. It has no function,
    // call, table, if or do, so every seal above declines it. The mul-assign
    // seal requires one `*` of one name and one integer. The self-product
    // seal requires `*` of one name with itself in a return and no
    // assignment. The self-remainder seal requires `%` of one name with
    // itself in a return. A comparison branch requires an `if`.
    // This check requires one assignment of one `*` of one name with itself,
    // then a return of that name, so it cannot own any of those chunks, and
    // none of them can own this one. A product of the local with an integer
    // literal stays with the mul-assign seal. A statement after an `if` is
    // not this shape, so the empty-then trailing-return pins stay with the
    // ordinary planner. Dispatch it here, after the seals above, including
    // the self-remainder seal, and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_self_mul_assign::derive(&unit) {
        return terminal_local_self_mul_assign::seal(&unit, catalog, profile, witness);
    }
    // One sealed terminal return of a parenthesised numeric chunk local:
    // exactly two statements, one non-const numeric local declared from a
    // canonical decimal integer, and a last return of exactly one value that
    // is an `Expr::Paren` of that name. The parentheses are that `Paren` node,
    // not a call and not the name. A bare `return name` is an `Expr::Name`, so
    // it stays the ordinary bare-name return. `return -name` is a unary minus
    // of that name; the negated-local seal below owns the two-statement form,
    // and this check cannot own it because it requires a `Paren`, not a
    // `Unary`. A parenthesised sum, difference or product is a `Paren` of a
    // chain; the self-sum, self-diff and self-product seals require an
    // unparenthesised chain, so they decline those chunks and this check
    // cannot own theirs. An assignment belongs to an assign seal. A comparison
    // branch requires an `if`. None of those checks can own
    // this chunk, and this check cannot own theirs: it requires one `Paren` of
    // one name, a use count of one, and no other statement. A statement after
    // an `if` is not this shape, so the empty-then trailing-return pins stay
    // with the ordinary planner. Dispatch it here, after the seals above and
    // before the ordinary planner. A near-miss falls through and keeps the
    // original refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = return_parenthesised_self::derive(&unit) {
        return return_parenthesised_self::seal(&unit, catalog, profile, witness);
    }
    // One sealed terminal return of a negated numeric chunk local: exactly two
    // statements, one non-const numeric local declared from a non-zero
    // canonical decimal integer, and a last return of exactly one unary minus
    // of that name. The sealed strict emitter has no negate path, so it
    // subtracts one load of that slot from `0.0`. Zero is excluded: `0 - 0`
    // is `+0.0`,
    // which is not Lua's unary minus of zero, so a zero initialiser falls
    // through and the sign of zero is not misreported. A bare `return name` is
    // an `Expr::Name`, so it stays the ordinary bare-name return. `return
    // (name)` is a `Paren` of a name, so it stays the parenthesised return
    // above. `return -1` is a unary minus of a literal, so it stays the
    // ordinary literal refusal. A sum, difference or product is a chain; the
    // self-sum, self-diff and self-product seals require an unparenthesised
    // chain, so they decline a unary minus and this check cannot own theirs.
    // An assignment belongs to an assign seal. Every terminal comparison seal
    // requires an `if`. None of those checks can own this chunk, and this
    // check cannot own theirs: it requires one unary minus of one name, a use
    // count of one, a non-zero canonical integer, and no other statement. A
    // statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_negated_local::derive(&unit) {
        return return_negated_local::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x / x`, then `return x`, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the quotient. The exact chunk is that assignment plus the assigned
    // local's declaration and a return of that binding. It has no function,
    // call, table, if or do, so every seal above declines it. The mul-assign
    // seal requires one `*` of one name and one integer. The self-mul-assign
    // seal requires one assignment of one `*` of one name with itself. The
    // self-quotient seal requires `/` of one name with itself in a return and
    // no assignment. The parenthesised-return seal requires a `Paren` of a
    // name and no assignment. The negated-local seal requires a unary minus
    // of a name and no assignment. A comparison branch requires an
    // `if`. This check requires one assignment of one `/` of one name with
    // itself, then a return of that name, so it cannot own any of those
    // chunks, and none of them can own this one. Division is not folded: the
    // emitter loads the slot twice, divides the first load by the second, and
    // stores the quotient back into that same slot. `0 / 0` is NaN, not 1. A
    // product of the local with itself stays with the self-mul-assign seal. A
    // product of the local with an integer literal stays with the mul-assign
    // seal. A `return name / name` stays with the self-quotient seal. A
    // statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above, including the self-mul-assign seal, and before
    // the ordinary planner. A near-miss falls through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = terminal_local_self_div_assign::derive(&unit) {
        return terminal_local_self_div_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x % x`, then `return x`, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the remainder. The exact chunk is that assignment plus the assigned
    // local's declaration and a return of that binding. It has no function,
    // call, table, if or do, so every seal above declines it. The mul-assign
    // seal requires one `*` of one name and one integer. The self-mul-assign
    // seal requires one assignment of one `*` of one name with itself. The
    // self-div-assign seal requires one assignment of one `/` of one name
    // with itself. The self-remainder seal requires `%` of one name with
    // itself in a return and no assignment. The parenthesised-return seal
    // requires a `Paren` of a name and no assignment. The negated-local seal
    // requires a unary minus of a name and no assignment. Every terminal
    // comparison seal requires an `if`. This check requires one assignment of
    // one `%` of one name with itself, then a return of that name, so it
    // cannot own any of those chunks, and none of them can own this one.
    // Modulo is not folded: the emitter loads the slot twice, applies modulo
    // of the first load over the second, and stores the remainder back into
    // that same slot. `0 % 0` is NaN, not 0. A product of the local with
    // itself stays with the self-mul-assign seal. A quotient of the local
    // with itself stays with the self-div-assign seal. A product of the local
    // with an integer literal stays with the mul-assign seal. A `return name
    // % name` stays with the self-remainder seal. A statement after an `if`
    // is not this shape, so the empty-then trailing-return pins stay with the
    // ordinary planner. Dispatch it here, after the seals above, including
    // the self-div-assign seal, and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_self_rem_assign::derive(&unit) {
        return terminal_local_self_rem_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x % literal`, then `return x`, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the remainder. The exact chunk is that assignment plus the assigned
    // local's declaration and a return of that binding. It has no function,
    // call, table, if or do, so every seal above declines it. The mul-assign
    // seal requires one `*` of one name and one integer. The self-rem-assign
    // seal requires one assignment of one `%` of one name with itself. The
    // local-mod-literal seal requires `%` of one name and one integer in a
    // return and no assignment. A comparison branch requires an
    // `if`. This check requires one assignment of one `%` whose left operand
    // is that name and whose right operand is one canonical integer, then a
    // return of that name, so it cannot own any of those chunks, and none of
    // them can own this one. The literal is the divisor: `x = literal % x` is
    // a different remainder, because modulo is not commutative, and stays with
    // the ordinary planner. Modulo is not folded: the emitter loads the slot
    // and then the literal, applies modulo of the first load over the second,
    // and stores the remainder back into that same slot. `x % 0` is NaN, not
    // 0. A remainder of the local with itself stays with the self-rem-assign
    // seal. A product of the local with an integer literal stays with the
    // mul-assign seal. A sum of the local and an integer stays the ordinary
    // add-assign. A statement after an `if` is not this shape, so the
    // empty-then trailing-return pins stay with the ordinary planner. Dispatch
    // it here, after the seals above, including the self-rem-assign seal, and
    // before the ordinary planner. A near-miss falls through and keeps the
    // original refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_mod_assign::derive(&unit) {
        return terminal_local_mod_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = x / literal`, then `return x`, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the quotient. The exact chunk is that assignment plus the assigned
    // local's declaration and a return of that binding. It has no function,
    // call, table, if or do, so every seal above declines it. The mul-assign
    // seal requires one `*` of one name and one integer. The self-div-assign
    // seal requires one assignment of one `/` of one name with itself. The
    // mod-assign seal requires one assignment of one `%` whose left operand
    // is that name and whose right operand is one integer. The
    // local-div-literal seal requires `/` of one name and one integer in a
    // return and no assignment. A comparison branch requires an
    // `if`. This check requires one assignment of one `/` whose left operand
    // is that name and whose right operand is one canonical integer, then a
    // return of that name, so it cannot own any of those chunks, and none of
    // them can own this one. The literal is the divisor: `x = literal / x` is
    // a different quotient, because division is not commutative, and stays
    // with the ordinary planner. Division is not folded: the emitter loads
    // the slot and then the literal, divides the first load by the second,
    // and stores the quotient back into that same slot. `x / 0` is inf, not a
    // trap. A quotient of the local with itself stays with the self-div-assign
    // seal. A remainder of the local over an integer stays with the mod-assign
    // seal. A product of the local with an integer literal stays with the
    // mul-assign seal. A sum of the local and an integer stays the ordinary
    // add-assign. A statement after an `if` is not this shape, so the
    // empty-then trailing-return pins stay with the ordinary planner. Dispatch
    // it here, after the seals above, including the mod-assign seal, and
    // before the ordinary planner. A near-miss falls through and keeps the
    // original refusal. This check is exact, so every source an earlier seal
    // owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_div_assign::derive(&unit) {
        return terminal_local_div_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return left % right` of two numeric chunk locals is refused
    // by the ordinary planner as "non-call return value" over the whole
    // remainder. The exact chunk is that return plus exactly two one-name
    // numeric local declarations. It has no function, call, table, if, do or
    // assignment, so every seal above declines it. The return-product seal
    // requires `*` or `/` of two names. The return-sub seal requires `-` of
    // two names. The two-local-sum seal requires `+` of two names. The
    // self-remainder seal requires `%` of one name with itself and two
    // statements. The local-mod-literal seal requires `%` of one name and one
    // integer and two statements. The div-assign seal requires an assignment
    // of `/`. This check requires one `%` of those two distinct names, so it
    // cannot own any of those chunks, and none of them can own this one.
    // Modulo is not commutative: the witness records which binding is the
    // dividend and which is the divisor, and the emitter loads that source
    // order. It does not fold. `0 % 0` is NaN, not 0. A same-local remainder
    // stays with the self-remainder seal. A remainder of a local and a literal
    // stays with the local-mod-literal seal. A statement after an `if` is not
    // this shape, so the empty-then trailing-return pins stay with the ordinary
    // planner. Dispatch it here, after the seals above, including the
    // div-assign seal, and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = return_two_local_mod::derive(&unit) {
        return return_two_local_mod::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one numeric local's remainder over a different
    // numeric local, then a return of the dividend, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the remainder. The exact chunk is four statements: two one-name numeric
    // local declarations, one assignment of the first binding modulo the
    // second, and a return of the first binding. The two-local modulo seal
    // requires a return of `%` and three statements, not an assignment. The
    // self-rem-assign seal requires one local and `%` of that name with
    // itself. The mod-assign seal requires one local and a literal divisor.
    // The div-assign and mul-assign seals require a different operator. The
    // swap requires an exchange of the two bindings, not a remainder. A
    // comparison branch requires an `if`. This check requires one
    // assignment of one `%` whose target and left operand are the first
    // binding and whose right operand is the second binding, then a return of
    // that first binding, so it cannot own any of those chunks, and none of
    // the seals above can own this one. Modulo is not commutative: `a = b % a`
    // stays with the ordinary planner. The emitter loads the dividend slot
    // then the divisor slot, applies one modulo, stores the remainder back
    // into the dividend slot, and the last statement reads that slot. It does
    // not fold. `0 % 0` is NaN, not 0. A same-local remainder stays with the
    // self-rem-assign seal. A remainder of a local over an integer stays with
    // the mod-assign seal. A return of one local modulo another stays with the
    // two-local modulo seal. A statement after an `if` is not this shape, so
    // the empty-then trailing-return pins stay with the ordinary planner.
    // Dispatch it here, after the two-local modulo return seal and before the
    // ordinary planner. A near-miss falls through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns still
    // reaches that seal unchanged.
    if let Some(witness) = terminal_two_local_mod_assign::derive(&unit) {
        return terminal_two_local_mod_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one numeric local's quotient by a different
    // numeric local, then a return of the dividend, is refused by the ordinary
    // planner as "binary chain operator is not addition or subtraction" over
    // the quotient. The exact chunk is four statements: two one-name numeric
    // local declarations, one assignment of the first binding divided by the
    // second, and a return of the first binding. The return-product seal
    // requires a return of `*` or `/` and three statements, not an assignment.
    // The self-div-assign seal requires one local and `/` of that name with
    // itself. The div-assign seal requires one local and a literal divisor.
    // The two-local mod-assign seal requires `%`, not `/`. The self-rem-assign
    // and mod-assign seals require `%`. The mul-assign seals require `*`. The
    // swap requires an exchange of the two bindings, not a quotient. A
    // comparison branch requires an `if`. This check requires one
    // assignment of one `/` whose target and left operand are the first
    // binding and whose right operand is the second binding, then a return of
    // that first binding, so it cannot own any of those chunks, and none of
    // the seals above can own this one. Division is not commutative: `a = b / a`
    // stays with the ordinary planner. The emitter loads the dividend slot
    // then the divisor slot, applies one division, stores the quotient back
    // into the dividend slot, and the last statement reads that slot. It does
    // not fold. `0 / 0` is NaN, not 0. `5 / 0` is inf, not a trap. A same-local
    // quotient stays with the self-div-assign seal. A quotient of a local over
    // an integer stays with the div-assign seal. A return of one local divided
    // by another stays with the return-product seal. A remainder of one local
    // over another stays with the two-local mod-assign seal. A statement after
    // an `if` is not this shape, so the empty-then trailing-return pins stay
    // with the ordinary planner. Dispatch it here, after the two-local
    // mod-assign seal and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_local_div_assign::derive(&unit) {
        return terminal_two_local_div_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one numeric local's product with a different
    // numeric local, then a return of the left-hand binding, is refused by
    // the ordinary planner as "binary chain operator is not addition or
    // subtraction" over the product. The exact chunk is four statements: two
    // one-name numeric local declarations, one assignment of the first
    // binding multiplied by the second, and a return of the first binding.
    // The return-product seal requires a return of `*` or `/` and three
    // statements, not an assignment. The self-mul-assign seal requires one
    // local and `*` of that name with itself. The mul-assign seal requires
    // one local and a literal factor. The two-local div-assign seal requires
    // `/`, not `*`. The two-local mod-assign seal requires `%`. The
    // self-div-assign, self-rem-assign, div-assign and mod-assign seals
    // require a different operator. The swap requires an exchange of the two
    // bindings, not a product. A comparison branch requires an `if`. A
    // comparison stored back into the left local is a different seal, and
    // that seal requires a comparison, not `*`. This check requires one
    // assignment of one `*` whose target and left operand are the first
    // binding and whose right operand is the second binding, then a return of
    // that first binding, so it cannot own any of those chunks, and none of
    // the seals above can own this one.
    // Finite multiplication is commutative, but this seal still requires the
    // target to be the left operand: `a = b * a` stays with the ordinary
    // planner. The emitter loads the left slot then the right slot, applies
    // one multiplication, stores the product back into the left slot, and
    // the last statement reads that slot. It does not fold. `0 * 0` is 0,
    // not NaN. `1 * 1` is 1. A same-local product stays with the
    // self-mul-assign seal. A product of a local and an integer stays with
    // the mul-assign seal. A return of one local multiplied by another stays
    // with the return-product seal. A quotient of one local by another stays
    // with the two-local div-assign seal. A remainder of one local over
    // another stays with the two-local mod-assign seal. A statement after an
    // `if` is not this shape, so the empty-then trailing-return pins stay
    // with the ordinary planner. Dispatch it here, after the two-local
    // div-assign seal and before the ordinary planner. A near-miss falls
    // through and keeps the original refusal. This check is exact, so every
    // source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_two_local_mul_assign::derive(&unit) {
        return terminal_two_local_mul_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one numeric local compared with a different
    // numeric local, then a return of the left-hand binding, is refused by
    // the ordinary planner as "binary chain operator is not addition or
    // subtraction" over the comparison. The exact chunk is four statements:
    // two one-name numeric local declarations, one assignment of the first
    // binding compared with the second, and a return of the first binding.
    // The operator is one of `==`, `<`, `<=`, `~=`, `>` and `>=`, pinned by
    // that source spelling. `!=` is not `~=`. The IR has no `Le`, `Ne` or
    // `Ge`: `<=` is `Not(Gt(left, right))` in source order, `~=` is
    // `Not(Eq(left, right))` in source order, and `>=` is
    // `Not(Lt(left, right))` in source order. `==`, `<` and `>` are `Eq`,
    // `Lt` and `Gt` in that same order. The comparison is not folded, and
    // the result is the runtime boolean, not `1` or `0`. The two-local
    // mul-assign seal requires `*`. The two-local div-assign and mod-assign
    // seals require `/` and `%`. The self-mul-assign, self-div-assign,
    // self-rem-assign, mul-assign, div-assign and mod-assign seals require
    // one local and a different operator. The swap requires an exchange of
    // the two bindings, not a comparison. A comparison branch requires an
    // `if`. This check requires one assignment whose target and left operand
    // are the first binding and whose right operand is the second binding,
    // then a return of that first binding, so it cannot own any of those
    // chunks, and none of the seals above can own this one. `a = b < a`
    // stays with the ordinary planner: the target is not the left operand.
    // An assignment of the second binding stays with the ordinary planner
    // too. The emitter loads the left slot then the right slot, applies that
    // source-order comparison, stores the boolean back into the left slot,
    // and the last statement reads that slot. It does not fold, and it does
    // not declare the overwritten slot as a float: a float schema would
    // reject the boolean. A statement after an `if` is not this shape, so
    // the empty-then trailing-return pins stay with the ordinary planner.
    // Dispatch it here, after the seals above and before the ordinary
    // planner. A near-miss falls through and keeps the original refusal.
    // This check is exact, so every source an earlier seal owns still
    // reaches that seal unchanged.
    if let Some(witness) = terminal_two_local_cmp_assign::derive(&unit) {
        return terminal_two_local_cmp_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return ((name))` of one numeric chunk local is refused by
    // the ordinary planner as "non-chain call expression" over the outer
    // parentheses. The exact chunk is that return plus the declared local. It
    // has no function, call, table, if, do or assignment, so every seal above
    // declines it. The parenthesised-return seal requires a `Paren` whose
    // inner node is a name, not a `Paren`. The negated-local seal requires a
    // unary minus of a name and no parentheses. Every assignment seal requires
    // an assignment. A comparison branch requires an `if`. This
    // check requires one outer `Paren` whose inner node is a `Paren` of one
    // name, a use count of one, and no other statement, so it cannot own any
    // of those chunks, and none of the seals above can own this one. The
    // emitter copies one load of the declared slot into a fresh return slot
    // through `Expr::Var`, not `Expr::MoveVar`, and does not fold. A single
    // pair of parentheses stays with the parenthesised return. A unary minus
    // of a name stays with the negated-local seal. A statement after an `if`
    // is not this shape, so the empty-then trailing-return pins stay with the
    // ordinary planner. Dispatch it here, after the seals above and before
    // the ordinary planner. A near-miss falls through and keeps the original
    // refusal. This check is exact, so every source an earlier seal owns
    // still reaches that seal unchanged.
    if let Some(witness) = return_double_parenthesised_self::derive(&unit) {
        return return_double_parenthesised_self::seal(&unit, catalog, profile, witness);
    }
    // A terminal `return -(name)` is refused by the ordinary planner as
    // "non-chain call expression" over the unary minus. The exact chunk is
    // that return plus one non-const numeric local declared from a non-zero
    // canonical decimal integer. It has no function, call, table, if, do or
    // assignment, so every seal above declines it. The negated-local seal
    // requires a unary minus of a name, not of a `Paren`. The
    // parenthesised-return seal requires a `Paren` of a name and no unary
    // minus. The double-parenthesised seal requires an outer `Paren` of a
    // `Paren` and no unary minus. Every assignment seal requires an
    // assignment. This check requires one unary minus of one `Paren` of one
    // name, a use count of one, a non-zero canonical integer, and no other
    // statement, so it cannot own any of those chunks, and none of the seals
    // above can own this one. The sealed strict emitter has no negate path,
    // so it subtracts one load of the declared slot from `0.0` into a fresh
    // return slot and does not fold. Zero is excluded: `0 - 0` is `+0.0`,
    // which is not Lua's unary minus of zero. A bare unary minus of the name
    // stays with the negated-local seal. A parenthesised name stays with the
    // parenthesised return. A statement after an `if` is not this shape, so
    // the empty-then trailing-return pins stay with the ordinary planner.
    // Dispatch it here, after the seals above and before the ordinary
    // planner. A near-miss falls through and keeps the original refusal. This
    // check is exact, so every source an earlier seal owns still reaches that
    // seal unchanged.
    if let Some(witness) = return_negated_parenthesised_local::derive(&unit) {
        return return_negated_parenthesised_local::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = -x`, then `return x`, is refused by the ordinary planner
    // as "number local assignment value must be a decimal number literal, not
    // a compound expression" over the unary minus. The exact chunk is that
    // assignment plus the assigned local's declaration and a return of that
    // binding. It has no function, call, table, if or do, so every seal above
    // declines it. The negated-local seal requires a unary minus of a name in
    // a return and no assignment. The negated-parenthesised seal requires a
    // unary minus of a `Paren` in a return and no assignment. Every binary
    // assignment seal requires `*`, `/` or `%`. Every terminal comparison
    // seal requires an `if`. This check requires one assignment of one unary
    // minus of that name, then a return of that name, a use count of three,
    // and a non-zero canonical integer, so it cannot own any of those chunks,
    // and none of the seals above can own this one. The sealed strict emitter
    // has no negate path, so it subtracts one load of the declared slot from
    // `0.0` and stores the difference back into that same slot. It does not
    // fold. Zero is excluded: `0 - 0` is `+0.0`, which is not Lua's unary
    // minus of zero. A `return -name` stays with the negated-local seal. A
    // parenthesised self-assignment belongs to the paren-assign seal. A
    // statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_neg_assign::derive(&unit) {
        return terminal_local_neg_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal `x = (x)`, then `return x`, is refused by the ordinary
    // planner as "number local assignment value must be a decimal number
    // literal, not a compound expression" over the parentheses. The exact
    // chunk is that assignment plus the assigned local's declaration and a
    // return of that binding. It has no function, call, table, if or do, so
    // every seal above declines it. The parenthesised-return seal requires a
    // `Paren` of a name in a return and no assignment. The neg-assign seal
    // requires one assignment of one unary minus of that name. Every binary
    // assignment seal requires `*`, `/` or `%`. This check requires one
    // assignment of one `Paren` of that name, then a return of that name, and
    // a use count of three, so it cannot own any of those chunks, and none of
    // the seals above can own this one. The parentheses are not a call. The
    // emitter copies one load of the declared slot back into that same slot
    // through `Expr::Var`, not `Expr::MoveVar`, and does not fold. Zero is
    // admitted: the copy of `0.0` is `0.0`. A `return (name)` stays with the
    // parenthesised return. A unary assignment stays with the neg-assign
    // seal. A statement after an `if` is not this shape, so the empty-then
    // trailing-return pins stay with the ordinary planner. Dispatch it here,
    // after the seals above and before the ordinary planner. A near-miss
    // falls through and keeps the original refusal. This check is exact, so
    // every source an earlier seal owns still reaches that seal unchanged.
    if let Some(witness) = terminal_local_paren_assign::derive(&unit) {
        return terminal_local_paren_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one proven string local concatenated with
    // itself, then a return of that binding, is refused by the ordinary
    // planner as a concatenation outside an initializer or a terminal return.
    // The exact chunk is three statements: one string local, one assignment of
    // that binding concatenated with itself, and a return of that binding.
    // The literal concat-assign seal requires a string on the right. The
    // two-local concat-assign seal requires two bindings. Every numeric
    // assignment seal requires a numeric operator. Every terminal comparison
    // seal requires an `if`. `return s .. s` has no assignment and stays with
    // the ordinary planner. Concatenation is not swapped, so a different left
    // operand stays out. None of the seals above can own this chunk, and this
    // check cannot own a chunk those seals own. Dispatch it here, after the
    // seals above and before the ordinary planner. A near-miss falls through
    // and keeps the original refusal.
    if let Some(witness) = terminal_local_self_concat_assign::derive(&unit) {
        return terminal_local_self_concat_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one proven string local concatenated with a
    // canonical literal on its right, then a return of that binding. The
    // self-concat seal requires the right operand to be the same binding. The
    // two-local concat-assign seal requires two bindings. A literal on the
    // left is not this shape. `return s .. "cd"` has no assignment and stays
    // with the ordinary planner. The frozen `local s = 'a'; s = s .. 'b'` has
    // no return, so it stays with the ordinary planner. None of the seals
    // above can own this chunk. Dispatch it here, after the seals above and
    // before the ordinary planner. A near-miss falls through and keeps the
    // original refusal.
    if let Some(witness) = terminal_local_concat_assign::derive(&unit) {
        return terminal_local_concat_assign::seal(&unit, catalog, profile, witness);
    }
    // A terminal assignment of one proven string local concatenated with a
    // different proven string local, then a return of the left-hand binding.
    // The exact chunk is four statements. The left operand is the assignment
    // target and the first binding; the right operand is the second binding.
    // Concatenation is not swapped: `s = t .. s` stays with the ordinary
    // planner. The self-concat seal requires one binding. The literal
    // concat-assign seal requires a literal on the right. `return s .. t` has
    // no assignment and stays with the ordinary planner. None of the seals
    // above can own this chunk, and this check cannot own a chunk those seals
    // own. The emitter loads the left slot then the right slot, applies one
    // concatenation, stores the result back into the left slot, and the last
    // statement reads that slot. It does not fold. Dispatch it here, after the
    // seals above and before the ordinary planner. A near-miss falls through
    // and keeps the original refusal.
    if let Some(witness) = terminal_two_local_concat_assign::derive(&unit) {
        return terminal_two_local_concat_assign::seal(&unit, catalog, profile, witness);
    }
    // These three terminal addition-assignment witnesses are ordered and
    // bounded independently: one local added to itself, one local plus a
    // right-hand integer, and the first of two locals plus the second. The
    // return-sum seals above require a return expression without an assignment;
    // the multiplication-assignment seals above require `*`. Each witness
    // rechecks its exact resolver roles, statement shape and budget. Keep these
    // derives adjacent before the ordinary planner so their near-misses retain
    // the ordinary refusal path.
    if let Some(witness) = terminal_local_self_add_assign::derive(&unit) {
        return terminal_local_self_add_assign::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = terminal_local_add_assign::derive(&unit) {
        return terminal_local_add_assign::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = terminal_two_local_add_assign::derive(&unit) {
        return terminal_two_local_add_assign::seal(&unit, catalog, profile, witness);
    }
    // These three terminal assignments have distinct resolver pins. The
    // emitter subtracts in source order, stores back into the target slot, and
    // reads that slot as the last statement; every near-miss falls through.
    if let Some(witness) = terminal_local_self_sub_assign::derive(&unit) {
        return terminal_local_self_sub_assign::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = terminal_local_sub_assign::derive(&unit) {
        return terminal_local_sub_assign::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = terminal_two_local_sub_assign::derive(&unit) {
        return terminal_two_local_sub_assign::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_literal_quotient::derive(&unit) {
        return return_literal_quotient::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_negated_literal_mod::derive(&unit) {
        return return_negated_literal_mod::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_negated_power::derive(&unit) {
        return return_negated_power::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_right_power::derive(&unit) {
        return return_right_power::seal(&unit, catalog, profile, witness);
    }
    // `return 2^3` is one binary power of two integer leaves. A nested power
    // has a binary on the right, and a unary minus wraps the power, so those
    // chunks do not match. The source spelling is exactly `2^3`. Exclusion is
    // that shape, not this order.
    if let Some(witness) = return_two_literal_power::derive(&unit) {
        return return_two_literal_power::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_zero_and_string::derive(&unit) {
        return return_zero_and_string::seal(&unit, catalog, profile, witness);
    }
    // `return nil or "yes"` is one return. The left leaf is nil, the operator
    // is or, and the right leaf is the short string "yes". `return 0 and "yes"`
    // has an integer left and an and, so the seal above keeps it. The exact
    // `return false or "yes"` is the seal below. The exact
    // `return true or "yes"` is a later or seal: its left is true, not nil.
    // The exact `return 0 or "yes"` is a later or seal: its left is integer
    // zero, not nil. The exact `return false and "yes"` is a later and seal. Another string and
    // `return 1 + 1` do not match. This check is after the producer prefix
    // gate: a one-statement return has no local function, so that gate does
    // not own it. Exclusion is the nil, the or, and the string, not this
    // order. A near miss falls through and keeps the original refusal.
    if let Some(witness) = return_nil_or_string::derive(&unit) {
        return return_nil_or_string::seal(&unit, catalog, profile, witness);
    }
    // `return false or "yes"` is one return. The left leaf is false, the
    // operator is or, and the right leaf is the short string "yes". Nil is
    // the seal above. The exact `return 0 or "yes"` is a later or seal: its
    // left is integer zero, not false. Another integer, another string, and
    // `return 1 + 1` do not match. The exact `return true or "yes"` is the
    // next seal. Its left is true, so this false left does not match it. An and does not
    // match this or. The exact `return true and "yes"` and
    // `return false and "yes"` are later and seals. This check is after the
    // producer prefix gate: a one-statement return has no local function, so
    // that gate does not own it. Exclusion is the false, the or, and the
    // string, not this order. A near miss falls through and keeps the
    // original refusal.
    if let Some(witness) = return_false_or_string::derive(&unit) {
        return return_false_or_string::seal(&unit, catalog, profile, witness);
    }
    // `return true or "yes"` is one return. The left leaf is true, the
    // operator is or, and the right leaf is the short string "yes". False is
    // the seal above. Nil is an earlier or seal. An and does not match this
    // or. The exact `return 0 or "yes"` is the next seal: its left is integer
    // zero, not true. Another integer, another string, and `return 1 + 1`
    // do not match. The exact `return true and "yes"` and
    // `return false and "yes"` are later and seals. This check is after the producer prefix gate: a
    // one-statement return has no local function, so that gate does not own
    // it. Exclusion is the true, the or, and the string, not this order. A
    // near miss falls through and keeps the original refusal.
    if let Some(witness) = return_true_or_string::derive(&unit) {
        return return_true_or_string::seal(&unit, catalog, profile, witness);
    }
    // `return 0 or "yes"` is one return. The left leaf is the canonical
    // integer zero, the operator is or, and the right leaf is the short
    // string "yes". True, false, and nil are earlier or seals. An and does
    // not match this or. `return 0 and "yes"` stays with the zero-and-string
    // seal. Another integer, another string, and `return 1 + 1` do not match.
    // The exact `return true and "yes"` and `return false and "yes"` are
    // later and seals. This check is after the producer prefix gate: a
    // one-statement return has no local function, so that gate does not own
    // it. Exclusion is the zero, the or, and the string, not this order. A
    // near miss falls through and keeps the original refusal.
    if let Some(witness) = return_zero_or_string::derive(&unit) {
        return return_zero_or_string::seal(&unit, catalog, profile, witness);
    }
    // `return true and "yes"` is one return. The left leaf is true, the
    // operator is and, and the right leaf is the short string "yes". False,
    // nil, or, an integer zero, and another string do not match. The seals
    // above keep `return 0 and "yes"`, `return 0 or "yes"`,
    // `return nil or "yes"`, `return false or "yes"`, and
    // `return true or "yes"`. The exact
    // `return false and "yes"` is the seal below. `return 1 + 1` does not
    // match. This check is after the producer prefix gate: a one-statement
    // return has no local function, so that gate does not own it. Exclusion
    // is the true, the and, and the string, not this order. A near miss
    // falls through and keeps the original refusal.
    if let Some(witness) = return_true_and_string::derive(&unit) {
        return return_true_and_string::seal(&unit, catalog, profile, witness);
    }
    // `return false and "yes"` is one return. The left leaf is false, the
    // operator is and, and the right leaf is the short string "yes". True,
    // nil, or, an integer zero, and another string do not match. The seals
    // above keep `return 0 and "yes"`, `return 0 or "yes"`,
    // `return nil or "yes"`, `return false or "yes"`,
    // `return true or "yes"`, and `return true and "yes"`.
    // `return 1 + 1` does not match. This check is
    // after the producer prefix gate: a one-statement return has no local
    // function, so that gate does not own it. Exclusion is the false, the
    // and, and the string, not this order. A near miss falls through and
    // keeps the original refusal.
    if let Some(witness) = return_false_and_string::derive(&unit) {
        return return_false_and_string::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_list_index::derive(&unit) {
        return return_list_index::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_alias_write::derive(&unit) {
        return return_alias_write::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = return_parallel_index_swap::derive(&unit) {
        return return_parallel_index_swap::seal(&unit, catalog, profile, witness);
    }
    // Constant index swap and saved-index write. Exclusion from the observed
    // swap above is the statement count and the second statement's kind, not
    // this order. A renamed table, an unswapped copy, and any other width
    // still fall through to the ordinary assignment-width refusal.
    if let Some(witness) = parallel_index_value_swap::derive(&unit) {
        return parallel_index_value_swap::seal(&unit, catalog, profile, witness);
    }
    if let Some(witness) = parallel_index_saved_index::derive(&unit) {
        return parallel_index_saved_index::seal(&unit, catalog, profile, witness);
    }
    // Object-key alias: four empty tables, an alias of the second used only as
    // a write key, then rawget of the original name. The numeric alias write
    // above is a different statement shape. A weak-table alias receiver, an
    // ipairs alias, and a visible lexical `_ENV` do not match, so they keep
    // the ordinary refusal.
    if let Some(witness) = object_key_alias::derive(&unit) {
        return object_key_alias::seal(&unit, catalog, profile, witness);
    }
    // Empty table, one local read of absent key 1 or field k, and a
    // return of that local. Exactly three statements, so a while body,
    // `return t.k` and `return 1 + 1` cannot match. The table has no
    // fields, so a present `t[1]` stays with the ordinary planner. This
    // check is after the producer prefix gate and the seals above, and
    // before the ordinary planner. Exclusion is the statement count, the
    // empty field list and the pinned key, not this order. A near miss
    // falls through and keeps the original refusal.
    if let Some(witness) = missing_key_read::derive(&unit) {
        return missing_key_read::seal(&unit, catalog, profile, witness);
    }
    // `local t = {7}` / `return t[1]`, or `local t = {7, 42}` /
    // `return t[2]`. Exactly two statements, the name `t`, those
    // literal lists and those keys. The parenthesized list seal is one
    // statement and has no local. The absent-key seal is three
    // statements and an empty field list. A while body, `local t = {}`
    // / `return t[1]`, bare `return t[1]`, and `local n = t[1]` /
    // `return n` cannot match. This check is after the producer prefix
    // gate and the seals above, and before the ordinary planner.
    // Exclusion is the statement count, the field list and the pinned
    // key, not this order. A near miss falls through and keeps the
    // original refusal.
    if let Some(witness) = return_local_index::derive(&unit) {
        return return_local_index::seal(&unit, catalog, profile, witness);
    }
    // One return of the three double-quoted literals "a", "b" and "c", nested
    // as "a" .. ("b" .. "c"). The concat-assign seals require a declaration,
    // so they cannot own this chunk. A two-literal return has a string on the
    // right and stays with the ordinary planner. A fourth literal, a
    // parenthesis, a local initializer and `return 1 + 1` do not match. This
    // check is after the producer prefix gate: a one-statement return has no
    // local function, so that gate does not own it. Exclusion is the statement
    // list and the three literal spellings, not this order. A near miss falls
    // through and keeps the original refusal.
    if let Some(witness) = return_literal_concat_chain::derive(&unit) {
        return return_literal_concat_chain::seal(&unit, catalog, profile, witness);
    }
    // `return not false` is one return. The operator is unary not and the
    // operand is false. Nil, a number, a second not, and, and or do not
    // match. The true operand is the seal below. The seals above keep
    // `return false and "yes"`, `return true or "yes"`, `return 0 or "yes"`,
    // `return nil or "yes"`, `return false or "yes"`, `return true and "yes"`,
    // and `return 0 and "yes"`. `return 1 + 1` does not match. This check is
    // after the producer prefix gate: a one-statement return has no local
    // function, so that gate does not own it. Exclusion is the unary not
    // and the false operand, not this order. A near miss falls through and
    // keeps the original refusal.
    if let Some(witness) = return_not_false::derive(&unit) {
        return return_not_false::seal(&unit, catalog, profile, witness);
    }
    // `return not true` is one return. The operator is unary not and the
    // operand is true. False, nil, a number, a second not, and, and or do
    // not match. The seals above keep `return not false`,
    // `return false and "yes"`, `return true or "yes"`, `return 0 or "yes"`,
    // `return nil or "yes"`, `return false or "yes"`, `return true and "yes"`,
    // and `return 0 and "yes"`. `return 1 + 1` does not match. This check is
    // after the producer prefix gate: a one-statement return has no local
    // function, so that gate does not own it. Exclusion is the unary not
    // and the true operand, not this order. A near miss falls through and
    // keeps the original refusal.
    if let Some(witness) = return_not_true::derive(&unit) {
        return return_not_true::seal(&unit, catalog, profile, witness);
    }
    // `return 1 < 2` is one return. The operator is `<` and the operands
    // are the canonical integers 1 and 2. `>`, `<=`, `>=`, `==`, `~=`,
    // `+`, and, or, not, another integer, a second comparison and a
    // spacing change do not match. The seals above keep `return not false`,
    // `return not true`, and the and/or string returns. `return 1 + 1`
    // does not match. This check is after the producer prefix gate: a
    // one-statement return has no local function, so that gate does not
    // own it. Exclusion is the `<` and the two integers, not this order.
    // A near miss falls through and keeps the original refusal.
    if let Some(witness) = return_one_lt_two::derive(&unit) {
        return return_one_lt_two::seal(&unit, catalog, profile, witness);
    }
    // `return 2 < 1` is one return. The operator is `<` and the operands
    // are the canonical integers 2 and 1. `return 1 < 2` has those operands
    // reversed, so the one-less-than-two seal above owns it. `>`, `<=`,
    // `>=`, `==`, `~=`, `+`, and, or, not, another integer, a second
    // comparison and a spacing change do not match. The terminal less-than
    // seal requires two locals and an if, so it cannot own this return.
    // `return 1 + 1`, `return (42)` and `return -42` do not match. This
    // check is after the producer prefix gate: a one-statement return has
    // no local function, so that gate does not own it. Exclusion is the
    // `<` and the integers 2 and 1, not this order. A near miss falls
    // through and keeps the original refusal.
    if let Some(witness) = return_two_lt_one::derive(&unit) {
        return return_two_lt_one::seal(&unit, catalog, profile, witness);
    }
    // `return 1 > 2` is one return. The operator is `>` and the operands
    // are the canonical integers 1 and 2. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 2 > 1` has those
    // operands reversed, so the seal below owns it. `<=`, `>=`, `==`,
    // `~=`, `+`, and, or, not, another integer, a second comparison and a
    // spacing change do not match. An if condition is not a lone return,
    // so this check does not own the ordinary planner's `>` condition
    // refusal. `return 1 + 1`, `return (42)` and `return -42` do not match.
    // This check is after the producer prefix gate: a one-statement return
    // has no local function, so that gate does not own it. Exclusion is
    // the `>` and the integers 1 and 2, not this order. A near miss falls
    // through and keeps the original refusal.
    if let Some(witness) = return_one_gt_two::derive(&unit) {
        return return_one_gt_two::seal(&unit, catalog, profile, witness);
    }
    // `return 2 > 1` is one return. The operator is `>` and the operands
    // are the canonical integers 2 and 1. `return 1 > 2` has those operands
    // reversed, so the one-greater-than-two seal above owns it.
    // `return 1 < 2` and `return 2 < 1` are `<`, so the seals above own
    // them. `<=`, `>=`, `==`, `~=`, `+`, and, or, not, another integer, a
    // second comparison and a spacing change do not match. An if condition
    // is not a lone return, so this check does not own the ordinary
    // planner's `>` condition refusal. `return 1 + 1`, `return (42)` and
    // `return -42` do not match. This check is after the producer prefix
    // gate: a one-statement return has no local function, so that gate
    // does not own it. Exclusion is the `>` and the integers 2 and 1, not
    // this order. A near miss falls through and keeps the original refusal.
    if let Some(witness) = return_two_gt_one::derive(&unit) {
        return return_two_gt_one::seal(&unit, catalog, profile, witness);
    }
    // `return 1 >= 2` is one return. The operator is `>=` and the operands
    // are the canonical integers 1 and 2. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 1 > 2` and
    // `return 2 > 1` are `>`, so the seals above own them. `return 2 >= 1`
    // has those operands reversed, so the seal below owns it.
    // `return 1 >= 3` and `return 4 >= 1` are other integers.
    // `<=`, `==`, `~=`, `+`, and, or, not, a second comparison and a
    // spacing change do not match. An if condition is not a lone return,
    // so this check does not own the ordinary planner's `>=` condition
    // refusal. `return 1 + 1`, `return (42)` and `return -42` do not match.
    // This check is after the producer prefix gate: a one-statement return
    // has no local function, so that gate does not own it. Exclusion is
    // the `>=` and the integers 1 and 2, not this order. A near miss falls
    // through and keeps the original refusal.
    if let Some(witness) = return_one_ge_two::derive(&unit) {
        return return_one_ge_two::seal(&unit, catalog, profile, witness);
    }
    // `return 2 >= 1` is one return. The operator is `>=` and the operands
    // are the canonical integers 2 and 1. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 1 > 2` and
    // `return 2 > 1` are `>`, so the seals above own them. `return 1 >= 2`
    // has those operands reversed, so the one-greater-or-equal-two seal
    // above owns it. `return 4 >= 1` and `return 3 >= 1` are other
    // integers. `<=`, `==`, `~=`, `+`, and, or, not, a second comparison
    // and a spacing change do not match. An if condition is not a lone
    // return, so this check does not own the ordinary planner's `>=`
    // condition refusal. `return 1 + 1`, `return (42)` and `return -42` do
    // not match. This check is after the producer prefix gate: a
    // one-statement return has no local function, so that gate does not
    // own it. Exclusion is the `>=` and the integers 2 and 1, not this
    // order. A near miss falls through and keeps the original refusal.
    if let Some(witness) = return_two_ge_one::derive(&unit) {
        return return_two_ge_one::seal(&unit, catalog, profile, witness);
    }
    // `return 1 <= 2` is one return. The operator is `<=` and the operands
    // are the canonical integers 1 and 2. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 1 > 2` and
    // `return 2 > 1` are `>`, so the seals above own them. `return 1 >= 2`
    // and `return 2 >= 1` are `>=`, so the seals above own them.
    // `return 2 <= 1` has those operands reversed, so the seal below owns
    // it. `return 1 <= 3` and `return 4 <= 1` are other integers.
    // `==`, `~=`, `+`, and, or, not, a second comparison and a spacing
    // change do not match. An if condition is not a lone return, so this
    // check does not own the ordinary planner's `<=` condition refusal.
    // `return 1 + 1`, `return (42)` and `return -42` do not match. This
    // check is after the producer prefix gate: a one-statement return has
    // no local function, so that gate does not own it. Exclusion is the
    // `<=` and the integers 1 and 2, not this order. A near miss falls
    // through and keeps the original refusal.
    if let Some(witness) = return_one_le_two::derive(&unit) {
        return return_one_le_two::seal(&unit, catalog, profile, witness);
    }
    // `return 2 <= 1` is one return. The operator is `<=` and the operands
    // are the canonical integers 2 and 1. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 1 > 2` and
    // `return 2 > 1` are `>`, so the seals above own them. `return 1 >= 2`
    // and `return 2 >= 1` are `>=`, so the seals above own them.
    // `return 1 <= 2` has those operands reversed, so the
    // one-less-or-equal-two seal above owns it. `return 4 <= 1` and
    // `return 3 <= 1` are other integers. `==`, `~=`, `+`, and, or, not,
    // a second comparison and a spacing change do not match. An if
    // condition is not a lone return, so this check does not own the
    // ordinary planner's `<=` condition refusal. `return 1 + 1`,
    // `return (42)` and `return -42` do not match. This check is after the
    // producer prefix gate: a one-statement return has no local function,
    // so that gate does not own it. Exclusion is the `<=` and the integers
    // 2 and 1, not this order. A near miss falls through and keeps the
    // original refusal.
    if let Some(witness) = return_two_le_one::derive(&unit) {
        return return_two_le_one::seal(&unit, catalog, profile, witness);
    }
    // `return 1 == 2` is one return. The operator is `==` and the operands
    // are the canonical integers 1 and 2. `return 1 < 2` and `return 2 < 1`
    // are `<`, so the seals above own them. `return 1 > 2` and
    // `return 2 > 1` are `>`, so the seals above own them. `return 1 >= 2`
    // and `return 2 >= 1` are `>=`, so the seals above own them.
    // `return 1 <= 2` and `return 2 <= 1` are `<=`, so the seals above own
    // them. `return 2 == 1` and `return 1 == 3` are other integer pairs.
    // `~=`, `+`, and, or, not, a second comparison and a spacing change do
    // not match. An if condition is not a lone return, so this check does
    // not own the ordinary planner's `==` condition refusal. `return 1 + 1`,
    // `return (42)` and `return -42` do not match. This check is after the
    // producer prefix gate: a one-statement return has no local function,
    // so that gate does not own it. Exclusion is the `==` and the integers
    // 1 and 2, not this order. A near miss falls through and keeps the
    // original refusal.
    if let Some(witness) = return_one_eq_two::derive(&unit) {
        return return_one_eq_two::seal(&unit, catalog, profile, witness);
    }
    let draft = build_draft(&unit, catalog, profile)?;
    seal_draft(&unit, catalog, profile, draft)
}

#[cfg(test)]
#[derive(Debug)]
pub(super) struct TestDraft<'u>(PlanDraft<'u>);

#[cfg(test)]
pub(super) fn plan<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<TestDraft<'u>, PlanError> {
    build_draft(unit, catalog, profile).map(TestDraft)
}

#[cfg(test)]
pub(super) fn validate_plan(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: TestDraft<'_>,
) -> Result<PlannedUnit, PlanError> {
    seal_draft(unit, catalog, profile, draft.0)
}

#[cfg(test)]
pub(super) fn plan_specialized_prefix_for_test(
    source: &str,
    catalog: &HostApiCatalog,
    route: &str,
) -> Result<PlannedUnit, PlanError> {
    let unit = analyze(source).expect("specialized prefix fixture analyzes");
    match route {
        "producer" => assert!(producer::has_producer_shape(&unit)),
        "zero-argument collect" => assert!(zero_arg_collect::has_shape(&unit)),
        "pending table argument" => assert!(pending_table_argument::has_shape(&unit)),
        "allocation safepoint" => {
            assert!(allocation_safepoint::has_shape(&unit));
            // Inspect this route directly: the public selector can retry as
            // an ordinary chunk after the safepoint declines the prefix.
            return allocation_safepoint::seal(&unit, catalog);
        }
        _ => panic!("unknown specialized route: {route}"),
    }
    seal_source(source, catalog)
}

#[cfg(test)]
pub(super) fn validate_prefix_in_safepoint_for_test(
    catalog: &HostApiCatalog,
    draft: TestDraft<'_>,
    control: PlannedUnit,
) -> Result<(), PlanError> {
    let mut draft = draft.0;
    let PlannedUnit {
        callable: Some(CallablePlan::AllocationSafepoint(mut safepoint)),
        calls,
        ..
    } = control
    else {
        panic!("control must have selected the allocation safepoint");
    };
    // The fixture changes only a prefix RHS, without shifting source spans.
    // Keep the ordinary prefix; substitute the actual safepoint suffix
    // records and retain call ordinals after the extra read call.
    let tail = draft.calls.len() - 3;
    let control_tail = calls.len() - 3;
    assert_eq!(tail, control_tail + 1);
    for (record, sealed) in draft.calls[tail..]
        .iter_mut()
        .zip(calls.into_iter().skip(control_tail))
    {
        assert_eq!(record.span, sealed.span);
        *record = HostCallPlan {
            id: record.id,
            ..sealed
        };
    }
    [safepoint.alloc, safepoint.edge, safepoint.finish] = [
        draft.calls[tail].id,
        draft.calls[tail + 1].id,
        draft.calls[tail + 2].id,
    ];
    draft.chunk.stmts.truncate(draft.chunk.stmts.len() - 2);
    validate_sites_and_calls(
        draft.unit,
        catalog,
        allocation_safepoint_profile(),
        &draft,
        Some(&CallablePlan::AllocationSafepoint(safepoint)),
    )
}

/// Match the independently parsed invalid source before asking the full seal
/// to re-derive the named read proof. For a read-name mutation both keys are
/// present, so the shape ledger, not the proof, must detect the substitution.
#[cfg(test)]
pub(super) fn retarget_named_read_for_test<'u>(
    draft: TestDraft<'u>,
    unit: &'u Unit<'u>,
    name: &str,
    change_write: bool,
) -> TestDraft<'u> {
    let mut draft = draft.0;
    draft.unit = unit;
    let mut changed = false;
    for stmt in &mut draft.chunk.stmts {
        match stmt {
            PlanStmt::Assign {
                target: TargetPlan::Field { name: field, .. },
                ..
            } if change_write => {
                *field = name.into();
                changed = true;
                break;
            }
            PlanStmt::Local {
                value: ExprPlan::ReadNamedNumber { name: field, .. },
                ..
            } if !change_write => {
                *field = name.into();
                changed = true;
                break;
            }
            _ => {}
        }
    }
    assert!(changed);
    if change_write {
        let mut source_shape = Vec::new();
        ast_block_shape(&unit.chunk().body, &mut source_shape);
        let mut draft_shape = Vec::new();
        plan_block_shape(&draft.chunk, &draft, &mut draft_shape).unwrap();
        assert_eq!(
            source_shape, draft_shape,
            "proof control must match the source ledger"
        );
    }
    TestDraft(draft)
}

/// Change the pack ledger without changing its source or call.
#[cfg(test)]
pub(super) fn edit_pack_arguments_for_test(
    mut draft: TestDraft<'_>,
    edit: impl FnOnce(&mut [pack::Argument]),
) -> TestDraft<'_> {
    let args = draft
        .0
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::Local {
                value: ExprPlan::PackTable { args, .. },
                ..
            } => Some(args),
            _ => None,
        })
        .expect("expected one pack");
    edit(args);
    draft
}

#[cfg(test)]
pub(super) fn retarget_text_pack_for_test<'u>(
    mut draft: TestDraft<'u>,
    catalog: &HostApiCatalog,
) -> TestDraft<'u> {
    let call = draft
        .0
        .calls
        .iter_mut()
        .find(|call| call.origin == HostOrigin::Compiler(CompilerOp::PackTableText))
        .expect("expected one text pack");
    let op = CompilerOp::PackTable;
    call.origin = HostOrigin::Compiler(op);
    call.target = validate_target(
        catalog,
        s1a_profile(),
        op.name(),
        call.span,
        Position {
            line: call.line,
            column: call.column,
        },
    )
    .unwrap();
    draft
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum UnpackMutation {
    SwapBounds,
    ChangeKey,
    ChangeResult,
}

#[cfg(test)]
pub(super) fn mutate_unpack_for_test(
    mut draft: TestDraft<'_>,
    mutation: UnpackMutation,
) -> TestDraft<'_> {
    let (operands, result) = draft
        .0
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::Local {
                value: ExprPlan::Unpack {
                    operands, result, ..
                },
                ..
            } => Some((operands, result)),
            _ => None,
        })
        .expect("unpack local in test draft");
    match mutation {
        UnpackMutation::SwapBounds => operands.swap_bounds_for_test(),
        UnpackMutation::ChangeKey => {
            let unpack::ResultPlan::Number { key, .. } = result else {
                panic!("test needs a numeric result")
            };
            *key += 1;
        }
        UnpackMutation::ChangeResult => *result = unpack::ResultPlan::Nil,
    }
    draft
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum UnpackTextMutation {
    Key(i32),
    Type,
    Target,
}

#[cfg(test)]
pub(super) fn mutate_unpack_text_for_test<'u>(
    TestDraft(mut draft): TestDraft<'u>,
    catalog: &HostApiCatalog,
    mutation: UnpackTextMutation,
) -> TestDraft<'u> {
    let result = draft
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::Local {
                value: ExprPlan::Unpack { result, .. },
                ..
            } => Some(result),
            _ => None,
        })
        .expect("unpack local in test draft");
    let unpack::ResultPlan::Text { key, call } = result else {
        panic!("test needs a text result");
    };
    match mutation {
        UnpackTextMutation::Key(value) => *key = value,
        UnpackTextMutation::Type => *result = unpack::ResultPlan::Nil,
        UnpackTextMutation::Target => {
            let id = *call as usize;
            let call = &mut draft.calls[id];
            let op = CompilerOp::ReadNumber;
            let name = s1a_profile()
                .compiler_op(op)
                .expect("the numeric read has a profile entry")
                .name;
            call.origin = HostOrigin::Compiler(op);
            call.target = validate_target(
                catalog,
                s1a_profile(),
                name,
                call.span,
                Position {
                    line: call.line,
                    column: call.column,
                },
            )
            .unwrap();
        }
    }
    TestDraft(draft)
}

/// Exchange the ownership certificates of the two calls that share the
/// object-key host import, leaving each record's target unchanged. Both
/// targets already have the same arity and schema, so only the ownership
/// check can reject this draft.
#[cfg(test)]
pub(super) fn swap_raw_get_object_owners_for_test<'u>(
    TestDraft(mut draft): TestDraft<'u>,
) -> TestDraft<'u> {
    let mut source = None;
    let mut compiler = None;
    for call in &draft.calls {
        if call.target.name != "lua_internal::raw_get_object" {
            continue;
        }
        match call.origin {
            HostOrigin::Source(_) => source = Some(call.id as usize),
            HostOrigin::Compiler(CompilerOp::ReadPackedText) => compiler = Some(call.id as usize),
            _ => {}
        }
    }
    let (Some(source), Some(compiler)) = (source, compiler) else {
        panic!("expected both object-key call owners");
    };
    let source_origin = draft.calls[source].origin;
    let compiler_origin = draft.calls[compiler].origin;
    draft.calls[source].origin = compiler_origin;
    draft.calls[compiler].origin = source_origin;
    TestDraft(draft)
}

#[cfg(test)]
pub(super) fn validate_unpack_in_special_route_for_test(
    draft: &TestDraft<'_>,
) -> Result<(), PlanError> {
    let draft = &draft.0;
    validate_block_exprs(draft.unit, draft, &draft.chunk, false)
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum UnpackPairMutation {
    SecondBinding(BindingId),
    SecondKey(i32),
    ReverseCalls,
}

#[cfg(test)]
pub(super) fn mutate_unpack_pair_for_test(
    TestDraft(mut draft): TestDraft<'_>,
    mutation: UnpackPairMutation,
) -> TestDraft<'_> {
    let positions = draft
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::UnpackLocals {
                positions: unpack::Fixed::Pair(positions),
                ..
            } => Some(positions),
            _ => None,
        })
        .expect("two-local unpack in test draft");
    let [
        (_, unpack::ResultPlan::Number { call: first, .. }),
        (binding, unpack::ResultPlan::Number { key, call: second }),
    ] = positions
    else {
        panic!("expected two numeric positions");
    };
    match mutation {
        UnpackPairMutation::SecondBinding(id) => *binding = id,
        UnpackPairMutation::SecondKey(value) => *key = value,
        UnpackPairMutation::ReverseCalls => std::mem::swap(first, second),
    }
    TestDraft(draft)
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum UnpackTripleMutation {
    ThirdBinding(BindingId),
    ThirdKey(i32),
    SwapLastReads,
    PopulateMissingKey,
}

#[cfg(test)]
pub(super) fn mutate_unpack_triple_for_test(
    TestDraft(mut draft): TestDraft<'_>,
    mutation: UnpackTripleMutation,
) -> TestDraft<'_> {
    use UnpackTripleMutation::*;

    if let PopulateMissingKey = mutation {
        let value = draft
            .chunk
            .stmts
            .iter_mut()
            .find_map(|stmt| match stmt {
                PlanStmt::Assign {
                    value: value @ ExprPlan::Nil { .. },
                    ..
                } => Some(value),
                _ => None,
            })
            .expect("nil table write in zero-read draft");
        *value = ExprPlan::Number {
            span: value.span(),
            value: 7.0,
        };
    } else {
        let [_, (_, second), (binding, third)] = draft
            .chunk
            .stmts
            .iter_mut()
            .find_map(|stmt| match stmt {
                PlanStmt::UnpackLocals {
                    positions: unpack::Fixed::Triple(positions),
                    ..
                } => Some(positions),
                _ => None,
            })
            .expect("three-local unpack in test draft");
        let unpack::ResultPlan::Number { key, call } = third else {
            panic!("expected a numeric third position");
        };
        match mutation {
            ThirdBinding(id) => *binding = id,
            ThirdKey(value) => *key = value,
            SwapLastReads => {
                let unpack::ResultPlan::Number { call: second, .. } = second else {
                    panic!("expected a numeric second position");
                };
                std::mem::swap(second, call);
            }
            PopulateMissingKey => unreachable!(),
        }
    }
    TestDraft(draft)
}

#[cfg(test)]
pub(super) enum UnpackQuadMutation {
    FourthBinding(BindingId),
    FourthKey(i32),
    SwapLastReads,
}

#[cfg(test)]
pub(super) fn mutate_unpack_quad_for_test(
    TestDraft(mut draft): TestDraft<'_>,
    mutation: UnpackQuadMutation,
) -> TestDraft<'_> {
    let [_, _, (_, third), (binding, fourth)] = draft
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::UnpackLocals {
                positions: unpack::Fixed::Quad(positions),
                ..
            } => Some(positions),
            _ => None,
        })
        .expect("four-local unpack in test draft");
    let unpack::ResultPlan::Number { key, call } = fourth else {
        panic!("expected a numeric fourth position");
    };
    match mutation {
        UnpackQuadMutation::FourthBinding(id) => *binding = id,
        UnpackQuadMutation::FourthKey(value) => *key = value,
        UnpackQuadMutation::SwapLastReads => {
            let unpack::ResultPlan::Number { call: third, .. } = third else {
                panic!("expected a numeric third position");
            };
            std::mem::swap(third, call);
        }
    }
    TestDraft(draft)
}

// Swap only the producer expression. The unpack, source, receiver binding and
// selected-entry facts remain unchanged, isolating the producer-origin proof.
#[cfg(test)]
pub(super) fn swap_unpack_producer_for_test<'u>(
    TestDraft(mut draft): TestDraft<'u>,
    donor: &TestDraft<'_>,
) -> TestDraft<'u> {
    let PlanStmt::Local { value, .. } = &mut draft.chunk.stmts[0] else {
        panic!("expected receiver declaration");
    };
    let PlanStmt::Local {
        value: replacement, ..
    } = &donor.0.chunk.stmts[0]
    else {
        panic!("expected donor declaration");
    };
    *value = replacement.clone();
    TestDraft(draft)
}

/// Exercise the read proof on a forged draft without an earlier seal guard.
#[cfg(test)]
pub(super) fn validate_number_reads(draft: &TestDraft<'_>) -> Result<(), PlanError> {
    let draft = &draft.0;
    let trips = prove_bounded_while(draft.unit, &draft.chunk.stmts, Phase::Validate)?;
    validate_numeric_for_structure(draft, Phase::Validate)?;
    number_read::prove(draft, trips, Phase::Validate, true).map(|_| ())
}

/// Shape-ledger probe: the exact entries `ast_block_shape` pushes for a chunk,
/// rendered as `(kind, start, end)`.
///
/// The seal compares this walk against the plan walk one-to-one, so a test can
/// read the ledger directly and prove that an operator node is a distinct entry
/// rather than something a literal at the same span could stand in for.
#[cfg(test)]
pub(super) fn ast_chunk_shape(source: &str) -> Result<Vec<(String, u32, u32)>, PlanError> {
    let profile = s1a_profile();
    let unit = analyze_with_caps(source, profile.caps)?;
    let mut shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut shape);
    Ok(shape
        .into_iter()
        .map(|(kind, span)| (format!("{kind:?}"), span.start, span.end))
        .collect())
}

fn build_draft<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
) -> Result<PlanDraft<'u>, PlanError> {
    build_chunk_draft(unit, catalog, profile, None, true)
}

/// Same draft construction as [`build_draft`], with at most one penultimate
/// table constructor planned through the private safepoint constructor.
fn build_draft_with<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    safepoint_alloc: Option<ast::Span>,
) -> Result<PlanDraft<'u>, PlanError> {
    build_chunk_draft(unit, catalog, profile, safepoint_alloc, false)
}

fn build_chunk_draft<'u>(
    unit: &'u Unit<'u>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    safepoint_alloc: Option<ast::Span>,
    ordinary_chunk: bool,
) -> Result<PlanDraft<'u>, PlanError> {
    if unit.source_len() > profile.caps.source_bytes {
        return Err(cap_error(
            unit,
            "source_bytes",
            unit.source_len(),
            profile.caps.source_bytes,
            ast::Span::new(0, unit.source_len() as usize),
        ));
    }
    let max_roots = profile.caps.collection_roots.min(S1A_ROOT_SLOTS);
    scan_shadowed_builtin_calls(unit, profile)?;
    let mut planner = Planner::new(unit, catalog, profile, max_roots);
    planner.allow_typed_table_reads = true;
    planner.ordinary_chunk = ordinary_chunk;
    planner.safepoint_alloc = safepoint_alloc;
    let chunk = planner.plan_block(&unit.chunk().body, true)?;
    let trips = prove_bounded_while(unit, &chunk.stmts, Phase::Plan)?;
    validate_ignored_slot_declaration(unit, &chunk, Phase::Plan)?;
    let draft = planner.into_draft(chunk);
    validate_numeric_for_structure(&draft, Phase::Plan)?;
    number_read::prove(&draft, trips, Phase::Plan, ordinary_chunk)?;
    Ok(draft)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IgnoredSlotOwner {
    Then(ast::Span),
    Else(ast::Span),
    While(ast::Span),
    NumericFor(ast::Span),
}

fn validate_ignored_slot_declaration(
    unit: &Unit<'_>,
    block: &BlockPlan,
    phase: Phase,
) -> Result<(), PlanError> {
    let Some((span, owner)) = conditional_ignored_slot_declaration(block) else {
        return Ok(());
    };
    let shape = match owner {
        IgnoredSlotOwner::Then(_) => "discarded value after an if body that owns the ignored slot",
        IgnoredSlotOwner::Else(_) => {
            "discarded value after an else body that owns the ignored slot"
        }
        IgnoredSlotOwner::NumericFor(_) => {
            "discarded value after a numeric for body that owns the ignored slot"
        }
        IgnoredSlotOwner::While(_) => {
            "discarded value after a while body that owns the ignored slot"
        }
    };
    Err(error(
        unit,
        phase,
        span,
        PlanErrorKind::UnsupportedStatement { shape },
    ))
}

/// The first discard declares the shared slot; later discards assign it.
/// A declaration inside a conditional body is not definite on fall-through.
/// Report the first discard on a different path and the body that owns the slot.
fn conditional_ignored_slot_declaration(
    block: &BlockPlan,
) -> Option<(ast::Span, IgnoredSlotOwner)> {
    fn collect(
        block: &BlockPlan,
        owner: Option<IgnoredSlotOwner>,
        out: &mut Vec<(ast::Span, Option<IgnoredSlotOwner>)>,
    ) {
        for stmt in &block.stmts {
            match stmt {
                // Every `Assign` carries a host call edge (`SetEdge` or
                // `SetNumberUserdata`) and every `Call` a source call, so both
                // are discarded values. `SetLocal` is deliberately a distinct
                // variant for exactly this reason: a name rebinding produces a
                // slot store, discards no value and declares no ignored slot,
                // so it must not join this arm. A later merge of the two
                // assign variants would silently claim the ignored slot here,
                // which is why they stay separate.
                PlanStmt::Assign { span, .. } | PlanStmt::Call { span, .. } => {
                    out.push((*span, owner));
                }
                PlanStmt::SetLocal { .. } => {}
                PlanStmt::Do { block, .. } => collect(block, owner, out),
                PlanStmt::If {
                    span,
                    body,
                    else_body,
                    ..
                } => {
                    collect(body, Some(IgnoredSlotOwner::Then(*span)), out);
                    if let Some(else_body) = else_body {
                        collect(else_body, Some(IgnoredSlotOwner::Else(*span)), out);
                    }
                }
                PlanStmt::While { span, body, .. } => {
                    collect(body, Some(IgnoredSlotOwner::While(*span)), out);
                }
                PlanStmt::NumericFor { span, body, .. } => {
                    collect(body, Some(IgnoredSlotOwner::NumericFor(*span)), out);
                }
                PlanStmt::Local { .. }
                | PlanStmt::UnpackLocals { .. }
                | PlanStmt::PairsSum { .. }
                | PlanStmt::Return { .. }
                | PlanStmt::Break { .. }
                | PlanStmt::Skipped { .. } => {}
            }
        }
    }

    let mut discards = Vec::new();
    collect(block, None, &mut discards);
    // `?` also stops at a first discard declared in the outer block, where the
    // declaration is definite on every path.
    let declared_in = discards.first()?.1?;
    discards
        .iter()
        .skip(1)
        .find(|(_, owner)| *owner != Some(declared_in))
        .map(|(span, _)| (*span, declared_in))
}

impl<'a, 'u> Planner<'a, 'u> {
    fn new(
        unit: &'u Unit<'u>,
        catalog: &'a HostApiCatalog,
        profile: &'a Profile,
        max_roots: u32,
    ) -> Self {
        Self {
            unit,
            catalog,
            profile,
            budget: Budget {
                source_bytes: unit.source_len(),
                ..Budget::default()
            },
            bindings: Vec::new(),
            sites: Vec::new(),
            calls: Vec::new(),
            scopes: Vec::new(),
            block_depth: 0,
            if_depth: 0,
            loop_seen: None,
            allow_typed_table_reads: false,
            ordinary_chunk: false,
            pack_seen: false,
            max_roots,
            ignored_slot_charged: false,
            safepoint_alloc: None,
            scalar_control_for: false,
        }
    }

    fn into_draft(self, chunk: BlockPlan) -> PlanDraft<'u> {
        PlanDraft {
            profile_id: self.profile.id,
            caps: self.profile.caps,
            chunk,
            bindings: self.bindings,
            sites: self.sites,
            calls: self.calls,
            budget: self.budget,
            positions: self.unit.positions.clone(),
            unit: self.unit,
            #[cfg(test)]
            target_overrides: Vec::new(),
        }
    }

    fn err(&self, span: ast::Span, kind: PlanErrorKind) -> PlanError {
        error(self.unit, Phase::Plan, span, kind)
    }

    fn unsupported_stmt(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedStatement { shape })
    }

    fn unsupported_expr(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedExpression { shape })
    }

    fn unsupported_call(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedCall { shape })
    }

    fn unsupported_target(&self, span: ast::Span, shape: &'static str) -> PlanError {
        self.err(span, PlanErrorKind::UnsupportedTarget { shape })
    }

    fn add_ast(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget.add_ast(self.profile.caps, span, self.unit)
    }

    fn add_plan_node(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget
            .add_plan_node(self.profile.caps, span, self.unit)
    }

    fn add_instruction(&mut self, span: ast::Span) -> Result<(), PlanError> {
        self.budget
            .add_instruction(self.profile.caps, span, self.unit)
    }

    fn charge_ignored_slot(&mut self, span: ast::Span) -> Result<(), PlanError> {
        if self.ignored_slot_charged {
            return Ok(());
        }
        self.ignored_slot_charged = true;
        self.budget.add_local(self.profile.caps, span, self.unit)
    }

    fn push_call(
        &mut self,
        span: ast::Span,
        origin: HostOrigin,
        target: HostTarget,
    ) -> Result<HostCallId, PlanError> {
        let position = diagnostic_position(self.unit, span);
        self.budget
            .add_host_call(self.profile.caps, span, self.unit)?;
        let id = u32::try_from(self.calls.len()).unwrap_or(u32::MAX);
        self.calls.push(HostCallPlan {
            id,
            span,
            line: position.line,
            column: position.column,
            origin,
            target,
        });
        Ok(id)
    }

    fn compiler_call(&mut self, op: CompilerOp, span: ast::Span) -> Result<HostCallId, PlanError> {
        let Some(spec) = self.profile.compiler_op(op) else {
            return Err(self.err(
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: op.name().to_string(),
                },
            ));
        };
        let position = diagnostic_position(self.unit, span);
        let target = resolve_target(self.catalog, self.profile, spec.name, span, position)?;
        self.push_call(span, HostOrigin::Compiler(op), target)
    }

    /// Resolves one private exact target and records its checked call. The
    /// target name must still be present in this profile's exact specs, and
    /// the origin is the seal's own, never a reversed reading of an existing
    /// call record.
    fn compiler_call_named(
        &mut self,
        origin: HostOrigin,
        name: &'static str,
        span: ast::Span,
    ) -> Result<HostCallId, PlanError> {
        let Some(spec) = self.profile.target_spec(name) else {
            return Err(self.err(
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: name.to_string(),
                },
            ));
        };
        let position = diagnostic_position(self.unit, span);
        let target = resolve_target(self.catalog, self.profile, spec.name, span, position)?;
        self.push_call(span, origin, target)
    }

    fn plan_block(&mut self, block: &ast::Block, top: bool) -> Result<BlockPlan, PlanError> {
        self.scopes.push(Vec::new());
        let mut stmts = Vec::with_capacity(block.stmts.len());
        let last = block.stmts.len().saturating_sub(1);
        for (index, stmt) in block.stmts.iter().enumerate() {
            let planned = if self.ordinary_chunk && top {
                self.plan_stmt_with_prefix(stmt, top, index == last, &stmts)?
            } else {
                self.plan_stmt(stmt, top, index == last)?
            };
            stmts.push(planned);
        }
        self.scopes.pop();
        Ok(BlockPlan {
            span: block.span,
            stmts,
        })
    }

    fn plan_stmt(
        &mut self,
        stmt: &ast::Stmt,
        top: bool,
        is_last: bool,
    ) -> Result<PlanStmt, PlanError> {
        self.plan_stmt_with_prefix(stmt, top, is_last, &[])
    }

    fn plan_stmt_with_prefix(
        &mut self,
        stmt: &ast::Stmt,
        top: bool,
        is_last: bool,
        prefix: &[PlanStmt],
    ) -> Result<PlanStmt, PlanError> {
        let span = stmt_span(stmt);
        self.add_ast(span)?;
        match stmt {
            ast::Stmt::Empty { span } => {
                self.add_plan_node(*span)?;
                Ok(PlanStmt::Skipped {
                    span: *span,
                    reason: SkipReason::EmptyStatement,
                })
            }
            ast::Stmt::Local {
                span,
                names,
                values,
            } => {
                if self.ordinary_chunk
                    && top
                    && let [expr] = values.exprs.as_slice()
                    && let Some(destinations) = unpack::destinations(names)
                    && unpack::syntax(expr).is_some()
                {
                    return unpack::plan_multi(self, expr, *span, top, prefix, destinations);
                }
                if names.len() != 1 || values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "local declaration width"));
                }
                let name = &names[0];
                // A const local is still refused at its declaration, except when
                // every use is a factor of a same-operator product initializer.
                // That product then refuses the operand at the use span.
                // Addition, subtraction, and every other use keep this refusal.
                if name.const_binding && !const_local_only_product_operand(self.unit, &name.name) {
                    return Err(self.unsupported_stmt(name.name.span, "const local"));
                }
                let initializer = &values.exprs[0];
                let value = match initializer {
                    _ if self.ordinary_chunk
                        && top
                        && next_snapshot(self.unit)
                            .is_some_and(|snapshot| snapshot.initializer == initializer.span()) =>
                    {
                        let (span, lhs, nil_span) = nil_comparison(initializer)
                            .expect("snapshot proof requires a nil comparison");
                        self.plan_next_comparison(
                            span,
                            lhs,
                            nil_span,
                            SiteOrigin::LocalNilComparison,
                        )?
                    }
                    ast::Expr::Table { span, fields } if !fields.is_empty() => {
                        if self.safepoint_alloc == Some(*span) {
                            self.plan_private_numeric_list(*span, fields)?
                        } else {
                            self.plan_numeric_list(*span, fields)?
                        }
                    }
                    _ if self.ordinary_chunk && pack::syntax(initializer).is_some() => {
                        pack::plan(self, initializer, top)?
                    }
                    _ if self.ordinary_chunk && unpack::syntax(initializer).is_some() => {
                        unpack::plan(self, initializer, *span, top, prefix)?
                    }
                    _ if self.ordinary_chunk
                        && top
                        && rawlen_literal_syntax(initializer).is_some_and(|(callee, _, _)| {
                            uses_implicit_root_env(self.unit, callee)
                        }) =>
                    {
                        self.plan_call_expr(initializer, SiteOrigin::LocalInitializer)?
                    }
                    // A non-decimal initialiser is not a value. Plan the token
                    // only when a numeric-for bound names this local, so the
                    // bound proof can refuse the spelling at the bound. The
                    // proof rejects every non-canonical initialiser, and a
                    // local that is not a bound keeps `plan_value`'s refusal.
                    ast::Expr::Number { span, kind, .. }
                        if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float)
                            && numeric_for_bound_decl(self.unit, &name.name) =>
                    {
                        self.add_ast(*span)?;
                        self.add_plan_node(*span)?;
                        ExprPlan::Number {
                            span: *span,
                            value: 0.0,
                        }
                    }
                    _ => self.plan_local_initializer(initializer)?,
                };
                self.add_plan_node(*span)?;
                let kind = binding_kind_for(&value, &self.sites).ok_or_else(|| {
                    // No planner admission reaches here: `plan_local_initializer`
                    // refuses every non-fresh shape first. The refusal exists so
                    // that widening the initializer set, or a forged draft, gets
                    // a diagnostic instead of the `unreachable!` this used to be.
                    self.unsupported_expr(value.span(), non_fresh_initializer(&value))
                })?;
                let binding =
                    self.declare_binding(&name.name, kind, resolve::BindingKind::Local)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Local {
                    span: *span,
                    binding,
                    value,
                })
            }
            ast::Stmt::Assign {
                span,
                targets,
                values,
            } => {
                if targets.len() != 1 || values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "assignment width"));
                }
                // Concatenation is refused in an assignment regardless of the target.
                let rhs = &values.exprs[0];
                self.reject_concat_position(rhs)?;
                let target = self.plan_target(&targets[0])?;
                if let TargetPlan::Name {
                    span: name_span,
                    binding,
                } = &target
                {
                    return self.plan_set_local(*span, *name_span, *binding, rhs);
                }
                // The receiver first: `set_edge` checks the table before it
                // reads the key or the value, so a scalar receiver is the shape
                // to name. This is the planning half of the rule the
                // validation walk re-derives from the draft. A name target has
                // no receiver and returned above, so this one is a table write.
                let receiver = target
                    .receiver()
                    .expect("a non-name assignment target carries a receiver");
                if let Some(shape) =
                    receiver_refusal(&self.bindings, receiver, TablePosition::WriteReceiver)
                {
                    return Err(self.unsupported_target(receiver.span(), shape));
                }
                // The key is dispatched by value, so it is judged by class in
                // both walks. The refusal lands on the key's own span, not the
                // target's.
                if let TargetPlan::Index { key, .. } = &target
                    && let Some(shape) = index_key_refusal(&self.bindings, key)
                {
                    return Err(self.unsupported_target(key.span(), shape));
                }
                let (value, op) = if self.userdata_binding(rhs).is_some() {
                    if !is_numeric_target(&self.bindings, &target) {
                        return Err(self.unsupported_target(
                            target.span(),
                            "userdata store requires a numeric literal key",
                        ));
                    }
                    (
                        self.plan_userdata_local(rhs)?,
                        CompilerOp::SetNumberUserdata,
                    )
                } else {
                    (self.plan_value(rhs)?, CompilerOp::SetEdge)
                };
                // Refuse the write forms `host_owner::set_edge` would fault on
                // while the shape can still be named. `validate_block_exprs`
                // re-derives the same rule from the draft.
                if let Some(shape) = edge_value_refusal(&self.bindings, &target, &value) {
                    return Err(self.unsupported_target(target.span(), shape));
                }
                if let TargetPlan::Index { key, .. } = &target
                    && let Some(shape) = object_key_value_refusal(&self.bindings, key, &value)
                {
                    return Err(self.unsupported_expr(value.span(), shape));
                }
                self.add_plan_node(*span)?;
                self.charge_ignored_slot(*span)?;
                let edge = self.compiler_call(op, target.span())?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Assign {
                    span: *span,
                    target,
                    value,
                    edge,
                })
            }
            ast::Stmt::Call { span, call } => {
                let call_expr = self.plan_call_expr(call, SiteOrigin::CallStatement)?;
                self.add_plan_node(*span)?;
                self.charge_ignored_slot(*span)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Call {
                    span: *span,
                    call: call_expr,
                })
            }
            ast::Stmt::Return { span, values } => {
                if self.if_depth > 0 {
                    // A return would need an exit path out of the branch that
                    // certification does not model yet.
                    return Err(self.unsupported_stmt(*span, "return inside if"));
                }
                if !top || self.block_depth != 0 {
                    return Err(self.unsupported_stmt(*span, "return inside do"));
                }
                if !is_last {
                    return Err(self.unsupported_stmt(*span, "return with following statement"));
                }
                if values.exprs.len() != 1 {
                    return Err(self.unsupported_stmt(*span, "return width"));
                }
                let value = self.plan_return_value(&values.exprs[0])?;
                if is_count_return(&value, &self.sites) {
                    self.budget.add_local(self.profile.caps, *span, self.unit)?;
                    self.add_instruction(*span)?;
                }
                self.add_plan_node(*span)?;
                self.add_instruction(*span)?;
                let finish = self.compiler_call(CompilerOp::ReturnScalar, *span)?;
                Ok(PlanStmt::Return {
                    span: *span,
                    value,
                    finish,
                })
            }
            ast::Stmt::Do { span, body } => {
                self.add_plan_node(*span)?;
                self.block_depth += 1;
                if self.block_depth > self.profile.caps.blocks {
                    return Err(cap_error(
                        self.unit,
                        "blocks",
                        self.block_depth,
                        self.profile.caps.blocks,
                        *span,
                    ));
                }
                self.budget.add_block(self.profile.caps, *span, self.unit)?;
                let block = self.plan_block(body, false)?;
                self.block_depth -= 1;
                Ok(PlanStmt::Do { span: *span, block })
            }
            ast::Stmt::Function { span, name, .. } => {
                if let ([first], None) = (name.segments.as_slice(), &name.method) {
                    match self
                        .unit
                        .use_at(first.span)
                        .and_then(|use_site| use_site.binding)
                    {
                        Some(_) => {
                            return Err(self.unsupported_stmt(
                                *span,
                                "function declaration assigning a local",
                            ));
                        }
                        None => {
                            let spelling = String::from_utf8_lossy(&first.bytes).into_owned();
                            if self.profile.is_builtin_spelling(&spelling) {
                                return Err(
                                    self.err(first.span, PlanErrorKind::BuiltinWrite { spelling })
                                );
                            }
                        }
                    }
                }
                Err(self.unsupported_stmt(*span, "function declaration"))
            }
            ast::Stmt::While { span, cond, body } => {
                if !top {
                    return Err(self.unsupported_stmt(*span, "while must be at chunk top level"));
                }
                if let Some(previous) = self.loop_seen.replace(LoopKind::While) {
                    return Err(
                        self.unsupported_stmt(*span, LoopKind::While.quota_refusal(previous))
                    );
                }
                if let Some(index) = number_read::index_in_value(cond) {
                    return Err(self.unsupported_expr(index, number_read::POSITION));
                }
                self.reject_concat_position(cond)?;
                // `<` stays the original arm. `>` is the descending form. Every
                // other condition, including `<=` and `>=`, keeps this refusal
                // and the condition span.
                let descending = greater_than_comparison(cond);
                let Some((cond_span, lhs, rhs)) = less_than_comparison(cond).or(descending) else {
                    return Err(self.unsupported_expr(cond.span(), WHILE_CONDITION_SHAPE));
                };
                if !matches!(lhs, ast::Expr::Name { .. })
                    || self
                        .unit
                        .use_at(lhs.span())
                        .and_then(|site| site.binding)
                        .is_none()
                {
                    return Err(self.unsupported_expr(lhs.span(), WHILE_COUNTER_SHAPE));
                }
                if decimal_loop_integer(self.unit, rhs.span()).is_none() {
                    return Err(self.unsupported_expr(rhs.span(), WHILE_LIMIT_SHAPE));
                }
                self.add_plan_node(*span)?;
                let cond = if descending.is_some() {
                    self.plan_numeric_gt(cond_span, lhs, rhs)?
                } else {
                    self.plan_numeric_lt(cond_span, lhs, rhs)?
                };
                if body.stmts.is_empty() {
                    return Err(self.unsupported_stmt(*span, WHILE_BODY_SHAPE));
                }
                for stmt in &body.stmts {
                    let ast::Stmt::Assign {
                        targets, values, ..
                    } = stmt
                    else {
                        return Err(
                            self.unsupported_stmt(stmt_span(stmt), while_body_refusal(stmt))
                        );
                    };
                    let ([target], [_]) = (targets.as_slice(), values.exprs.as_slice()) else {
                        return Err(self
                            .unsupported_stmt(stmt_span(stmt), "assignment width in while body"));
                    };
                    if !matches!(
                        target,
                        ast::AssignTarget::Name(_) | ast::AssignTarget::Index { .. }
                    ) {
                        return Err(
                            self.unsupported_target(target.span(), "field target in while body")
                        );
                    }
                    if let Some(span) = if descending.is_some() {
                        decrement_walks_away_from_bound(self.unit, lhs, stmt)
                    } else {
                        step_walks_away_from_bound(self.unit, lhs, stmt)
                    } {
                        return Err(self.unsupported_expr(span, WHILE_STEP_SHAPE));
                    }
                }
                self.budget.add_block(self.profile.caps, *span, self.unit)?;
                let body = self.plan_block(body, false)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::While {
                    span: *span,
                    cond,
                    body,
                })
            }
            ast::Stmt::Repeat { span, .. } => Err(self.unsupported_stmt(*span, "repeat")),
            ast::Stmt::If {
                span,
                arms,
                else_body,
            } => {
                let [arm] = arms.as_slice() else {
                    return Err(self.unsupported_stmt(*span, "if with elseif"));
                };
                if self.if_depth > 0 {
                    return Err(self.unsupported_stmt(*span, "nested if"));
                }
                if let Some(else_body) = else_body {
                    if self.scalar_control_for {
                        // A scalar-control numeric-for body replaces the generic
                        // two-arm statement matrix with the stricter scalar
                        // recursion. It is a second proof over the same arms,
                        // not an escape from the arm-count/condition checks.
                        check_scalar_control_block(self.unit, &arm.body, Phase::Plan)?;
                        check_scalar_control_block(self.unit, else_body, Phase::Plan)?;
                    } else {
                        check_two_arm_statements(self.unit, &arm.body, else_body, Phase::Plan)?;
                    }
                }
                self.add_plan_node(*span)?;
                // Plan the condition before the body's scope opens: the
                // condition's operands belong to the enclosing block, and
                // `plan_block` pushes a fresh scope for the body.
                let cond = self.plan_if_condition(&arm.cond)?;
                self.block_depth += 1;
                if self.block_depth > self.profile.caps.blocks {
                    return Err(cap_error(
                        self.unit,
                        "blocks",
                        self.block_depth,
                        self.profile.caps.blocks,
                        *span,
                    ));
                }
                self.if_depth += 1;
                let body = self.plan_if_block(&arm.body, *span)?;
                let else_body = else_body
                    .as_ref()
                    .map(|arm| self.plan_if_block(arm, arm.span))
                    .transpose()?;
                self.if_depth -= 1;
                self.block_depth -= 1;
                self.add_instruction(*span)?;
                Ok(PlanStmt::If {
                    span: *span,
                    cond,
                    body,
                    else_body,
                })
            }
            ast::Stmt::NumericFor {
                span,
                name,
                start,
                limit,
                step,
                body,
            } => {
                if !top {
                    return Err(
                        self.unsupported_stmt(*span, "numeric for must be at chunk top level")
                    );
                }
                if let Some(previous) = self.loop_seen.replace(LoopKind::NumericFor) {
                    return Err(
                        self.unsupported_stmt(*span, LoopKind::NumericFor.quota_refusal(previous))
                    );
                }
                self.add_plan_node(*span)?;
                let start = self.plan_for_literal(start, false)?;
                let limit = self.plan_for_limit(limit)?;
                let step = step
                    .as_ref()
                    .map(|expr| self.plan_for_literal(expr, true))
                    .transpose()?;
                self.add_ast(name.span)?;
                self.add_plan_node(name.span)?;
                self.budget.add_block(self.profile.caps, *span, self.unit)?;
                self.scopes.push(Vec::new());
                let binding = self.declare_binding(
                    name,
                    BindingKindPlan::ScalarLocal(ScalarClass::Number),
                    resolve::BindingKind::ForIndex,
                )?;
                // Lua 5.2 and 5.4 close the visible index's upvalue before the
                // back edge. Pinned Core shares one capture cell per frame slot,
                // so closures would read the final value instead of their own
                // iteration's value. Check before rejecting enclosing shapes.
                let resolution = self.unit.resolution();
                let owner = resolution.bindings[binding].function_id;
                if let Some(site) = resolution
                    .uses
                    .iter()
                    .find(|site| site.binding == Some(binding) && site.function_id != owner)
                {
                    return Err(
                        self.unsupported_expr(site.span, "numeric for index cannot be captured")
                    );
                }
                let scalar_control = body_needs_scalar_control(body);
                if scalar_control {
                    check_scalar_control_block(self.unit, body, Phase::Plan)?;
                } else {
                    for stmt in &body.stmts {
                        check_numeric_for_body(self.unit, stmt, Phase::Plan)?;
                    }
                }
                let previous = std::mem::replace(&mut self.scalar_control_for, scalar_control);
                let planned_body = self.plan_block(body, false);
                self.scalar_control_for = previous;
                let body = planned_body?;
                self.scopes.pop();
                // One extra local for the hidden counter. Count its init and
                // post, the native loop, and the visible index copy once each.
                self.budget.add_local(self.profile.caps, *span, self.unit)?;
                for _ in 0..NUMERIC_FOR_INSTRUCTIONS {
                    self.add_instruction(*span)?;
                }
                Ok(PlanStmt::NumericFor {
                    span: *span,
                    binding,
                    start,
                    limit,
                    step,
                    body,
                    ipairs: None,
                })
            }
            ast::Stmt::GenericFor {
                span,
                names,
                iters,
                body,
            } => {
                if !top || self.loop_seen.is_some() {
                    return Err(self.unsupported_stmt(*span, "generic for"));
                }
                if self.ordinary_chunk
                    && let Some(source) = pairs_sum::prove(self.unit, stmt)
                {
                    self.loop_seen = Some(LoopKind::PairsSum);
                    self.add_plan_node(*span)?;
                    self.budget.add_block(self.profile.caps, *span, self.unit)?;
                    let mut nodes = Vec::new();
                    source.ledger(&mut nodes);
                    for (_, span) in nodes {
                        self.add_ast(span)?;
                        self.add_plan_node(span)?;
                    }
                    self.scopes.push(Vec::new());
                    for name in names {
                        self.declare_binding(
                            name,
                            BindingKindPlan::ScalarLocal(ScalarClass::Number),
                            resolve::BindingKind::ForIndex,
                        )?;
                    }
                    self.scopes.pop();
                    let mut calls = Vec::with_capacity(source.keys.len());
                    for _ in &source.keys {
                        self.budget.add_call_site(
                            self.profile.caps,
                            source.iterator_span,
                            self.unit,
                        )?;
                        calls.push(
                            self.compiler_call(CompilerOp::ReadNumber, source.iterator_span)?,
                        );
                        self.add_instruction(*span)?;
                    }
                    return Ok(PlanStmt::PairsSum {
                        span: *span,
                        traversal: Box::new(pairs_sum::PairsSum { source, calls }),
                    });
                }
                let [index_name, value_name] = names.as_slice() else {
                    return Err(self.unsupported_stmt(*span, "generic for"));
                };
                let Some(source) = prove_ipairs_source(self.unit, *span, names, iters, body) else {
                    return Err(self.unsupported_stmt(*span, "generic for"));
                };
                if !self
                    .bindings
                    .get(source.table_binding)
                    .is_some_and(|binding| binding.kind == BindingKindPlan::TableLocal)
                {
                    return Err(self.unsupported_stmt(*span, "generic for"));
                }
                self.loop_seen = Some(LoopKind::NumericFor);
                self.add_plan_node(*span)?;
                for name in names {
                    self.add_ast(name.span)?;
                    self.add_plan_node(name.span)?;
                }
                for iterator in &iters.exprs {
                    let mut nodes = Vec::new();
                    ast_expr_shape(iterator, &mut nodes);
                    for (_, node_span) in nodes {
                        self.add_ast(node_span)?;
                        self.add_plan_node(node_span)?;
                    }
                }
                self.budget.add_block(self.profile.caps, *span, self.unit)?;
                self.scopes.push(Vec::new());
                let binding = self.declare_binding(
                    index_name,
                    BindingKindPlan::ScalarLocal(ScalarClass::Number),
                    resolve::BindingKind::ForIndex,
                )?;
                let value_binding = self.declare_binding(
                    value_name,
                    BindingKindPlan::ScalarLocal(ScalarClass::Number),
                    resolve::BindingKind::ForIndex,
                )?;
                if binding != source.index_binding || value_binding != source.value_binding {
                    return Err(self.unsupported_stmt(*span, "generic for"));
                }
                for loop_binding in [binding, value_binding] {
                    let owner = self.unit.resolution().bindings[loop_binding].function_id;
                    if let Some(site) = self.unit.resolution().uses.iter().find(|site| {
                        site.binding == Some(loop_binding) && site.function_id != owner
                    }) {
                        return Err(self.unsupported_expr(
                            site.span,
                            "generic for variable cannot be captured",
                        ));
                    }
                }
                for stmt in &body.stmts {
                    check_numeric_for_body(self.unit, stmt, Phase::Plan)?;
                }
                self.budget
                    .add_call_site(self.profile.caps, source.iterator_span, self.unit)?;
                let read_call = self.compiler_call(CompilerOp::ReadNumber, source.iterator_span)?;
                let body = self.plan_block(body, false)?;
                self.scopes.pop();
                self.budget.add_local(self.profile.caps, *span, self.unit)?;
                for _ in 0..NUMERIC_FOR_INSTRUCTIONS + 1 {
                    self.add_instruction(*span)?;
                }
                Ok(PlanStmt::NumericFor {
                    span: *span,
                    binding,
                    start: ExprPlan::Number {
                        span: source.iterator_span,
                        value: 1.0,
                    },
                    limit: ExprPlan::Number {
                        span: source.iterator_span,
                        value: f64::from(source.limit),
                    },
                    step: None,
                    body,
                    ipairs: Some(Box::new(IpairsPlan {
                        empty_metatable: source.empty_metatable,
                        table_binding: source.table_binding,
                        value_binding,
                        iterator_span: source.iterator_span,
                        callee_span: source.callee_span,
                        receiver_span: source.receiver_span,
                        read_call,
                        limit: source.limit,
                    })),
                })
            }
            ast::Stmt::LocalFunction { span, .. } => {
                Err(self.unsupported_stmt(*span, "local function"))
            }
            ast::Stmt::CompoundAssign { span, .. } => {
                Err(self.unsupported_stmt(*span, "compound assignment"))
            }
            ast::Stmt::Label { span, .. } => Err(self.unsupported_stmt(*span, "label")),
            ast::Stmt::Goto { span, .. } => Err(self.unsupported_stmt(*span, "goto")),
            ast::Stmt::Break { span } => {
                if !self.scalar_control_for {
                    return Err(self.unsupported_stmt(*span, "break"));
                }
                self.add_plan_node(*span)?;
                self.add_instruction(*span)?;
                Ok(PlanStmt::Break { span: *span })
            }
            ast::Stmt::Continue { .. } => Err(self.unsupported_stmt(span, "continue")),
        }
    }

    fn plan_if_block(
        &mut self,
        body: &ast::Block,
        cap_span: ast::Span,
    ) -> Result<BlockPlan, PlanError> {
        // Each arm is charged once, even when empty. Its statements charge
        // their own instructions, independently of the sibling arm.
        self.budget
            .add_block(self.profile.caps, cap_span, self.unit)?;
        self.plan_block(body, false)
    }

    fn plan_for_limit(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        if matches!(expr, ast::Expr::SuffixChain { base, .. }
            if matches!(base.as_ref(), ast::Expr::Name { name, .. } if name.bytes == b"rawlen"))
        {
            let limit = self.plan_call_expr(expr, SiteOrigin::ForLimit)?;
            self.budget
                .add_local(self.profile.caps, expr.span(), self.unit)?;
            self.add_instruction(expr.span())?;
            Ok(limit)
        } else {
            self.plan_for_literal(expr, false)
        }
    }

    fn plan_for_literal(&mut self, expr: &ast::Expr, step: bool) -> Result<ExprPlan, PlanError> {
        self.reject_concat_position(expr)?;
        let span = expr.span();
        // A numeric local is planned as a name. The bound proof accepts it
        // only when the initialiser is a proven constant; emission later
        // lowers that name to the constant. A step name stays a step refusal.
        if !step
            && let ast::Expr::Name { name, .. } = expr
            && self.numeric_local_bound(span)
        {
            return self.plan_local_name(span, name);
        }
        let value = number_read::decimal_key(expr).ok_or_else(|| {
            self.unsupported_expr(
                span,
                if step {
                    FOR_STEP_SHAPE
                } else {
                    FOR_BOUND_SHAPE
                },
            )
        })?;
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::Number { span, value })
    }

    fn numeric_local_bound(&self, span: ast::Span) -> bool {
        let Some(use_site) = self.unit.use_at(span) else {
            return false;
        };
        let Some(binding) = use_site.binding else {
            return false;
        };
        use_site.function_id == 0
            && binding < self.bindings.len()
            && matches!(
                self.bindings[binding].kind,
                BindingKindPlan::ScalarLocal(ScalarClass::Number)
            )
    }

    /// Only local initializers and number-local rebindings use this path;
    /// `plan_value` does not admit arithmetic into table values or keys.
    /// The plan keeps the operator and its operands distinct for the seal.
    fn plan_number_value(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::Number { .. } => self.plan_value(expr),
            ast::Expr::BinaryChain { span, base, steps } => {
                // A longer chain has no prefix span to put an operator node at,
                // so it is refused rather than regrouped. Inventing a span for
                // `1 + 2` inside `1 + 2 + 3` would break span uniqueness.
                let [ast::BinStep { op, expr: rhs }] = steps.as_slice() else {
                    return Err(
                        self.unsupported_expr(*span, "binary chain with more than one operator")
                    );
                };
                let build = match op {
                    ast::BinOp::Add => |span, lhs, rhs| ExprPlan::BinaryAdd { span, lhs, rhs },
                    ast::BinOp::Sub => |span, lhs, rhs| ExprPlan::BinarySub { span, lhs, rhs },
                    _ => {
                        return Err(self.unsupported_expr(
                            *span,
                            "binary chain operator is not addition or subtraction",
                        ));
                    }
                };
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                let lhs = Box::new(self.plan_number_operand(base)?);
                let rhs = Box::new(self.plan_number_operand(rhs)?);
                Ok(build(*span, lhs, rhs))
            }
            // The right-associative spine (`^`, `..`) spends a syntax level per
            // operator, so it is not a `BinaryChain` and cannot share the chain
            // refusal. It keeps its own name here.
            ast::Expr::Binary { span, .. } => {
                Err(self.unsupported_expr(*span, "right-associative binary operator"))
            }
            other => Err(self.unsupported_expr(
                other.span(),
                "number initializer is not a decimal number literal or an arithmetic operator",
            )),
        }
    }

    /// Plan an operand of `+`, `-`, or `<`, refusing every other
    /// expression at its own span with the class it carries.
    ///
    /// A `String` operand is the one that matters most: Core's
    /// `binary_add_op` has a `(String, String)` arm that concatenates, so
    /// `"1" + "2"` would produce `"12"` where Lua produces 3. That is worse
    /// than a type error because it succeeds with a wrong value. A userdata
    /// local is refused too: the emitter would turn its handle into
    /// `Expr::Float` and this subset must not leak that identity.
    fn plan_number_operand(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        if let Some(index) = number_read::index_in_value(expr) {
            return Err(self.unsupported_expr(index, number_read::POSITION));
        }
        match expr {
            ast::Expr::Number { .. } => self.plan_value(expr),
            ast::Expr::Name { span, name } => {
                let Some(use_site) = self.unit.use_at(*span) else {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::ForeignBinding {
                            binding: usize::MAX,
                        },
                    ));
                };
                let Some(binding) = use_site.binding else {
                    return Err(self.unsupported_expr(*span, "number operand is a global name"));
                };
                if use_site.function_id != 0 {
                    return Err(self.unsupported_expr(*span, "number operand is a captured name"));
                }
                let Some(local) = self.bindings.get(binding) else {
                    return Err(self.err(*span, PlanErrorKind::ForeignBinding { binding }));
                };
                match local.kind {
                    BindingKindPlan::ScalarLocal(ScalarClass::Number) => {
                        self.plan_local_name(*span, name)
                    }
                    BindingKindPlan::ScalarLocal(ScalarClass::String)
                    | BindingKindPlan::ProvenStringLocal => {
                        Err(self.unsupported_expr(*span, "number operand is a string local"))
                    }
                    BindingKindPlan::ScalarLocal(ScalarClass::Bool) => {
                        Err(self.unsupported_expr(*span, "number operand is a boolean local"))
                    }
                    BindingKindPlan::ScalarLocal(ScalarClass::Nil) => {
                        Err(self.unsupported_expr(*span, "number operand is a nil local"))
                    }
                    BindingKindPlan::TableLocal => {
                        Err(self.unsupported_expr(*span, "number operand is a table local"))
                    }
                    BindingKindPlan::UserdataLocal => {
                        Err(self.unsupported_expr(*span, "number operand is a userdata local"))
                    }
                }
            }
            ast::Expr::String { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a string"))
            }
            ast::Expr::Bool { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a boolean"))
            }
            ast::Expr::Nil { span } => Err(self.unsupported_expr(*span, "number operand is nil")),
            ast::Expr::Table { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a table constructor"))
            }
            ast::Expr::Paren { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a parenthesized expression"))
            }
            ast::Expr::Unary { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a unary expression"))
            }
            ast::Expr::Binary { span, .. } | ast::Expr::BinaryChain { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a nested binary expression"))
            }
            ast::Expr::SuffixChain { span, steps, .. } => {
                let shape = match steps.last() {
                    Some(ast::Suffix::Call { .. } | ast::Suffix::Method { .. }) => {
                        "number operand is a call"
                    }
                    Some(ast::Suffix::Field { .. }) => "number operand is a field expression",
                    _ => "number operand is an index",
                };
                Err(self.unsupported_expr(*span, shape))
            }
            ast::Expr::Ternary { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a conditional expression"))
            }
            ast::Expr::Vararg { span } => {
                Err(self.unsupported_expr(*span, "number operand is a vararg"))
            }
            ast::Expr::Function { span, .. } | ast::Expr::ShortFunction { span, .. } => {
                Err(self.unsupported_expr(*span, "number operand is a function"))
            }
        }
    }

    fn plan_number_read(&mut self, expr: &ast::Expr) -> Result<Option<ExprPlan>, PlanError> {
        let Some((base, key)) = number_read::index(expr) else {
            if let Some(index) = number_read::index_in_value(expr) {
                return Err(self.unsupported_expr(index, number_read::POSITION));
            }
            return Ok(None);
        };
        let span = expr.span();
        if !self.allow_typed_table_reads {
            return Err(self.unsupported_expr(span, number_read::POSITION));
        }
        let ast::Expr::Name {
            span: name_span,
            name,
        } = base
        else {
            return Err(self.unsupported_expr(span, number_read::RECEIVER));
        };
        if !self
            .unit
            .use_at(*name_span)
            .and_then(|site| site.binding)
            .is_some_and(|id| {
                self.bindings
                    .get(id)
                    .is_some_and(|binding| binding.kind.is_table())
            })
        {
            return Err(self.unsupported_expr(span, number_read::RECEIVER));
        }
        let value = number_read::decimal_key(key)
            .ok_or_else(|| self.unsupported_expr(span, number_read::KEY))?;
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        let table = Box::new(self.plan_local_name(*name_span, name)?);
        self.add_ast(key.span())?;
        self.add_plan_node(key.span())?;
        let key = Box::new(ExprPlan::Number {
            span: key.span(),
            value,
        });
        self.budget
            .add_call_site(self.profile.caps, span, self.unit)?;
        let call = self.compiler_call(CompilerOp::ReadNumber, span)?;
        Ok(Some(ExprPlan::ReadNumber {
            span,
            table,
            key,
            call,
        }))
    }

    fn plan_named_number_read(&mut self, expr: &ast::Expr) -> Result<Option<ExprPlan>, PlanError> {
        let Some((
            ast::Expr::Name {
                span: receiver_span,
                name: receiver,
            },
            field,
        )) = number_read::field(expr)
        else {
            return Ok(None);
        };
        let span = expr.span();
        if !self.ordinary_chunk {
            return Err(self.unsupported_expr(span, number_read::NAMED_POSITION));
        }
        let name = std::str::from_utf8(&field.bytes)
            .ok()
            .filter(|name| !name.starts_with("__"))
            .ok_or_else(|| self.unsupported_expr(span, number_read::NAMED_KEY))?;
        if !self
            .unit
            .use_at(*receiver_span)
            .and_then(|site| site.binding)
            .and_then(|binding| self.bindings.get(binding))
            .is_some_and(|binding| binding.kind.is_table())
        {
            return Err(self.unsupported_expr(span, number_read::NAMED_RECEIVER));
        }
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        let table = Box::new(self.plan_local_name(*receiver_span, receiver)?);
        self.budget
            .add_call_site(self.profile.caps, span, self.unit)?;
        let call = self.compiler_call(CompilerOp::ReadNamedNumber, span)?;
        Ok(Some(ExprPlan::ReadNamedNumber {
            span,
            table,
            name: name.into(),
            call,
        }))
    }

    fn reject_concat_position(&self, expr: &ast::Expr) -> Result<(), PlanError> {
        if matches!(
            expr,
            ast::Expr::Binary {
                op: ast::BinOp::Concat,
                ..
            }
        ) {
            return Err(self.unsupported_expr(expr.span(), CONCAT_POSITION));
        }
        Ok(())
    }

    fn plan_concat(&mut self, expr: &ast::Expr) -> Result<Option<ExprPlan>, PlanError> {
        let ast::Expr::Binary {
            span,
            op: ast::BinOp::Concat,
            left,
            right,
        } = expr
        else {
            return Ok(None);
        };
        let operand = |planner: &mut Self, expr: &ast::Expr| {
            let class = match expr {
                ast::Expr::Paren { .. } => {
                    return Err(planner.unsupported_expr(expr.span(), CONCAT_PARENTHESIZED));
                }
                ast::Expr::Binary {
                    op: ast::BinOp::Concat,
                    ..
                } => {
                    return Err(planner.unsupported_expr(expr.span(), CONCAT_CHAIN));
                }
                ast::Expr::String { .. } => Some(ExprClass::String),
                ast::Expr::Number { .. } => Some(ExprClass::Number),
                ast::Expr::Name { span, .. } => planner
                    .unit
                    .use_at(*span)
                    .and_then(|site| site.binding)
                    .and_then(|binding| local_expr_class(&planner.bindings, binding)),
                _ => None,
            };
            match class {
                Some(ExprClass::String) => planner.plan_value(expr).map(Box::new),
                Some(ExprClass::Number) => {
                    Err(planner.unsupported_expr(expr.span(), CONCAT_NUMBER))
                }
                _ => Err(planner.unsupported_expr(expr.span(), CONCAT_OPERAND)),
            }
        };
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        let lhs = operand(self, left)?;
        let rhs = operand(self, right)?;
        let call = self.compiler_call(CompilerOp::ConcatStrings, *span)?;
        Ok(Some(ExprPlan::ConcatStrings {
            span: *span,
            lhs,
            rhs,
            call,
        }))
    }

    /// Admit a same-operator `*` or `/` chain of two or three factors, or
    /// refuse a product-shaped chain at the offending span.
    ///
    /// `None` leaves the chain to [`Self::plan_number_value`], which still owns
    /// addition, subtraction, modulo, exponentiation, and an all-literal
    /// product. An all-literal product is not folded here.
    fn plan_product(&mut self, expr: &ast::Expr) -> Result<Option<ExprPlan>, PlanError> {
        let Some((base, steps)) = product_operator_steps(expr) else {
            return Ok(None);
        };
        let span = expr.span();
        if steps.windows(2).any(|pair| pair[0].op != pair[1].op) {
            return Err(
                self.unsupported_expr(span, "product chain mixes multiplication and division")
            );
        }
        if steps.len() > 2 {
            return Err(self.unsupported_expr(span, "product chain has more than three factors"));
        }
        let mut factors = Vec::with_capacity(1 + steps.len());
        factors.push(base);
        factors.extend(steps.iter().map(|step| &step.expr));
        let owns = factors.iter().any(|factor| {
            matches!(
                factor,
                ast::Expr::Name { .. }
                    | ast::Expr::String { .. }
                    | ast::Expr::Bool { .. }
                    | ast::Expr::Table { .. }
                    | ast::Expr::Nil { .. }
            )
        });
        if !owns {
            return Ok(None);
        }
        let op = match steps[0].op {
            ast::BinOp::Mul => ProductOp::Mul,
            ast::BinOp::Div => ProductOp::Div,
            _ => return Ok(None),
        };
        let mut planned = Vec::with_capacity(factors.len());
        for factor in factors {
            planned.push(self.plan_product_factor(factor)?);
        }
        if !planned
            .iter()
            .any(|factor| matches!(factor, ExprPlan::Local { .. }))
        {
            return Err(self.unsupported_expr(span, "product chain has no numeric chunk local"));
        }
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(Some(ExprPlan::Product {
            span,
            op,
            factors: planned,
        }))
    }

    fn plan_product_factor(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::Number { span, .. } => {
                if canonical_product_integer(self.unit.text(*span)).is_none() {
                    return Err(self.unsupported_expr(
                        *span,
                        "product operand is not a canonical decimal integer literal",
                    ));
                }
                self.plan_value(expr)
            }
            ast::Expr::Name { span, name } => {
                self.prove_product_local(*span)?;
                self.plan_local_name(*span, name)
            }
            ast::Expr::String { span, .. } => {
                Err(self.unsupported_expr(*span, "product operand is a string"))
            }
            ast::Expr::Bool { span, .. } => {
                Err(self.unsupported_expr(*span, "product operand is a boolean"))
            }
            ast::Expr::Table { span, .. } => {
                Err(self.unsupported_expr(*span, "product operand is a table"))
            }
            ast::Expr::Nil { span } => Err(self.unsupported_expr(*span, "product operand is nil")),
            other => Err(self.unsupported_expr(
                other.span(),
                "product operand is not a numeric chunk local or a canonical decimal integer literal",
            )),
        }
    }

    /// A product factor may be a non-const numeric chunk local. Every other
    /// name is refused at that name's span, before [`Self::plan_local_name`]
    /// would give it a less specific message.
    fn prove_product_local(&self, span: ast::Span) -> Result<(), PlanError> {
        let Some(use_site) = self.unit.use_at(span) else {
            return Err(self.err(
                span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            ));
        };
        let Some(binding) = use_site.binding else {
            return Err(self.unsupported_expr(span, "product operand is a global name"));
        };
        if use_site.function_id != 0 {
            return Err(self.unsupported_expr(span, "product operand is a captured local"));
        }
        let Some(resolved) = self.unit.resolution().bindings.get(binding) else {
            return Err(self.err(span, PlanErrorKind::ForeignBinding { binding }));
        };
        if resolved.const_binding {
            return Err(self.unsupported_expr(span, "product operand is a const local"));
        }
        if resolved.kind != resolve::BindingKind::Local || resolved.function_id != 0 {
            let shape = match resolved.kind {
                resolve::BindingKind::ForIndex => "product operand is a for index",
                resolve::BindingKind::Param | resolve::BindingKind::SelfParam => {
                    "product operand is a parameter"
                }
                resolve::BindingKind::Function => "product operand is a function",
                resolve::BindingKind::Local => "product operand is not a chunk local",
            };
            return Err(self.unsupported_expr(span, shape));
        }
        let Some(planned) = self.bindings.get(binding) else {
            return Err(self.err(span, PlanErrorKind::ForeignBinding { binding }));
        };
        let shape = match planned.kind {
            BindingKindPlan::ScalarLocal(ScalarClass::Number) => return Ok(()),
            BindingKindPlan::ScalarLocal(ScalarClass::String)
            | BindingKindPlan::ProvenStringLocal => "product operand is a string local",
            BindingKindPlan::ScalarLocal(ScalarClass::Bool) => "product operand is a boolean local",
            BindingKindPlan::ScalarLocal(ScalarClass::Nil) => "product operand is a nil local",
            BindingKindPlan::TableLocal => "product operand is a table local",
            BindingKindPlan::UserdataLocal => "product operand is a userdata local",
        };
        Err(self.unsupported_expr(span, shape))
    }

    fn plan_local_initializer(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        if let ast::Expr::Unary {
            span,
            op: ast::UnOp::Len,
            expr: operand,
        } = expr
            && let Some(length) = self.plan_table_length(*span, operand)?
        {
            return Ok(length);
        }
        if let Some(concat) = self.plan_concat(expr)? {
            return Ok(concat);
        }
        if let Some(read) = self.plan_number_read(expr)? {
            return Ok(read);
        }
        if let Some(read) = self.plan_named_number_read(expr)? {
            return Ok(read);
        }
        if let ast::Expr::Name { span, .. } = expr
            && self
                .unit
                .use_at(*span)
                .is_some_and(|site| site.binding.is_some())
        {
            return Err(self.unsupported_expr(*span, LOCAL_INITIALIZER_ALIAS));
        }
        // A fresh value is a whole initializer on its own: the four scalar
        // literals and the table constructor go through `plan_value`, which
        // owns the UTF-8 check, the decimal-literal check and the `f64` parse.
        if matches!(
            expr,
            ast::Expr::Table { .. }
                | ast::Expr::String { .. }
                | ast::Expr::Number { .. }
                | ast::Expr::Bool { .. }
                | ast::Expr::Nil { .. }
        ) {
            return self.plan_value(expr);
        }
        // A same-operator `*` or `/` of two or three factors is a fresh number
        // when at least one factor is a non-const numeric chunk local and the
        // rest are such locals or canonical decimal integers. The emitter
        // reads those slots; it does not fold the chain. Addition, subtraction,
        // and every other chain keep the refusal below.
        if let Some(product) = self.plan_product(expr)? {
            return Ok(product);
        }
        // A single `+` or `-` installs a fresh number. Route other chains here
        // too so the refusal names the chain shape rather than the slot.
        if matches!(
            expr,
            ast::Expr::BinaryChain { .. } | ast::Expr::Binary { .. }
        ) {
            return self.plan_number_value(expr);
        }
        // One unary minus of a canonical decimal integer in `1..=2^53` is
        // that integer's negation. Charge one AST node and one plan node at
        // the unary span, the same counters as `plan_value`'s number arm.
        // `-0`, a second minus, a float, a hexadecimal token, a name, a
        // parenthesised expression and an arithmetic expression are not this
        // spelling. They keep the table-literal refusal at the unary span;
        // frozen tests pin that shape string.
        if let Some(value) = negated_canonical_integer(expr) {
            let span = expr.span();
            self.add_ast(span)?;
            self.add_plan_node(span)?;
            return Ok(ExprPlan::Number { span, value });
        }
        let ast::Expr::SuffixChain { span, base, steps } = expr else {
            return self.plan_table_literal(expr);
        };
        let ast::Expr::Name {
            span: callee_span,
            name,
        } = base.as_ref()
        else {
            return self.plan_table_literal(expr);
        };
        if name.bytes != b"newproxy" {
            // Route only the admitted direct count and rawget forms through
            // the shared call planner. Other calls keep their initializer refusals.
            if let [
                ast::Suffix::Call {
                    args: ast::Args::List(list),
                    nav: false,
                    ..
                },
            ] = steps.as_slice()
                && self
                    .unit
                    .use_at(*callee_span)
                    .is_some_and(|site| site.binding.is_none())
            {
                let refusal = match (name.bytes.as_slice(), list.exprs.as_slice()) {
                    (b"collectgarbage", [ast::Expr::String { bytes, .. }]) if bytes == b"count" => {
                        return self.plan_call_expr(expr, SiteOrigin::LocalInitializer);
                    }
                    (b"rawget", [_, key]) if self.allow_typed_table_reads => {
                        let object_local = self
                            .unit
                            .use_at(key.span())
                            .and_then(|site| site.binding)
                            .and_then(|id| self.bindings.get(id))
                            .is_some_and(|local| local.kind.is_table());
                        if number_read::decimal_key(key).is_some() || object_local {
                            return self.plan_call_expr(expr, SiteOrigin::LocalInitializer);
                        }
                        return Err(self.unsupported_call(
                            key.span(),
                            "a rawget string initializer requires a finite decimal literal key or a table local",
                        ));
                    }
                    (b"rawget", [_, _]) => Some(RAWGET_TERMINAL_RETURN),
                    (b"rawequal", [_, _]) => Some(RAWEQUAL_TERMINAL_RETURN),
                    _ => None,
                };
                if let Some(shape) = refusal {
                    return Err(self.unsupported_call(*span, shape));
                }
            }
            return self.plan_table_literal(expr);
        }
        if let Some(binding) = self
            .unit
            .use_at(*callee_span)
            .and_then(|use_site| use_site.binding)
        {
            return Err(self.err(
                *callee_span,
                PlanErrorKind::ShadowedBuiltin {
                    spelling: "newproxy".into(),
                    binding,
                },
            ));
        }
        let [
            ast::Suffix::Call {
                args: ast::Args::List(list),
                nav: false,
                ..
            },
        ] = steps.as_slice()
        else {
            return Err(
                self.unsupported_call(*span, "newproxy requires a direct call with literal false")
            );
        };
        let [arg] = list.exprs.as_slice() else {
            return Err(self.err(
                *span,
                PlanErrorKind::WrongArity {
                    expected: 1,
                    actual: list.exprs.len(),
                },
            ));
        };
        let ast::Expr::Bool {
            span: false_span,
            value: false,
        } = arg
        else {
            return Err(self.unsupported_call(arg.span(), "newproxy requires literal false"));
        };
        for node in [*span, *callee_span, *false_span] {
            self.add_ast(node)?;
            self.add_plan_node(node)?;
        }
        let alloc = self.compiler_call(CompilerOp::AllocUserdataLocal, *span)?;
        Ok(ExprPlan::AllocUserdataLocal {
            span: *span,
            callee_span: *callee_span,
            arg_span: *false_span,
            with_metatable: false,
            finalizable: false,
            alloc,
        })
    }

    fn userdata_binding(&self, expr: &ast::Expr) -> Option<BindingId> {
        let ast::Expr::Name { span, .. } = expr else {
            return None;
        };
        let use_site = self.unit.use_at(*span)?;
        let binding = use_site.binding?;
        (use_site.function_id == 0
            && self.bindings.get(binding)?.kind == BindingKindPlan::UserdataLocal)
            .then_some(binding)
    }

    fn plan_userdata_local(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        let span = expr.span();
        let binding = self
            .userdata_binding(expr)
            .ok_or_else(|| self.unsupported_expr(span, "expected a userdata local"))?;
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::UserdataLocal { span, binding })
    }

    fn plan_userdata_number_index(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        let refuse = || {
            self.unsupported_expr(
                expr.span(),
                "userdata observation requires a table local and numeric literal key",
            )
        };
        let ast::Expr::SuffixChain { span, base, steps } = expr else {
            return Err(refuse());
        };
        let [
            ast::Suffix::Index {
                key: key @ ast::Expr::Number { .. },
                nav: false,
                ..
            },
        ] = steps.as_slice()
        else {
            return Err(refuse());
        };
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        let table = self.plan_target_base(base)?;
        // The observation reads the table before the key, so a scalar receiver
        // is the shape to name, at the receiver's own span.
        if let Some(shape) =
            receiver_refusal(&self.bindings, &table, TablePosition::RawequalOperand)
        {
            return Err(self.unsupported_expr(table.span(), shape));
        }
        let key = self.plan_value(key)?;
        Ok(ExprPlan::UserdataNumberIndex {
            span: *span,
            table: Box::new(table),
            key: Box::new(key),
        })
    }

    fn plan_numeric_list(
        &mut self,
        span: ast::Span,
        fields: &[ast::Field],
    ) -> Result<ExprPlan, PlanError> {
        self.plan_numeric_list_body(span, fields, None)
    }

    /// The one sealed constructor plans through the private exact import while
    /// keeping the ordinary operation enum unchanged. Every other numeric list
    /// takes [`Self::plan_numeric_list`] and the zero-argument `NewTable`.
    fn plan_private_numeric_list(
        &mut self,
        span: ast::Span,
        fields: &[ast::Field],
    ) -> Result<ExprPlan, PlanError> {
        self.plan_numeric_list_body(
            span,
            fields,
            Some(super::host_owner::NEW_TABLE_AT_SAFEPOINT),
        )
    }

    fn plan_numeric_list_body(
        &mut self,
        span: ast::Span,
        fields: &[ast::Field],
        private: Option<&'static str>,
    ) -> Result<ExprPlan, PlanError> {
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        // Charge the expanded constructor as one setup block and one setup
        // instruction, beyond the declaration and the individual writes.
        self.budget.add_block(self.profile.caps, span, self.unit)?;
        self.add_instruction(span)?;
        let alloc = match private {
            Some(name) => self.compiler_call_named(HostOrigin::SafepointNewTable, name, span)?,
            None => self.compiler_call(CompilerOp::NewTable, span)?,
        };
        let mut items = Vec::new();
        for field in fields {
            let (item_span, literal) = match field {
                ast::Field::Item { span, value } => (*span, value),
                ast::Field::Name { span, .. } | ast::Field::Index { span, .. } => {
                    return Err(self.unsupported_expr(*span, NUMERIC_LIST_ITEM));
                }
            };
            let ast::Expr::Number {
                raw,
                kind: ast::NumberKind::Integer | ast::NumberKind::Float,
                ..
            } = literal
            else {
                return Err(self.unsupported_expr(item_span, NUMERIC_LIST_ITEM));
            };
            let value = raw
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .ok_or_else(|| self.unsupported_expr(item_span, NUMERIC_LIST_ITEM))?;
            // The field wrapper and its literal both belong to the ledger.
            for node in [item_span, literal.span()] {
                self.add_ast(node)?;
                self.add_plan_node(node)?;
            }
            self.add_instruction(item_span)?;
            let edge = self.compiler_call(CompilerOp::SetEdge, item_span)?;
            items.push(NumericListItem {
                span: item_span,
                value,
                edge,
            });
        }
        if let Some(separator) = items
            .last()
            .and_then(|item| trailing_list_separator(self.unit, item.span, span))
        {
            return Err(self.unsupported_expr(separator, NUMERIC_LIST_TRAILING));
        }
        Ok(ExprPlan::NumericList { span, alloc, items })
    }

    fn plan_table_literal(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        let ast::Expr::Table { span, fields } = expr else {
            return Err(self.unsupported_expr(expr.span(), "non-table local initializer"));
        };
        if !fields.is_empty() {
            return Err(self.unsupported_expr(*span, "non-empty table constructor"));
        }
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        let alloc = self.compiler_call(CompilerOp::NewTable, *span)?;
        Ok(ExprPlan::Table { span: *span, alloc })
    }

    fn plan_value(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        if let Some(index) = number_read::index_in_value(expr) {
            return Err(self.unsupported_expr(index, number_read::POSITION));
        }
        match expr {
            ast::Expr::Table { .. } => self.plan_table_literal(expr),
            ast::Expr::String { span, bytes } => {
                let value = String::from_utf8(bytes.clone())
                    .map_err(|_| self.unsupported_expr(*span, "non-UTF-8 string literal"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::String { span: *span, value })
            }
            ast::Expr::Number { span, raw, kind } => {
                if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float) {
                    return Err(self.unsupported_expr(*span, "non-decimal number literal"));
                }
                let value = raw
                    .parse::<f64>()
                    .map_err(|_| self.unsupported_expr(*span, "unparseable number literal"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Number { span: *span, value })
            }
            ast::Expr::Bool { span, value } => {
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Bool {
                    span: *span,
                    value: *value,
                })
            }
            ast::Expr::Nil { span } => {
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(ExprPlan::Nil { span: *span })
            }
            ast::Expr::Name { span, name } => self.plan_local_name(*span, name),
            other => Err(self.unsupported_expr(other.span(), "value expression")),
        }
    }

    fn plan_local_name(
        &mut self,
        span: ast::Span,
        _name: &ast::Name,
    ) -> Result<ExprPlan, PlanError> {
        let Some(use_site) = self.unit.use_at(span) else {
            return Err(self.err(
                span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            ));
        };
        let Some(binding) = use_site.binding else {
            return Err(self.unsupported_expr(span, "global name value"));
        };
        if use_site.function_id != 0 {
            return Err(self.unsupported_expr(span, "captured name value"));
        }
        if binding >= self.bindings.len() {
            return Err(self.err(span, PlanErrorKind::ForeignBinding { binding }));
        }
        if !self.bindings[binding].kind.is_guest_value() {
            return Err(self.unsupported_expr(span, "userdata local is not a guest value"));
        }
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::Local {
            span,
            binding,
            use_span: use_site.span,
        })
    }

    /// Plan a number-to-number store. The RHS may be a decimal number literal,
    /// a supported numeric read, a single `+` or `-` over number operands, or
    /// a direct length read of a proven table local.
    ///
    /// The target binding must be a `ScalarLocal(Number)`. Each target class
    /// other than number is named in the refusal, because a table, userdata,
    /// string, boolean or nil local is a distinct declared kind and the
    /// diagnostic should say which one was seen.
    ///
    /// Core does **not** require the classes to match. With
    /// `declared_schema: None` its compiler re-infers the slot type from the
    /// stored value and overwrites it, so `local n = 1; n = "s"` would quietly
    /// retype the slot. Admitting only number-to-number is therefore a choice
    /// of this subset, not a Core constraint.
    fn plan_set_local(
        &mut self,
        span: ast::Span,
        target_span: ast::Span,
        binding: BindingId,
        rhs: &ast::Expr,
    ) -> Result<PlanStmt, PlanError> {
        if self.unit.resolution().bindings[binding].kind == resolve::BindingKind::ForIndex {
            return Err(self.unsupported_target(target_span, "numeric for index is read-only"));
        }
        match self.bindings[binding].kind {
            BindingKindPlan::ScalarLocal(ScalarClass::Number) => {}
            BindingKindPlan::TableLocal => {
                return Err(self.unsupported_target(
                    target_span,
                    "table local is not a number assignment target",
                ));
            }
            BindingKindPlan::UserdataLocal => {
                return Err(self.unsupported_target(
                    target_span,
                    "userdata local is not a number assignment target",
                ));
            }
            BindingKindPlan::ScalarLocal(ScalarClass::String)
            | BindingKindPlan::ProvenStringLocal => {
                return Err(
                    self.unsupported_target(target_span, "string locals cannot be reassigned")
                );
            }
            BindingKindPlan::ScalarLocal(ScalarClass::Bool) => {
                return Err(self.unsupported_target(
                    target_span,
                    "boolean local is not a number assignment target",
                ));
            }
            BindingKindPlan::ScalarLocal(ScalarClass::Nil) => {
                return Err(self.unsupported_target(
                    target_span,
                    "nil local is not a number assignment target",
                ));
            }
        }
        if let Some(shape) = self.set_local_subtraction_order_refusal(span, binding, rhs) {
            return Err(self.unsupported_expr(rhs.span(), shape));
        }
        let value = if self.ordinary_chunk
            && let ast::Expr::Unary {
                span,
                op: ast::UnOp::Len,
                expr: operand,
            } = rhs
            && let Some(length) = self.plan_table_length(*span, operand)?
        {
            length
        } else if let Some(read) = self.plan_number_read(rhs)? {
            read
        } else {
            if let Some(shape) = self.number_add_assignment_refusal(rhs, binding) {
                return Err(self.unsupported_expr(rhs.span(), shape));
            }
            if let Some(shape) = self.set_local_value_refusal(rhs) {
                return Err(self.unsupported_expr(rhs.span(), shape));
            }
            self.plan_number_value(rhs)?
        };
        self.add_plan_node(span)?;
        self.add_instruction(span)?;
        Ok(PlanStmt::SetLocal {
            span,
            target: TargetPlan::Name {
                span: target_span,
                binding,
            },
            value,
        })
    }

    /// Refuse an addition assignment that places its destination only on the
    /// right. The sealed forms preserve source order and require the target on
    /// the left; this keeps reversed locals and literal-on-left additions on
    /// the ordinary plan-refusal path.
    fn number_add_assignment_refusal(
        &self,
        rhs: &ast::Expr,
        target: BindingId,
    ) -> Option<&'static str> {
        let ast::Expr::BinaryChain { base, steps, .. } = rhs else {
            return None;
        };
        let [
            ast::BinStep {
                op: ast::BinOp::Add,
                expr: right,
            },
        ] = steps.as_slice()
        else {
            return None;
        };
        let ast::Expr::Name {
            span: right_span, ..
        } = right
        else {
            return None;
        };
        let right_is_target = self
            .unit
            .use_at(*right_span)
            .is_some_and(|site| site.binding == Some(target) && site.function_id == 0);
        let left_is_target = if let ast::Expr::Name {
            span: left_span, ..
        } = base.as_ref()
        {
            self.unit
                .use_at(*left_span)
                .is_some_and(|site| site.binding == Some(target) && site.function_id == 0)
        } else {
            false
        };
        (right_is_target && !left_is_target)
            .then_some("number addition assignment has its target only on the right")
    }

    fn set_local_subtraction_order_refusal(
        &self,
        statement: ast::Span,
        target: BindingId,
        rhs: &ast::Expr,
    ) -> Option<&'static str> {
        let ast::Expr::BinaryChain { base, steps, .. } = rhs else {
            return None;
        };
        let first = steps.first()?;
        if first.op != ast::BinOp::Sub {
            return None;
        }
        if matches!(base.as_ref(), ast::Expr::Number { .. }) {
            return Some("number subtraction assignment requires the target local on the left");
        }
        if let (ast::Expr::Name { span: left, .. }, ast::Expr::Name { span: right, .. }) =
            (base.as_ref(), &first.expr)
        {
            let binding_at = |span| self.unit.use_at(span).and_then(|site| site.binding);
            if binding_at(*left) != Some(target) && binding_at(*right) == Some(target) {
                return Some("number subtraction assignment requires the target local on the left");
            }
        }
        if self.ordinary_chunk {
            let stmts = self.unit.chunk().body.stmts.as_slice();
            if let Some(index) = stmts.iter().position(|stmt| stmt_span(stmt) == statement)
                && index + 2 == stmts.len()
                && matches!(
                    stmts.get(index + 1),
                    Some(ast::Stmt::Return { values, .. })
                        if matches!(values.exprs.as_slice(), [ast::Expr::Name { .. }])
                )
            {
                return Some("terminal local subtraction assignment must match a sealed form");
            }
        }
        None
    }

    /// Why `rhs` cannot be stored into a number local, naming the class the
    /// value carries. `None` admits a decimal number literal; a non-decimal
    /// number spelling still reaches `plan_value`'s own refusal, and a binary
    /// chain is left to `plan_number_value`, which judges its operator and
    /// operands. Every other expression keeps this guard's own naming.
    fn set_local_value_refusal(&self, rhs: &ast::Expr) -> Option<&'static str> {
        match rhs {
            ast::Expr::Number { .. } => None,
            ast::Expr::String { .. } => {
                Some("number local assignment value must be a decimal number literal, not a string")
            }
            ast::Expr::Bool { .. } => Some(
                "number local assignment value must be a decimal number literal, not a boolean",
            ),
            ast::Expr::Nil { .. } => {
                Some("number local assignment value must be a decimal number literal, not nil")
            }
            ast::Expr::Table { .. } => {
                Some("number local assignment value must be a decimal number literal, not a table")
            }
            ast::Expr::Name { span, .. } => {
                let class = self
                    .unit
                    .use_at(*span)
                    .and_then(|use_site| use_site.binding)
                    .and_then(|binding| self.bindings.get(binding))
                    .map(|binding| binding.kind);
                Some(match class {
                    Some(BindingKindPlan::ScalarLocal(ScalarClass::Number)) => {
                        "number local assignment value must be a decimal number literal, not a number local"
                    }
                    Some(BindingKindPlan::ScalarLocal(ScalarClass::String))
                    | Some(BindingKindPlan::ProvenStringLocal) => {
                        "number local assignment value must be a decimal number literal, not a string local"
                    }
                    Some(BindingKindPlan::ScalarLocal(ScalarClass::Bool)) => {
                        "number local assignment value must be a decimal number literal, not a boolean local"
                    }
                    Some(BindingKindPlan::ScalarLocal(ScalarClass::Nil)) => {
                        "number local assignment value must be a decimal number literal, not a nil local"
                    }
                    Some(BindingKindPlan::TableLocal) => {
                        "number local assignment value must be a decimal number literal, not a table local"
                    }
                    Some(BindingKindPlan::UserdataLocal) => {
                        "number local assignment value must be a decimal number literal, not a userdata local"
                    }
                    None => {
                        "number local assignment value must be a decimal number literal, not a global name"
                    }
                })
            }
            // A chain is judged by `plan_number_value`, which names a longer
            // chain, a non-add operator and each operand class. Keeping it out
            // of this literal-only guard is what makes `n = n + 1` reachable
            // while `n = n` keeps its own refusal above.
            ast::Expr::BinaryChain { .. } | ast::Expr::Binary { .. } => None,
            _ => Some(
                "number local assignment value must be a decimal number literal, not a compound expression",
            ),
        }
    }

    fn plan_target(&mut self, target: &ast::AssignTarget) -> Result<TargetPlan, PlanError> {
        match target {
            ast::AssignTarget::Name(name) => {
                let spelling = String::from_utf8_lossy(&name.bytes).into_owned();
                match self
                    .unit
                    .use_at(name.span)
                    .and_then(|use_site| use_site.binding)
                {
                    Some(binding) => {
                        if binding >= self.bindings.len() {
                            return Err(
                                self.err(name.span, PlanErrorKind::ForeignBinding { binding })
                            );
                        }
                        self.add_ast(name.span)?;
                        self.add_plan_node(name.span)?;
                        Ok(TargetPlan::Name {
                            span: name.span,
                            binding,
                        })
                    }
                    None if self.profile.is_builtin_spelling(&spelling) => {
                        Err(self.err(name.span, PlanErrorKind::BuiltinWrite { spelling }))
                    }
                    None => {
                        Err(self.unsupported_target(name.span, "global name assignment target"))
                    }
                }
            }
            ast::AssignTarget::Field {
                span,
                table,
                name,
                nav,
            } => {
                if *nav {
                    return Err(self.unsupported_target(*span, "optional field target"));
                }
                if let Some(base) = weak_lookup_rooted_delete::try_plan_receiver(self, table, name)?
                {
                    let field = String::from_utf8(name.bytes.clone())
                        .map_err(|_| self.unsupported_target(*span, "non-UTF-8 field name"))?;
                    self.add_ast(*span)?;
                    self.add_plan_node(*span)?;
                    return Ok(TargetPlan::Field {
                        span: *span,
                        table: Box::new(base),
                        name: field,
                    });
                }
                let base = self.plan_target_base(table)?;
                let field = String::from_utf8(name.bytes.clone())
                    .map_err(|_| self.unsupported_target(*span, "non-UTF-8 field name"))?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(TargetPlan::Field {
                    span: *span,
                    table: Box::new(base),
                    name: field,
                })
            }
            ast::AssignTarget::Index {
                span,
                table,
                key,
                nav,
            } => {
                if *nav {
                    return Err(self.unsupported_target(*span, "optional index target"));
                }
                let base = self.plan_target_base(table)?;
                let key = self.plan_index_key(key)?;
                self.add_ast(*span)?;
                self.add_plan_node(*span)?;
                Ok(TargetPlan::Index {
                    span: *span,
                    table: Box::new(base),
                    key: Box::new(key),
                })
            }
        }
    }

    fn plan_target_base(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::Name { span, name } => {
                let use_site = self.unit.use_at(*span).ok_or_else(|| {
                    self.err(
                        *span,
                        PlanErrorKind::ForeignBinding {
                            binding: usize::MAX,
                        },
                    )
                })?;
                let Some(binding) = use_site.binding else {
                    let spelling = String::from_utf8_lossy(&name.bytes);
                    if spelling == "_G" || spelling == "_ENV" {
                        return Err(self.unsupported_target(*span, "global _G/_ENV receiver"));
                    }
                    return Err(self.unsupported_target(*span, "non-local target receiver"));
                };
                if binding >= self.bindings.len() || use_site.function_id != 0 {
                    return Err(self.err(*span, PlanErrorKind::ForeignBinding { binding }));
                }
                self.plan_local_name(*span, name)
            }
            other => Err(self.unsupported_target(other.span(), "non-local target receiver")),
        }
    }

    fn plan_index_key(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        match expr {
            ast::Expr::String { .. } | ast::Expr::Number { .. } | ast::Expr::Name { .. } => {
                self.plan_value(expr)
            }
            other => Err(self.unsupported_target(other.span(), "non-literal index key")),
        }
    }

    fn plan_call_expr(
        &mut self,
        expr: &ast::Expr,
        origin: SiteOrigin,
    ) -> Result<ExprPlan, PlanError> {
        if let Some(index) = number_read::index_in_value(expr) {
            return Err(self.unsupported_expr(index, number_read::POSITION));
        }
        let ast::Expr::SuffixChain { span, base, steps } = expr else {
            return Err(self.unsupported_call(expr.span(), "non-chain call expression"));
        };
        let ast::Expr::Name {
            span: callee_span,
            name,
        } = base.as_ref()
        else {
            return Err(self.unsupported_call(*span, "non-name callee"));
        };
        let [
            ast::Suffix::Call {
                args: ast::Args::List(list),
                nav: false,
                ..
            },
        ] = steps.as_slice()
        else {
            return Err(self.unsupported_call(*span, "method or complex call chain"));
        };
        let spelling = std::str::from_utf8(&name.bytes)
            .map_err(|_| self.unsupported_call(*callee_span, "non-UTF-8 callee"))?
            .to_string();
        let use_site = self.unit.use_at(*callee_span).ok_or_else(|| {
            self.err(
                *callee_span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            )
        })?;
        if let Some(binding) = use_site.binding {
            if self.profile.is_builtin_spelling(&spelling) {
                return Err(self.err(
                    *callee_span,
                    PlanErrorKind::ShadowedBuiltin { spelling, binding },
                ));
            }
            return Err(self.unsupported_call(*callee_span, "lexically bound callee"));
        }
        if spelling == "newproxy" {
            return Err(self.unsupported_call(*span, "newproxy requires a local initializer"));
        }
        let Some(rule) = self.profile.builtin(&spelling) else {
            if spelling == "require" {
                let spec_span = list.exprs.first().map(ast::Expr::span).unwrap_or(*span);
                return Err(self.err(
                    spec_span,
                    PlanErrorKind::ImportRefused {
                        spec: self.unit.text(spec_span).to_string(),
                    },
                ));
            }
            return Err(self.unsupported_call(*callee_span, "unknown callee"));
        };
        if origin == SiteOrigin::ForLimit && !rule.op.admits_origin(origin) {
            return Err(self.unsupported_expr(*span, FOR_BOUND_SHAPE));
        }
        if origin == SiteOrigin::ProducerFloat && !rule.op.admits_origin(origin) {
            return Err(self.unsupported_call(*span, "producer Float host expression"));
        }
        if !rule.op.admits_origin(origin) {
            match rule.op {
                BuiltinOp::RawGetObject => {
                    return Err(self.unsupported_call(*span, RAWGET_TERMINAL_RETURN));
                }
                BuiltinOp::UserdataRawEqualNumber => {
                    return Err(self.unsupported_call(*span, RAWEQUAL_TERMINAL_RETURN));
                }
                _ => {}
            }
        }
        if (rule.op == BuiltinOp::NextIsEmpty
            || matches!(
                origin,
                SiteOrigin::ReturnNilComparison
                    | SiteOrigin::IfCondition
                    | SiteOrigin::LocalNilComparison
            ))
            && !rule.op.admits_origin(origin)
        {
            let shape = if origin == SiteOrigin::IfCondition {
                "requires an if condition of the form next(owner) == nil"
            } else {
                "requires terminal next(owner) == nil"
            };
            return Err(self.unsupported_call(*span, shape));
        }
        if rule.op == BuiltinOp::NextIsEmpty && list.exprs.len() != 1 {
            return Err(self.err(
                *span,
                PlanErrorKind::WrongArity {
                    expected: 1,
                    actual: list.exprs.len(),
                },
            ));
        }
        // The call's own arity is decided before any operand is planned: a
        // third argument is a call-span WrongArity even when its expression
        // would itself be unsupported or negative. Planning or checking the
        // data operand first would report its UnsupportedCall instead of the
        // call's arity.
        if rule.mode.is_some() && list.exprs.len() > 2 {
            return Err(self.err(
                *span,
                PlanErrorKind::WrongArity {
                    expected: 2,
                    actual: list.exprs.len(),
                },
            ));
        }
        let restart_data = if spelling == "collectgarbage" && origin == SiteOrigin::CallStatement {
            restart_minus_one(&list.exprs)
        } else {
            None
        };
        // Only the restart sentinel is admitted as signed source data.
        if rule.mode.is_some()
            && restart_data.is_none()
            && let Some(data) = list.exprs.get(1)
            && let ast::Expr::Unary {
                span,
                op: ast::UnOp::Neg,
                ..
            } = data
        {
            return Err(self.unsupported_call(*span, "negative collectgarbage argument"));
        }
        self.add_ast(*span)?;
        self.add_plan_node(*span)?;
        self.add_ast(*callee_span)?;
        self.add_plan_node(*callee_span)?;
        let callee = ExprPlan::GlobalName {
            span: *callee_span,
            name: spelling.clone(),
        };
        let args = if let Some(span) = restart_data {
            let mode = self.plan_value(&list.exprs[0])?;
            self.add_ast(span)?;
            self.add_plan_node(span)?;
            vec![mode, ExprPlan::Number { span, value: -1.0 }]
        } else if origin == SiteOrigin::LocalInitializer
            && let [owner, key] = list.exprs.as_slice()
            && let Some(value) = number_read::decimal_key(key)
        {
            let owner = self.plan_value(owner)?;
            let span = key.span();
            self.add_ast(span)?;
            self.add_plan_node(span)?;
            vec![owner, ExprPlan::Number { span, value }]
        } else if rule.op == BuiltinOp::UserdataRawEqualNumber {
            let [index, userdata] = list.exprs.as_slice() else {
                return Err(self.err(
                    *span,
                    PlanErrorKind::WrongArity {
                        expected: 2,
                        actual: list.exprs.len(),
                    },
                ));
            };
            vec![
                self.plan_userdata_number_index(index)?,
                self.plan_userdata_local(userdata)?,
            ]
        } else {
            list.exprs
                .iter()
                .map(|arg| self.plan_value(arg))
                .collect::<Result<Vec<_>, _>>()?
        };
        let rule = if self.ordinary_chunk
            && rule.op == BuiltinOp::CollectGarbageCollect
            && default_collect_site(self.unit, *span, *callee_span, origin, &args)
        {
            rule
        } else if rule.mode.is_some() || is_gc_option_target(rule) {
            if args.is_empty() {
                return Err(self.err(
                    *span,
                    PlanErrorKind::WrongArity {
                        expected: 1,
                        actual: 0,
                    },
                ));
            }
            let Some(mode) = literal_mode(&args) else {
                return Err(self.unsupported_call(*span, "non-literal collectgarbage mode"));
            };
            if args.len() > 2 {
                return Err(self.err(
                    *span,
                    PlanErrorKind::WrongArity {
                        expected: 2,
                        actual: args.len(),
                    },
                ));
            }
            let Some(resolved) = site_mode_rule(self.profile, &spelling, Some(mode), args.len())
            else {
                return Err(self.unsupported_call(*span, "collectgarbage mode"));
            };
            if is_gc_option_target(resolved) {
                // Preserve the decoded string for the owner to convert.
                // Absence uses a separate import without inventing an AST node.
                match args.get(1) {
                    None | Some(ExprPlan::Number { .. } | ExprPlan::Nil { .. }) => {}
                    Some(ExprPlan::String { span, value }) => {
                        if super::host_owner::parse_gc_numeric_string(value).is_none() {
                            return Err(self.unsupported_call(*span, GC_NUMERIC_STRING_REQUIRED));
                        }
                    }
                    Some(data) => {
                        return Err(self.unsupported_call(
                            data.span(),
                            "collectgarbage data requires a literal number or nil",
                        ));
                    }
                }
            } else if args.len() != 1 {
                return Err(self.err(
                    *span,
                    PlanErrorKind::WrongArity {
                        expected: 1,
                        actual: args.len(),
                    },
                ));
            }
            resolved
        } else {
            rule
        };
        if rule.op == BuiltinOp::CollectGarbageCount && !rule.op.admits_origin(origin) {
            let shape = match origin {
                SiteOrigin::ProducerFloat => {
                    "producer Float expressions do not admit collectgarbage('count')"
                }
                _ => COUNT_VALUE_POSITION,
            };
            return Err(self.unsupported_call(*span, shape));
        }
        // The class rule before the shape rule: an operand whose class the plan
        // knows is judged by the shared predicate, at the operand's own span.
        // A literal operand has no class here, so the shape guards below keep
        // naming it.
        if origin != SiteOrigin::ForLimit
            && let Some((operand_span, shape)) =
                site_receiver_refusal(&self.bindings, rule.op, origin, &args)
        {
            return Err(self.unsupported_call(operand_span, shape));
        }
        let position = diagnostic_position(self.unit, *callee_span);
        match rule.op {
            BuiltinOp::UserdataRawEqualNumber => {}
            BuiltinOp::SetMetatable => {
                // The scheduler option source form shares this emission
                // carrier but its operands are literals, not locals.
                if !is_gc_option_target(rule) {
                    if args.len() != 2 {
                        return Err(self.err(
                            *span,
                            PlanErrorKind::WrongArity {
                                expected: 2,
                                actual: args.len(),
                            },
                        ));
                    }
                    if !matches!(args[0], ExprPlan::Local { .. })
                        || !matches!(args[1], ExprPlan::Local { .. } | ExprPlan::Nil { .. })
                    {
                        return Err(self.unsupported_call(*span, "setmetatable argument shape"));
                    }
                }
            }
            BuiltinOp::CollectGarbageCollect | BuiltinOp::CollectGarbageCount => {}
            BuiltinOp::CollectGarbageStep | BuiltinOp::CollectGarbageIsRunning => {}
            BuiltinOp::RawGetObject => {
                if args.len() != 2 {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::WrongArity {
                            expected: 2,
                            actual: args.len(),
                        },
                    ));
                }
                if !is_table_local(&self.bindings, &args[0])
                    || !rawget_key_admitted(&self.bindings, origin, &args[1])
                {
                    return Err(self.unsupported_call(*span, "rawget requires two table locals"));
                }
            }
            BuiltinOp::RawLen => {
                if args.len() != 1 {
                    return Err(self.err(
                        *span,
                        PlanErrorKind::WrongArity {
                            expected: 1,
                            actual: args.len(),
                        },
                    ));
                }
                if origin == SiteOrigin::ForLimit {
                    for_limit_receiver(&self.bindings, &args[0])
                        .map_err(|shape| self.unsupported_expr(*span, shape))?;
                } else if !rawlen_operand_admitted(
                    self.unit,
                    *span,
                    *callee_span,
                    origin,
                    &args[0],
                    self.ordinary_chunk,
                ) {
                    return Err(self.unsupported_call(*span, "rawlen argument shape"));
                }
            }
            BuiltinOp::NextIsEmpty => {
                if !is_table_local(&self.bindings, &args[0]) {
                    return Err(self.unsupported_call(*span, "next requires one table local"));
                }
            }
        }
        self.budget
            .add_call_site(self.profile.caps, *span, self.unit)?;
        let target = resolve_target(
            self.catalog,
            self.profile,
            rule.target.name,
            *span,
            position,
        )?;
        let id = u32::try_from(self.sites.len()).unwrap_or(u32::MAX);
        let call = self.push_call(*span, HostOrigin::Source(id), target)?;
        let roots = if matches!(
            rule.op,
            BuiltinOp::CollectGarbageCollect | BuiltinOp::CollectGarbageStep
        ) {
            let live = self.scopes.iter().flatten().copied();
            // This slice only supports collection after userdata locals expire.
            // Passing their Null slots or silently omitting a live local would
            // not preserve guest liveness. The refusal runs on the unfiltered
            // scope before any class filter can hide the handle.
            if live
                .clone()
                .any(|id| self.bindings[id].kind == BindingKindPlan::UserdataLocal)
            {
                return Err(self.unsupported_call(
                    *span,
                    "collection requires userdata locals to be out of scope",
                ));
            }
            // The root array is tables only: `host_owner::collect` requires
            // every entry to be a live table. A scalar local is a guest value
            // with no heap object to root, so it neither enters the array nor
            // counts against its capacity.
            live.filter(|id| self.bindings[*id].kind.is_table())
                .collect()
        } else {
            Vec::new()
        };
        let root_count = u32::try_from(roots.len()).unwrap_or(u32::MAX);
        if root_count > self.max_roots {
            return Err(cap_error(
                self.unit,
                "collection_roots",
                root_count,
                self.max_roots,
                *span,
            ));
        }
        self.sites.push(SitePlan {
            id,
            span: *span,
            callee_span: *callee_span,
            line: position.line,
            column: position.column,
            origin,
            call,
            callee,
            args,
            decision: SiteDecision::Admit(rule.op),
            roots,
        });
        Ok(ExprPlan::Call {
            span: *span,
            site: id,
        })
    }

    fn plan_numeric_lt(
        &mut self,
        span: ast::Span,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
    ) -> Result<ExprPlan, PlanError> {
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::NumericLt {
            span,
            lhs: Box::new(self.plan_number_operand(lhs)?),
            rhs: Box::new(self.plan_number_operand(rhs)?),
        })
    }

    fn plan_numeric_gt(
        &mut self,
        span: ast::Span,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
    ) -> Result<ExprPlan, PlanError> {
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        Ok(ExprPlan::NumericGt {
            span,
            lhs: Box::new(self.plan_number_operand(lhs)?),
            rhs: Box::new(self.plan_number_operand(rhs)?),
        })
    }

    fn plan_if_condition(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        self.reject_concat_position(expr)?;
        if let Some(index) = number_read::index_in_value(expr) {
            return Err(self.unsupported_expr(index, number_read::POSITION));
        }
        if let Some((span, lhs, rhs)) = less_than_comparison(expr) {
            return self.plan_numeric_lt(span, lhs, rhs);
        }
        let Some((span, lhs, nil_span)) = nil_comparison(expr) else {
            return Err(self.unsupported_expr(expr.span(), if_condition_shape_refusal(expr)));
        };
        self.plan_next_comparison(span, lhs, nil_span, SiteOrigin::IfCondition)
    }

    fn plan_next_comparison(
        &mut self,
        span: ast::Span,
        lhs: &ast::Expr,
        nil_span: ast::Span,
        origin: SiteOrigin,
    ) -> Result<ExprPlan, PlanError> {
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        let ExprPlan::Call {
            span: call_span,
            site,
        } = self.plan_call_expr(lhs, origin)?
        else {
            unreachable!("plan_call_expr only constructs calls");
        };
        self.add_ast(nil_span)?;
        self.add_plan_node(nil_span)?;
        Ok(ExprPlan::NextIsEmpty {
            span,
            call_span,
            nil_span,
            site,
        })
    }

    fn plan_table_length(
        &mut self,
        span: ast::Span,
        operand: &ast::Expr,
    ) -> Result<Option<ExprPlan>, PlanError> {
        // A constructor or parenthesized operand cannot use this path.
        if !matches!(operand, ast::Expr::Name { .. })
            || self.length_operand_class(operand) != Some(ExprClass::Table)
        {
            return Ok(None);
        }
        let (operand, call) = self.plan_length_call(span, operand, HostOrigin::TableLength)?;
        Ok(Some(ExprPlan::TableLength {
            span,
            operand,
            call,
        }))
    }

    fn length_operand_class(&self, operand: &ast::Expr) -> Option<ExprClass> {
        match operand {
            ast::Expr::String { .. } => Some(ExprClass::String),
            ast::Expr::Name { span, .. } => self
                .unit
                .use_at(*span)
                .and_then(|site| site.binding)
                .and_then(|binding| local_expr_class(&self.bindings, binding)),
            _ => None,
        }
    }

    fn plan_length_call(
        &mut self,
        span: ast::Span,
        operand: &ast::Expr,
        origin: HostOrigin,
    ) -> Result<(Box<ExprPlan>, HostCallId), PlanError> {
        self.add_ast(span)?;
        self.add_plan_node(span)?;
        let operand = Box::new(self.plan_value(operand)?);
        let target = resolve_target(
            self.catalog,
            self.profile,
            RAW_LEN_HOST,
            span,
            diagnostic_position(self.unit, span),
        )?;
        let call = self.push_call(span, origin, target)?;
        Ok((operand, call))
    }

    fn plan_return_value(&mut self, expr: &ast::Expr) -> Result<ExprPlan, PlanError> {
        if self.ordinary_chunk
            && let Some((span, call)) = parenthesized_collect_call(expr)
            && let Some((_, args)) = direct_builtin_call(self.unit, call, b"collectgarbage")
            && (default_collect_arguments(args)
                || matches!(args, [ast::Expr::String { bytes, .. }] if bytes == b"collect"))
        {
            self.add_ast(span)?;
            self.add_plan_node(span)?;
            let call = self.plan_call_expr(call, SiteOrigin::ParenthesizedCollectReturn)?;
            return Ok(ExprPlan::ParenthesizedCollect {
                span,
                call: Box::new(call),
            });
        }
        if let ast::Expr::Unary {
            span,
            op: ast::UnOp::Len,
            expr: operand,
        } = expr
        {
            if let Some(length) = self.plan_table_length(*span, operand)? {
                return Ok(length);
            }
            if self.length_operand_class(operand) != Some(ExprClass::String) {
                return Err(self.unsupported_expr(operand.span(), STRING_LENGTH_OPERAND));
            }
            let (operand, call) =
                self.plan_length_call(*span, operand, HostOrigin::StringLength)?;
            return Ok(ExprPlan::StringLength {
                span: *span,
                operand,
                call,
            });
        }
        if let Some(concat) = self.plan_concat(expr)? {
            return Ok(concat);
        }
        if let Some(index) = number_read::index_in_value(expr) {
            return Err(self.unsupported_expr(index, number_read::POSITION));
        }
        if let Some((span, lhs, nil_span)) = nil_comparison(expr) {
            return self.plan_next_comparison(span, lhs, nil_span, SiteOrigin::ReturnNilComparison);
        }
        // A bare name can return a number, a checked string result, or the
        // Boolean captured by the exact top-level snapshot suffix.
        if let ast::Expr::Name { span, name } = expr {
            let returnable = self
                .unit
                .use_at(*span)
                .and_then(|use_site| use_site.binding)
                .is_some_and(|binding| {
                    return_local_admitted(self.unit, &self.bindings, binding, *span)
                });
            if returnable {
                let value = self.plan_local_name(*span, name)?;
                return Ok(value);
            }
            return Err(self.unsupported_expr(*span, "non-call return value"));
        }
        // A single bare decimal token is the one literal shape this return
        // position admits. `plan_value` owns the token's kind gate, its binary64
        // conversion and the AST/plan ledger entries, so this path adds no
        // second lowering. The terminal value must also be finite: a decimal
        // exponent can overflow to an infinity that the seal would refuse when
        // it re-derives the same token.
        if let ast::Expr::Number {
            kind: ast::NumberKind::Integer | ast::NumberKind::Float,
            ..
        } = expr
        {
            let planned = self.plan_value(expr)?;
            if matches!(&planned, ExprPlan::Number { value, .. } if !value.is_finite()) {
                return Err(self.unsupported_expr(planned.span(), "non-finite number literal"));
            }
            return Ok(planned);
        }
        // An addition is not a return value here: `ReturnScalar` observes a
        // number local or a call, and a chain is neither. Refusing it before
        // `plan_call_expr` keeps this diagnostic instead of the call-shaped one
        // that function would produce for a non-chain expression.
        if let Some(check) = weak_value_entry::plan_expr(self, expr)? {
            return Ok(check);
        }
        if matches!(expr, ast::Expr::BinaryChain { .. }) {
            return Err(self.unsupported_expr(expr.span(), "non-call return value"));
        }
        let value = self.plan_call_expr(expr, SiteOrigin::ReturnValue)?;
        let ExprPlan::Call { site, .. } = value else {
            return Err(self.unsupported_expr(expr.span(), "non-call return value"));
        };
        let Some(planned) = self.sites.get(site as usize) else {
            return Err(self.unsupported_expr(expr.span(), "return site out of range"));
        };
        let op = planned.decision.op();
        if !(op.admits_origin(SiteOrigin::ReturnValue)
            || self.ordinary_chunk
                && op == BuiltinOp::CollectGarbageCollect
                // The tail call discards the guest frame. Only admit cases
                // where this cannot change the collection's local table roots.
                && planned.roots.is_empty()
                && terminal_collect(self.unit, planned.span, planned.callee_span, &planned.args)
                    == Some(TerminalCollect::Bare)
            || self.ordinary_chunk
                && op == BuiltinOp::CollectGarbageStep
                && terminal_large_step(self.unit, expr.span())
            || pacing_setter_admits_origin(self.unit, planned, SiteOrigin::ReturnValue))
        {
            return Err(self.unsupported_expr(expr.span(), "call not admitted as a return value"));
        }
        Ok(value)
    }

    fn declare_binding(
        &mut self,
        name: &ast::Name,
        kind: BindingKindPlan,
        expected: resolve::BindingKind,
    ) -> Result<BindingId, PlanError> {
        let Some(binding) = self
            .unit
            .resolution()
            .bindings
            .iter()
            .position(|binding| binding.span == name.span && binding.name == name.bytes)
        else {
            return Err(self.err(
                name.span,
                PlanErrorKind::ForeignBinding {
                    binding: usize::MAX,
                },
            ));
        };
        let resolved = &self.unit.resolution().bindings[binding];
        if resolved.function_id != 0 || resolved.kind != expected {
            return Err(self.unsupported_stmt(name.span, "non-chunk local binding"));
        }
        if binding != self.bindings.len() {
            return Err(self.err(
                name.span,
                PlanErrorKind::LocalDeclarationMismatch { binding },
            ));
        }
        self.budget
            .add_binding(self.profile.caps, name.span, self.unit)?;
        self.bindings.push(BindingPlan {
            id: binding,
            name: String::from_utf8_lossy(&name.bytes).into_owned(),
            decl_span: name.span,
            scope_id: resolved.scope_id,
            kind,
            visible_from: resolved.visible_from,
            visible_to: resolved.visible_to,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(binding);
        }
        Ok(binding)
    }
}

fn stmt_span(stmt: &ast::Stmt) -> ast::Span {
    match stmt {
        ast::Stmt::Empty { span }
        | ast::Stmt::Do { span, .. }
        | ast::Stmt::While { span, .. }
        | ast::Stmt::Repeat { span, .. }
        | ast::Stmt::If { span, .. }
        | ast::Stmt::NumericFor { span, .. }
        | ast::Stmt::GenericFor { span, .. }
        | ast::Stmt::Local { span, .. }
        | ast::Stmt::LocalFunction { span, .. }
        | ast::Stmt::Function { span, .. }
        | ast::Stmt::Assign { span, .. }
        | ast::Stmt::CompoundAssign { span, .. }
        | ast::Stmt::Call { span, .. }
        | ast::Stmt::Label { span, .. }
        | ast::Stmt::Goto { span, .. }
        | ast::Stmt::Break { span }
        | ast::Stmt::Continue { span }
        | ast::Stmt::Return { span, .. } => *span,
    }
}

/// Exact structural node kinds. The AST walker and the plan walker emit the
/// same kind for the same admitted node; the sequences must match one-to-one
/// in kind and span.
#[derive(Clone, Debug, PartialEq, Eq)]
enum NodeKind {
    ExprUnpack,
    UnpackNamespace,
    UnpackMember,
    UnpackName,
    UnpackArguments,
    ExprPackTable,
    PackReceiver,
    PackMember,
    PackArguments,
    StmtEmpty,
    StmtLocal,
    StmtAssign,
    StmtCall,
    StmtReturn,
    StmtDo,
    StmtIf,
    StmtWhile,
    StmtNumericFor,
    StmtGenericFor,
    ForIndex,
    StmtBreak,
    ExprNil,
    ExprBool(bool),
    ExprNumber(u64),
    ExprString(Vec<u8>),
    ExprName,
    ExprTable,
    ExprCall,
    ExprParenthesizedCollect,
    ExprIndex,
    ExprNamedField(Vec<u8>),
    ExprEqualsNil,
    ExprNotEqualsNil,
    ExprLogicalAnd,
    ExprLogicalOr,
    // Distinct kinds keep the shape ledger from conflating `+` and `-`, and
    // from conflating `*` and `/`.
    ExprBinaryAdd,
    ExprBinarySub,
    ExprBinaryMul,
    ExprBinaryDiv,
    ExprConcatStrings,
    ExprStringLength,
    ExprNumericLt,
    ExprNumericGt,
    TargetName,
    TargetField(Vec<u8>),
    TargetIndex,
    FieldIndex,
    FieldName,
    FieldItem,
    /// Shape-only boundary closing a nested statement block. Both walkers push
    /// it after the block's last node, so a statement's position relative to
    /// the block end is compared instead of a flat, boundary-free node list.
    /// It is not a planned node (`counted_nodes` excludes it), so the
    /// `ast_nodes`/`plan_nodes` cap arithmetic is unchanged, and it never
    /// reaches `emit.rs` or the VMBC.
    ///
    /// The mechanism is per-block, not per-`if`: the next admitted nested form
    /// (`while`) pushes the same sentinel after its body without a new rule.
    BlockEnd,
    AstOther(&'static str),
}

impl NodeKind {
    /// Boundary entries delimit a block in the shape vectors but are not AST
    /// or plan nodes. Everything that counts nodes must skip them.
    fn is_block_end(&self) -> bool {
        matches!(self, Self::BlockEnd)
    }
}

fn ast_block_shape(block: &ast::Block, out: &mut Vec<(NodeKind, ast::Span)>) {
    for stmt in &block.stmts {
        match stmt {
            ast::Stmt::Empty { span } => out.push((NodeKind::StmtEmpty, *span)),
            ast::Stmt::Local { span, values, .. } => {
                out.push((NodeKind::StmtLocal, *span));
                for value in &values.exprs {
                    // A negated canonical integer is planned as one number at
                    // the unary span, matching `plan_value`'s number arm.
                    if let Some(number) = negated_canonical_integer(value) {
                        out.push((NodeKind::ExprNumber(number.to_bits()), value.span()));
                    } else {
                        ast_expr_shape(value, out);
                    }
                }
            }
            ast::Stmt::Assign {
                span,
                targets,
                values,
                ..
            } => {
                out.push((NodeKind::StmtAssign, *span));
                for target in targets {
                    ast_target_shape(target, out);
                }
                for value in &values.exprs {
                    ast_expr_shape(value, out);
                }
            }
            ast::Stmt::Call { span, call } => {
                out.push((NodeKind::StmtCall, *span));
                ast_expr_shape_at(call, out, true);
            }
            ast::Stmt::Return { span, values, .. } => {
                out.push((NodeKind::StmtReturn, *span));
                for value in &values.exprs {
                    if let Some((span, call)) = parenthesized_collect_call(value) {
                        out.push((NodeKind::ExprParenthesizedCollect, span));
                        ast_expr_shape(call, out);
                    } else {
                        ast_expr_shape(value, out);
                    }
                }
            }
            ast::Stmt::Do { span, body } => {
                out.push((NodeKind::StmtDo, *span));
                ast_block_shape(body, out);
                out.push((NodeKind::BlockEnd, *span));
            }
            // The descent through an `if` is the whole point of this stage: a
            // flat statement list that skips the body would still match a plan
            // walk that skips it too, leaving the sealer blind to the branch.
            // The `BlockEnd` entry closes each arm so a statement moved past
            // the end of the arm cannot match a plan that kept it inside.
            ast::Stmt::If {
                span,
                arms,
                else_body,
            } => {
                out.push((NodeKind::StmtIf, *span));
                for arm in arms {
                    ast_expr_shape(&arm.cond, out);
                    ast_block_shape(&arm.body, out);
                    out.push((NodeKind::BlockEnd, *span));
                }
                if let Some(body) = else_body {
                    ast_block_shape(body, out);
                    out.push((NodeKind::BlockEnd, *span));
                }
            }
            ast::Stmt::While { span, cond, body } => {
                out.push((NodeKind::StmtWhile, *span));
                ast_expr_shape(cond, out);
                ast_block_shape(body, out);
                out.push((NodeKind::BlockEnd, *span));
            }
            ast::Stmt::NumericFor {
                span,
                name,
                start,
                limit,
                step,
                body,
            } => {
                out.push((NodeKind::StmtNumericFor, *span));
                for expr in [start, limit].into_iter().chain(step) {
                    if let Some(value) = number_read::decimal_key(expr) {
                        out.push((NodeKind::ExprNumber(value.to_bits()), expr.span()));
                    } else {
                        ast_expr_shape(expr, out);
                    }
                }
                out.push((NodeKind::ForIndex, name.span));
                ast_block_shape(body, out);
                out.push((NodeKind::BlockEnd, *span));
            }
            ast::Stmt::GenericFor {
                span,
                names,
                iters,
                body,
            } => {
                out.push((NodeKind::StmtGenericFor, *span));
                for name in names {
                    out.push((NodeKind::ForIndex, name.span));
                }
                for iterator in &iters.exprs {
                    ast_expr_shape(iterator, out);
                }
                ast_block_shape(body, out);
                out.push((NodeKind::BlockEnd, *span));
            }
            ast::Stmt::Break { span } => out.push((NodeKind::StmtBreak, *span)),
            other => out.push((NodeKind::AstOther("stmt"), stmt_span(other))),
        }
    }
}

fn ast_target_shape(target: &ast::AssignTarget, out: &mut Vec<(NodeKind, ast::Span)>) {
    match target {
        ast::AssignTarget::Name(name) => out.push((NodeKind::TargetName, name.span)),
        ast::AssignTarget::Field {
            span, table, name, ..
        } => {
            out.push((NodeKind::TargetField(name.bytes.clone()), *span));
            ast_expr_shape(table, out);
        }
        ast::AssignTarget::Index {
            span, table, key, ..
        } => {
            out.push((NodeKind::TargetIndex, *span));
            ast_expr_shape(table, out);
            ast_expr_shape(key, out);
        }
    }
}

const IF_CONDITION_SHAPE: &str = "if condition must be a numeric < or an == against nil";

pub(super) const NUMERIC_FOR_INSTRUCTIONS: u32 = 4;
const FOR_BOUND_SHAPE: &str = "numeric for bound must be a finite decimal literal in -32..=32";
// The refusal text still names only the original spellings because the frozen
// spike tests pin that string; the gate itself now accepts any canonical
// non-zero integer literal whose magnitude is at most 32.
const FOR_STEP_SHAPE: &str = "numeric for step must be the literal 1 or -1";

/// A canonical decimal integer spelling of a non-zero step in `-32..=32`.
/// A leading zero, a plus sign, a hexadecimal form, or a float spelling is
/// not this proof, even when it converts to the same number. The planned
/// value must be that integer.
fn proven_numeric_for_step(spelling: &str, value: f64) -> bool {
    let (negative, digits) = match spelling.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, spelling),
    };
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return false;
    }
    let Ok(magnitude) = digits.parse::<i32>() else {
        return false;
    };
    if !(1..=32).contains(&magnitude) {
        return false;
    }
    let signed = if negative { -magnitude } else { magnitude };
    value == f64::from(signed)
}

/// A chunk-local numeric bound whose single initialiser is a canonical
/// decimal integer in `-32..=32`, and whose every use is a numeric-for bound
/// in this chunk. A reassignment, a second binding of the same name, another
/// read, a float or hexadecimal spelling, and a value outside that range are
/// not this proof. Another read stays out so lowering the bound cannot leave
/// a slot load observing the same binding.
fn proven_constant_local_bound(
    unit: &Unit<'_>,
    span: ast::Span,
    binding: BindingId,
) -> Option<f64> {
    let resolved = unit.resolution().bindings.get(binding)?;
    if resolved.kind != resolve::BindingKind::Local
        || resolved.function_id != 0
        || resolved.const_binding
        || span.start < resolved.visible_from
        || span.start >= resolved.visible_to
    {
        return None;
    }
    if unit
        .resolution()
        .bindings
        .iter()
        .any(|other| other.name == resolved.name && other.span != resolved.span)
    {
        return None;
    }
    if binding_is_assigned(unit, binding) || !only_numeric_for_bound_uses(unit, binding) {
        return None;
    }
    let initializer = chunk_local_initializer(unit, resolved)?;
    canonical_integer_initializer(unit, initializer).map(f64::from)
}

fn chunk_local_initializer<'a>(
    unit: &'a Unit<'_>,
    resolved: &resolve::Binding,
) -> Option<&'a ast::Expr> {
    for stmt in &unit.chunk().body.stmts {
        let ast::Stmt::Local { names, values, .. } = stmt else {
            continue;
        };
        let [name] = names.as_slice() else {
            continue;
        };
        if name.const_binding || name.name.span != resolved.span || name.name.bytes != resolved.name
        {
            continue;
        }
        let [initializer] = values.exprs.as_slice() else {
            return None;
        };
        return Some(initializer);
    }
    None
}

/// One unary minus of a canonical decimal integer in `1..=2^53`, as the
/// signed binary64 value.
///
/// The operand is `NumberKind::Integer`, digits only, with no leading zero,
/// and its canonical spelling is that source text. Zero is a canonical
/// integer, but `-0` is not this spelling. A second minus, a float, a
/// hexadecimal token, a name, parentheses and arithmetic fail the match and
/// keep the caller's existing refusal.
fn negated_canonical_integer(expr: &ast::Expr) -> Option<f64> {
    const EXACT_INTEGER: u64 = 1 << 53;
    let ast::Expr::Unary {
        op: ast::UnOp::Neg,
        expr,
        ..
    } = expr
    else {
        return None;
    };
    let ast::Expr::Number {
        raw,
        kind: ast::NumberKind::Integer,
        ..
    } = expr.as_ref()
    else {
        return None;
    };
    let bytes = raw.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes != b"0" && bytes[0] == b'0' {
        return None;
    }
    let magnitude = raw.parse::<f64>().ok()?;
    if !magnitude.is_finite()
        || magnitude.fract() != 0.0
        || magnitude == 0.0
        || magnitude > EXACT_INTEGER as f64
    {
        return None;
    }
    let rendered = (magnitude as i64).to_string();
    (rendered == *raw).then_some(-magnitude)
}

/// A `*`/`/` chain, including a mixed chain and a chain longer than three
/// factors. Modulo and every other operator stay with `plan_number_value`.
fn product_operator_steps(expr: &ast::Expr) -> Option<(&ast::Expr, &[ast::BinStep])> {
    let ast::Expr::BinaryChain { base, steps, .. } = expr else {
        return None;
    };
    if steps.is_empty()
        || steps
            .iter()
            .any(|step| !matches!(step.op, ast::BinOp::Mul | ast::BinOp::Div))
    {
        return None;
    }
    Some((base, steps))
}

/// Two or three factors of one operator, either all `*` or all `/`.
fn same_operator_product(expr: &ast::Expr) -> Option<(ast::BinOp, Vec<&ast::Expr>)> {
    let (base, steps) = product_operator_steps(expr)?;
    let op = steps[0].op;
    if steps.len() > 2 || steps.iter().any(|step| step.op != op) {
        return None;
    }
    let mut factors = Vec::with_capacity(1 + steps.len());
    factors.push(base);
    factors.extend(steps.iter().map(|step| &step.expr));
    Some((op, factors))
}

/// Digits only, no leading zero except `0`, exact in binary64, and the
/// canonical spelling of that value. `2^53` is included when the spelling
/// matches; a float, a hex token, and a leading zero are not.
fn canonical_product_integer(spelling: &str) -> Option<f64> {
    const EXACT_INTEGER: u64 = 1 << 53;
    let bytes = spelling.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if bytes != b"0" && bytes[0] == b'0' {
        return None;
    }
    let value = spelling.parse::<f64>().ok()?;
    if !value.is_finite() || value.fract() != 0.0 || value.abs() > EXACT_INTEGER as f64 {
        return None;
    }
    let rendered = (value as i64).to_string();
    (rendered == spelling).then_some(value)
}

/// True when every use of this const local is a direct factor of a
/// same-operator product initializer. The declaration is then planned as a
/// number local so the product proof can refuse the operand at its use span.
/// A use in addition, subtraction, a return, or anywhere else keeps the
/// declaration refusal.
fn const_local_only_product_operand(unit: &Unit<'_>, name: &ast::Name) -> bool {
    let Some(binding) = unit
        .resolution()
        .bindings
        .iter()
        .position(|binding| binding.span == name.span && binding.const_binding)
    else {
        return false;
    };
    let uses: Vec<_> = unit
        .resolution()
        .uses
        .iter()
        .filter(|site| site.binding == Some(binding))
        .collect();
    !uses.is_empty()
        && uses.iter().all(|site| {
            site.function_id == 0 && product_initializer_factor(&unit.chunk().body, site.span)
        })
}

fn product_initializer_factor(block: &ast::Block, use_span: ast::Span) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        ast::Stmt::Local { values, .. } => {
            let [expr] = values.exprs.as_slice() else {
                return false;
            };
            same_operator_product(expr)
                .is_some_and(|(_, factors)| factors.iter().any(|factor| factor.span() == use_span))
        }
        ast::Stmt::Do { body, .. }
        | ast::Stmt::While { body, .. }
        | ast::Stmt::Repeat { body, .. }
        | ast::Stmt::NumericFor { body, .. }
        | ast::Stmt::GenericFor { body, .. } => product_initializer_factor(body, use_span),
        ast::Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter()
                .any(|arm| product_initializer_factor(&arm.body, use_span))
                || else_body
                    .as_ref()
                    .is_some_and(|body| product_initializer_factor(body, use_span))
        }
        _ => false,
    })
}

fn local_initializer_at(block: &ast::Block, span: ast::Span) -> Option<&ast::Expr> {
    for stmt in &block.stmts {
        match stmt {
            ast::Stmt::Local { values, .. } => {
                if let [expr] = values.exprs.as_slice()
                    && expr.span() == span
                {
                    return Some(expr);
                }
            }
            ast::Stmt::Do { body, .. }
            | ast::Stmt::While { body, .. }
            | ast::Stmt::Repeat { body, .. }
            | ast::Stmt::NumericFor { body, .. }
            | ast::Stmt::GenericFor { body, .. } => {
                if let Some(found) = local_initializer_at(body, span) {
                    return Some(found);
                }
            }
            ast::Stmt::If {
                arms, else_body, ..
            } => {
                for arm in arms {
                    if let Some(found) = local_initializer_at(&arm.body, span) {
                        return Some(found);
                    }
                }
                if let Some(body) = else_body
                    && let Some(found) = local_initializer_at(body, span)
                {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn canonical_integer_initializer(unit: &Unit<'_>, expr: &ast::Expr) -> Option<i32> {
    let spelling = unit.text(expr.span());
    let integer = canonical_bound_integer(spelling)?;
    let (negative, token) = match expr {
        ast::Expr::Number {
            kind: ast::NumberKind::Integer,
            raw,
            ..
        } => (false, raw.as_str()),
        ast::Expr::Unary {
            op: ast::UnOp::Neg,
            expr,
            ..
        } => match expr.as_ref() {
            ast::Expr::Number {
                kind: ast::NumberKind::Integer,
                raw,
                ..
            } => (true, raw.as_str()),
            _ => return None,
        },
        _ => return None,
    };
    let digits = spelling.strip_prefix('-').unwrap_or(spelling);
    if negative != spelling.starts_with('-') || digits != token {
        return None;
    }
    Some(integer)
}

/// Canonical decimal integer spelling in `-32..=32`, excluding `-0` and a
/// leading zero. The same digit rule as [`proven_numeric_for_step`], with the
/// bound range instead of the step range.
fn canonical_bound_integer(spelling: &str) -> Option<i32> {
    let (negative, digits) = match spelling.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, spelling),
    };
    if digits.is_empty()
        || !digits.bytes().all(|byte| byte.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    let magnitude = digits.parse::<i32>().ok()?;
    if negative && magnitude == 0 {
        return None;
    }
    let signed = if negative { -magnitude } else { magnitude };
    (-32..=32).contains(&signed).then_some(signed)
}

fn numeric_for_bound_decl(unit: &Unit<'_>, name: &ast::Name) -> bool {
    let Some(binding) = unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span
            && binding.name == name.bytes
            && binding.kind == resolve::BindingKind::Local
    }) else {
        return false;
    };
    unit.chunk().body.stmts.iter().any(|stmt| {
        let ast::Stmt::NumericFor { start, limit, .. } = stmt else {
            return false;
        };
        expr_names_binding(unit, start, binding) || expr_names_binding(unit, limit, binding)
    })
}

fn expr_names_binding(unit: &Unit<'_>, expr: &ast::Expr, binding: BindingId) -> bool {
    let ast::Expr::Name { span, .. } = expr else {
        return false;
    };
    unit.use_at(*span).and_then(|site| site.binding) == Some(binding)
}

/// True when every resolved use of `binding` is a start or limit of a
/// chunk-level numeric for. A return or a body read is a different observation
/// and is not lowered with the bound.
fn only_numeric_for_bound_uses(unit: &Unit<'_>, binding: BindingId) -> bool {
    let mut bound_spans = Vec::new();
    for stmt in &unit.chunk().body.stmts {
        let ast::Stmt::NumericFor { start, limit, .. } = stmt else {
            continue;
        };
        for expr in [start, limit] {
            if expr_names_binding(unit, expr, binding)
                && let ast::Expr::Name { span, .. } = expr
            {
                bound_spans.push(*span);
            }
        }
    }
    !bound_spans.is_empty()
        && unit
            .resolution()
            .uses
            .iter()
            .all(|site| site.binding != Some(binding) || bound_spans.contains(&site.span))
}

fn binding_is_assigned(unit: &Unit<'_>, binding: BindingId) -> bool {
    unit.chunk()
        .body
        .stmts
        .iter()
        .any(|stmt| stmt_assigns_binding(unit, stmt, binding))
}

fn stmt_assigns_binding(unit: &Unit<'_>, stmt: &ast::Stmt, binding: BindingId) -> bool {
    match stmt {
        ast::Stmt::Empty { .. }
        | ast::Stmt::Label { .. }
        | ast::Stmt::Goto { .. }
        | ast::Stmt::Break { .. }
        | ast::Stmt::Continue { .. } => false,
        ast::Stmt::Do { body, .. } => block_assigns_binding(unit, body, binding),
        ast::Stmt::While { cond, body, .. } => {
            expr_assigns_binding(unit, cond, binding) || block_assigns_binding(unit, body, binding)
        }
        ast::Stmt::Repeat { body, until, .. } => {
            block_assigns_binding(unit, body, binding) || expr_assigns_binding(unit, until, binding)
        }
        ast::Stmt::If {
            arms, else_body, ..
        } => {
            arms.iter().any(|arm| {
                expr_assigns_binding(unit, &arm.cond, binding)
                    || block_assigns_binding(unit, &arm.body, binding)
            }) || else_body
                .as_ref()
                .is_some_and(|body| block_assigns_binding(unit, body, binding))
        }
        ast::Stmt::NumericFor {
            start,
            limit,
            step,
            body,
            ..
        } => {
            expr_assigns_binding(unit, start, binding)
                || expr_assigns_binding(unit, limit, binding)
                || step
                    .as_ref()
                    .is_some_and(|step| expr_assigns_binding(unit, step, binding))
                || block_assigns_binding(unit, body, binding)
        }
        ast::Stmt::GenericFor { iters, body, .. } => {
            iters
                .exprs
                .iter()
                .any(|expr| expr_assigns_binding(unit, expr, binding))
                || block_assigns_binding(unit, body, binding)
        }
        ast::Stmt::Local { values, .. } => values
            .exprs
            .iter()
            .any(|expr| expr_assigns_binding(unit, expr, binding)),
        ast::Stmt::LocalFunction { func, .. } => block_assigns_binding(unit, &func.body, binding),
        ast::Stmt::Function { name, body, .. } => {
            let assigned = !name.external
                && name.method.is_none()
                && name.segments.len() == 1
                && name_assigns_binding(unit, &name.segments[0], binding);
            assigned || block_assigns_binding(unit, &body.body, binding)
        }
        ast::Stmt::Assign {
            targets, values, ..
        } => {
            targets
                .iter()
                .any(|target| target_assigns_binding(unit, target, binding))
                || values
                    .exprs
                    .iter()
                    .any(|expr| expr_assigns_binding(unit, expr, binding))
        }
        ast::Stmt::CompoundAssign { target, value, .. } => {
            target_assigns_binding(unit, target, binding)
                || expr_assigns_binding(unit, value, binding)
        }
        ast::Stmt::Call { call, .. } => expr_assigns_binding(unit, call, binding),
        ast::Stmt::Return { values, .. } => values
            .exprs
            .iter()
            .any(|expr| expr_assigns_binding(unit, expr, binding)),
    }
}

fn block_assigns_binding(unit: &Unit<'_>, block: &ast::Block, binding: BindingId) -> bool {
    block
        .stmts
        .iter()
        .any(|stmt| stmt_assigns_binding(unit, stmt, binding))
}

fn name_assigns_binding(unit: &Unit<'_>, name: &ast::Name, binding: BindingId) -> bool {
    unit.use_at(name.span).and_then(|site| site.binding) == Some(binding)
}

fn target_assigns_binding(unit: &Unit<'_>, target: &ast::AssignTarget, binding: BindingId) -> bool {
    match target {
        ast::AssignTarget::Name(name) => name_assigns_binding(unit, name, binding),
        ast::AssignTarget::Field { table, .. } => expr_assigns_binding(unit, table, binding),
        ast::AssignTarget::Index { table, key, .. } => {
            expr_assigns_binding(unit, table, binding) || expr_assigns_binding(unit, key, binding)
        }
    }
}

fn expr_assigns_binding(unit: &Unit<'_>, expr: &ast::Expr, binding: BindingId) -> bool {
    match expr {
        ast::Expr::Nil { .. }
        | ast::Expr::Bool { .. }
        | ast::Expr::Number { .. }
        | ast::Expr::String { .. }
        | ast::Expr::Vararg { .. }
        | ast::Expr::Name { .. } => false,
        ast::Expr::Paren { inner, .. } | ast::Expr::Unary { expr: inner, .. } => {
            expr_assigns_binding(unit, inner, binding)
        }
        ast::Expr::Binary { left, right, .. } => {
            expr_assigns_binding(unit, left, binding) || expr_assigns_binding(unit, right, binding)
        }
        ast::Expr::BinaryChain { base, steps, .. } => {
            expr_assigns_binding(unit, base, binding)
                || steps
                    .iter()
                    .any(|step| expr_assigns_binding(unit, &step.expr, binding))
        }
        ast::Expr::Ternary {
            cond,
            then_expr,
            else_expr,
            ..
        } => {
            expr_assigns_binding(unit, cond, binding)
                || expr_assigns_binding(unit, then_expr, binding)
                || expr_assigns_binding(unit, else_expr, binding)
        }
        ast::Expr::SuffixChain { base, steps, .. } => {
            expr_assigns_binding(unit, base, binding)
                || steps
                    .iter()
                    .any(|step| suffix_assigns_binding(unit, step, binding))
        }
        ast::Expr::Function { body, .. } => block_assigns_binding(unit, &body.body, binding),
        ast::Expr::ShortFunction { body, .. } => match body.as_ref() {
            ast::ShortBody::Expr(expr) => expr_assigns_binding(unit, expr, binding),
            ast::ShortBody::Block(block) => block_assigns_binding(unit, block, binding),
        },
        ast::Expr::Table { fields, .. } => fields
            .iter()
            .any(|field| field_assigns_binding(unit, field, binding)),
    }
}

fn suffix_assigns_binding(unit: &Unit<'_>, step: &ast::Suffix, binding: BindingId) -> bool {
    match step {
        ast::Suffix::Field { .. } => false,
        ast::Suffix::Index { key, .. } => expr_assigns_binding(unit, key, binding),
        ast::Suffix::Call { args, .. } | ast::Suffix::Method { args, .. } => {
            args_assign_binding(unit, args, binding)
        }
    }
}

fn args_assign_binding(unit: &Unit<'_>, args: &ast::Args, binding: BindingId) -> bool {
    match args {
        ast::Args::List(list) => list
            .exprs
            .iter()
            .any(|expr| expr_assigns_binding(unit, expr, binding)),
        ast::Args::String { .. } => false,
        ast::Args::Table { fields, .. } => fields
            .iter()
            .any(|field| field_assigns_binding(unit, field, binding)),
    }
}

fn field_assigns_binding(unit: &Unit<'_>, field: &ast::Field, binding: BindingId) -> bool {
    match field {
        ast::Field::Index { key, value, .. } => {
            expr_assigns_binding(unit, key, binding) || expr_assigns_binding(unit, value, binding)
        }
        ast::Field::Name { value, .. } | ast::Field::Item { value, .. } => {
            expr_assigns_binding(unit, value, binding)
        }
    }
}

/// A proven local bound is lowered to the resolved constant after the shape
/// ledger has matched the source name. The emitter's existing number path
/// then loads that constant, so the comparisons agree with the trip count
/// computed from the same value. Literal bounds are not rewritten.
fn lower_proven_numeric_for_bounds(unit: &Unit<'_>, chunk: &mut BlockPlan) {
    for stmt in &mut chunk.stmts {
        let PlanStmt::NumericFor { start, limit, .. } = stmt else {
            continue;
        };
        lower_proven_local_bound(unit, start);
        lower_proven_local_bound(unit, limit);
    }
}

fn lower_proven_local_bound(unit: &Unit<'_>, expr: &mut ExprPlan) {
    let (span, binding) = match expr {
        ExprPlan::Local { span, binding, .. } => (*span, *binding),
        _ => return,
    };
    let Some(value) = proven_constant_local_bound(unit, span, binding) else {
        return;
    };
    *expr = ExprPlan::Number { span, value };
}

#[derive(Clone, Copy)]
struct NumericForProof {
    start: f64,
    step: f64,
    trips: u32,
}

fn numeric_for_header(
    unit: &Unit<'_>,
    span: ast::Span,
    start: &ExprPlan,
    limit: &ExprPlan,
    step: Option<&ExprPlan>,
    exact_length: Option<u32>,
    phase: Phase,
) -> Result<NumericForProof, PlanError> {
    let expr_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    let bound = |expr: &ExprPlan| match expr {
        ExprPlan::Number { value, .. } if (-32.0..=32.0).contains(value) => Ok(*value),
        ExprPlan::Local { span, binding, .. } => proven_constant_local_bound(unit, *span, *binding)
            .ok_or_else(|| expr_error(*span, FOR_BOUND_SHAPE)),
        _ => Err(expr_error(expr.span(), FOR_BOUND_SHAPE)),
    };
    let start = bound(start)?;
    let mut index = start;
    let limit = match exact_length {
        Some(length) => f64::from(length),
        None => bound(limit)?,
    };
    let step = match step {
        None => 1.0,
        Some(ExprPlan::Number { span, value })
            if proven_numeric_for_step(unit.text(*span), *value) =>
        {
            *value
        }
        Some(expr) => return Err(expr_error(expr.span(), FOR_STEP_SHAPE)),
    };
    // Mirror Lua and the native loop: repeatedly add in binary64, rather
    // than deriving a count from a rounded subtraction of the bounds.
    let mut trips = 0;
    while if step > 0.0 {
        index <= limit
    } else {
        index >= limit
    } {
        if trips == 32 {
            return Err(error(
                unit,
                phase,
                span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "numeric for exceeds 32 trips",
                },
            ));
        }
        trips += 1;
        index += step;
    }
    Ok(NumericForProof { start, step, trips })
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct IpairsSourceProof {
    empty_metatable: bool,
    table_binding: BindingId,
    index_binding: BindingId,
    value_binding: BindingId,
    iterator_span: ast::Span,
    callee_span: ast::Span,
    receiver_span: ast::Span,
    limit: u32,
}

fn resolved_declaration(
    unit: &Unit<'_>,
    name: &ast::Name,
    kind: resolve::BindingKind,
) -> Option<BindingId> {
    unit.resolution().bindings.iter().position(|binding| {
        binding.span == name.span && binding.kind == kind && binding.function_id == 0
    })
}

/// Recognize the one permitted attachment to the receiver. The metatable
/// must be a distinct, fresh `{}` local with no other use before the loop
/// ends. Each traversal proof still accounts for the rest of its prefix and
/// loop body, so this witness cannot excuse an alias or a second attachment.
fn empty_iteration_metatable(
    unit: &Unit<'_>,
    prefix: &[ast::Stmt],
    loop_span: ast::Span,
    receiver: BindingId,
) -> Option<(usize, BindingId)> {
    let attachment = |(index, stmt): (usize, &ast::Stmt)| {
        let ast::Stmt::Call {
            call: ast::Expr::SuffixChain { base, steps, .. },
            ..
        } = stmt
        else {
            return None;
        };
        let ast::Expr::Name { span, name } = base.as_ref() else {
            return None;
        };
        if name.bytes != b"setmetatable" {
            return None;
        }
        let callee = unit.use_at(*span)?;
        if callee.binding.is_some()
            || callee.function_id != 0
            || unit.resolution().bindings.iter().any(|binding| {
                binding.name == b"_ENV"
                    && binding.function_id == 0
                    && binding.visible_from <= span.start
                    && span.start < binding.visible_to
            })
        {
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
        let [
            ast::Expr::Name { span: owner, .. },
            ast::Expr::Name { span: meta, .. },
        ] = args.exprs.as_slice()
        else {
            return None;
        };
        if unit.use_at(*owner)?.binding != Some(receiver) {
            return None;
        }
        let binding = unit.use_at(*meta)?.binding?;
        if binding == receiver
            || unit.resolution().uses.iter().any(|site| {
                site.binding == Some(binding)
                    && site.span.start < loop_span.end
                    && site.span != *meta
            })
        {
            return None;
        }
        prefix[..index]
            .iter()
            .any(|stmt| fresh_empty_iteration_local(unit, stmt) == Some(binding))
            .then_some((index, binding))
    };
    prefix.iter().enumerate().find_map(attachment)
}

fn fresh_empty_iteration_local(unit: &Unit<'_>, stmt: &ast::Stmt) -> Option<BindingId> {
    let ast::Stmt::Local { names, values, .. } = stmt else {
        return None;
    };
    let ([name], [ast::Expr::Table { fields, .. }]) = (names.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    if name.const_binding || !fields.is_empty() {
        return None;
    }
    resolved_declaration(unit, &name.name, resolve::BindingKind::Local)
}

/// The one extra effect that preserves the closed iteration proof: a full
/// collection after the attachment and all writes, with both original table
/// bindings still in scope. The ordinary collection site builds their root
/// packet; Validate independently checks that site's complete visible roots.
fn empty_iteration_collection(
    unit: &Unit<'_>,
    prefix: &[ast::Stmt],
    receiver: BindingId,
    attachment: Option<(usize, BindingId)>,
) -> Option<usize> {
    let (attach, meta) = attachment?;
    let (index, ast::Stmt::Call { call, .. }) = prefix
        .iter()
        .enumerate()
        .rfind(|(_, stmt)| !matches!(stmt, ast::Stmt::Empty { .. }))?
    else {
        return None;
    };
    let (_, args) = direct_builtin_call(unit, call, b"collectgarbage")?;
    if index <= attach
        || !(matches!(args, [ast::Expr::String { bytes, .. }] if bytes == b"collect")
            || default_collect_arguments(args))
    {
        return None;
    }
    let at = call.span().start;
    [receiver, meta]
        .into_iter()
        .all(|id| {
            let binding = &unit.resolution().bindings[id];
            binding.function_id == 0 && binding.visible_from <= at && at < binding.visible_to
        })
        .then_some(index)
}

// In the attachment slice, unrelated prefix statements may only introduce
// numeric locals or the proven empty metatable, apart from the separately
// proved final collection. Indirect effects may not mention the receiver.
fn allowed_empty_iteration_prefix(unit: &Unit<'_>, stmt: &ast::Stmt, meta: BindingId) -> bool {
    if matches!(stmt, ast::Stmt::Empty { .. })
        || fresh_empty_iteration_local(unit, stmt) == Some(meta)
    {
        return true;
    }
    let ast::Stmt::Local { names, values, .. } = stmt else {
        return false;
    };
    let ([_], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
        return false;
    };
    number_read::decimal_key(value).is_some_and(f64::is_finite)
}

/// Recognize only an unshadowed `ipairs` call over one directly bound table
/// whose closed prefix can be reconstructed from the source before the loop.
/// Any unknown use or mutation leaves the established generic-for refusal in
/// place; this proof never guesses from a table's spelling or contents.
fn prove_ipairs_source(
    unit: &Unit<'_>,
    loop_span: ast::Span,
    names: &[ast::Name],
    iters: &ast::ExprList,
    body: &ast::Block,
) -> Option<IpairsSourceProof> {
    let [index_name, value_name] = names else {
        return None;
    };
    let [iterator] = iters.exprs.as_slice() else {
        return None;
    };
    let ast::Expr::SuffixChain {
        span: iterator_span,
        base,
        steps,
    } = iterator
    else {
        return None;
    };
    let ast::Expr::Name {
        span: callee_span,
        name: callee,
    } = base.as_ref()
    else {
        return None;
    };
    if callee.bytes != b"ipairs" {
        return None;
    }
    let callee_use = unit.use_at(*callee_span)?;
    if callee_use.binding.is_some() || callee_use.function_id != 0 {
        return None;
    }
    // In Lua 5.2 a free `ipairs` name reads the lexically visible
    // `_ENV.ipairs`. Strict has no dynamic environment lookup here, so a
    // source binding visible at the header precludes the builtin proof.
    if unit.resolution().bindings.iter().any(|binding| {
        binding.name == b"_ENV"
            && binding.function_id == callee_use.function_id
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
    let [
        ast::Expr::Name {
            span: receiver_span,
            ..
        },
    ] = args.exprs.as_slice()
    else {
        return None;
    };
    let receiver_binding = unit.use_at(*receiver_span)?.binding?;
    let receiver_decl = unit.resolution().bindings.get(receiver_binding)?;
    if receiver_decl.kind != resolve::BindingKind::Local
        || receiver_decl.function_id != 0
        || receiver_decl.const_binding
    {
        return None;
    }
    let index_binding = resolved_declaration(unit, index_name, resolve::BindingKind::ForIndex)?;
    let value_binding = resolved_declaration(unit, value_name, resolve::BindingKind::ForIndex)?;
    if index_binding == value_binding {
        return None;
    }

    let statements = &unit.chunk().body.stmts;
    let loop_index = statements
        .iter()
        .position(|stmt| stmt_span(stmt) == loop_span)?;
    let mut table_decl = None;
    for (position, stmt) in statements[..loop_index].iter().enumerate() {
        let ast::Stmt::Local { names, values, .. } = stmt else {
            continue;
        };
        let ([name], [value]) = (names.as_slice(), values.exprs.as_slice()) else {
            continue;
        };
        if resolved_declaration(unit, &name.name, resolve::BindingKind::Local)
            == Some(receiver_binding)
        {
            let ast::Expr::Table { fields, .. } = value else {
                return None;
            };
            if name.const_binding || fields.len() > 33 {
                return None;
            }
            let mut slots = Vec::<Option<f64>>::with_capacity(fields.len());
            for field in fields {
                let ast::Field::Item { value, .. } = field else {
                    return None;
                };
                let number = number_read::decimal_key(value)?;
                if !number.is_finite() {
                    return None;
                }
                slots.push(Some(number));
            }
            table_decl = Some((position, slots));
            break;
        }
    }
    let (table_decl_index, mut slots) = table_decl?;

    let prefix = &statements[..loop_index];
    let attachment = empty_iteration_metatable(unit, prefix, loop_span, receiver_binding);
    let collection = empty_iteration_collection(unit, prefix, receiver_binding, attachment);
    if let Some((_, meta)) = attachment
        && !prefix[..table_decl_index]
            .iter()
            .all(|stmt| allowed_empty_iteration_prefix(unit, stmt, meta))
    {
        return None;
    }
    for (index, stmt) in prefix.iter().enumerate().skip(table_decl_index + 1) {
        if attachment.is_some_and(|(attach, _)| index == attach) || collection == Some(index) {
            continue;
        }
        let span = stmt_span(stmt);
        let table_uses = unit
            .resolution()
            .uses
            .iter()
            .filter(|use_site| {
                use_site.binding == Some(receiver_binding)
                    && span.start <= use_site.span.start
                    && use_site.span.end <= span.end
            })
            .collect::<Vec<_>>();
        if table_uses.is_empty() {
            if let Some((_, meta)) = attachment
                && !allowed_empty_iteration_prefix(unit, stmt, meta)
            {
                return None;
            }
            continue;
        }
        let ast::Stmt::Assign {
            targets, values, ..
        } = stmt
        else {
            return None;
        };
        let ([ast::AssignTarget::Index { table, key, .. }], [value]) =
            (targets.as_slice(), values.exprs.as_slice())
        else {
            return None;
        };
        let ast::Expr::Name {
            span: write_receiver_span,
            ..
        } = table.as_ref()
        else {
            return None;
        };
        if table_uses.len() != 1 || table_uses[0].span != *write_receiver_span {
            return None;
        }
        if unit.use_at(*write_receiver_span)?.binding != Some(receiver_binding) {
            return None;
        }
        let key = number_read::decimal_key(key)?;
        if !key.is_finite() || key.fract() != 0.0 || !(1.0..=33.0).contains(&key) {
            return None;
        }
        let index = key as usize - 1;
        if slots.len() <= index {
            slots.resize(index + 1, None);
        }
        if matches!(value, ast::Expr::Nil { .. }) {
            slots[index] = None;
        } else {
            let number = number_read::decimal_key(value)?;
            if !number.is_finite() {
                return None;
            }
            slots[index] = Some(number);
        }
    }

    if unit.resolution().uses.iter().any(|use_site| {
        use_site.binding == Some(receiver_binding)
            && body.span.start <= use_site.span.start
            && use_site.span.end <= body.span.end
    }) {
        return None;
    }
    let limit = slots.iter().take_while(|value| value.is_some()).count();
    let limit = u32::try_from(limit).ok()?;
    if limit > 32 {
        return None;
    }
    Some(IpairsSourceProof {
        empty_metatable: attachment.is_some(),
        table_binding: receiver_binding,
        index_binding,
        value_binding,
        iterator_span: *iterator_span,
        callee_span: *callee_span,
        receiver_span: *receiver_span,
        limit,
    })
}

const NUMERIC_FOR_SCALAR_CONTROL_TABLE_WRITE: &str = "table write in scalar numeric for body";
const NUMERIC_FOR_SCALAR_CONTROL_TABLE_READ: &str = "table read in scalar numeric for body";
const NUMERIC_FOR_SCALAR_CONTROL_NON_SCALAR: &str = "non-scalar value in scalar numeric for body";
const NUMERIC_FOR_SCALAR_CONTROL_CONDITION: &str =
    "if condition in scalar numeric for body must be a numeric <";
const NUMERIC_FOR_SCALAR_CONTROL_BODY: &str = "numeric for control-flow body must be scalar";
const NUMERIC_FOR_BREAK_GENERIC: &str = "break in generic for body";
const NUMERIC_FOR_BREAK_WHILE: &str = "break in while body";
const NUMERIC_FOR_BREAK_OUTSIDE: &str = "break outside numeric for body";

/// True when the block carries a statement class the ordinary numeric-for body
/// matrix cannot judge: a source `break`, or an `if`/`do` block. These are
/// exactly the shapes the class-based scalar recursion owns, so this structural
/// predicate — not the presence of a `break` — chooses between the scalar proof
/// and the ordinary assignment proof. Only the top level is inspected: every
/// deeper `if`/`do` sits under one of these, and a function or nested loop is
/// refused before this point.
fn body_needs_scalar_control(block: &ast::Block) -> bool {
    block.stmts.iter().any(|stmt| {
        matches!(
            stmt,
            ast::Stmt::Break { .. } | ast::Stmt::If { .. } | ast::Stmt::Do { .. }
        )
    })
}

/// The `PlanStmt` twin of [`body_needs_scalar_control`]: a top-level `Break`,
/// `If` or `Do` is what makes a planned body a scalar-control body.
pub(super) fn plan_block_needs_scalar_control(block: &BlockPlan) -> bool {
    block.stmts.iter().any(|stmt| {
        matches!(
            stmt,
            PlanStmt::Break { .. } | PlanStmt::If { .. } | PlanStmt::Do { .. }
        )
    })
}

/// The arm-position wrapper of [`check_scalar_control_block`]: a declaration
/// directly in an `if`/`else` arm keeps the arm wording, so the branch-structure
/// walk reports the same refusal the generic arm matrix would instead of the
/// numeric-for body wording.
fn check_scalar_control_arm(
    unit: &Unit<'_>,
    block: &ast::Block,
    phase: Phase,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        if let ast::Stmt::Local { span, .. } = stmt {
            return Err(error(
                unit,
                phase,
                *span,
                PlanErrorKind::UnsupportedStatement {
                    shape: "local declaration in if/else arm",
                },
            ));
        }
    }
    check_scalar_control_block(unit, block, phase)
}

/// The AST half of the one scalar-body proof shared by the planner and the
/// sealing walk. It judges statement/expression/target classes, never source
/// text or a version marker. A `break` is one admitted statement, not a
/// precondition: the same body without a `break` is judged identically.
fn check_scalar_control_block(
    unit: &Unit<'_>,
    block: &ast::Block,
    phase: Phase,
) -> Result<(), PlanError> {
    let stmt_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedStatement { shape },
        )
    };
    for stmt in &block.stmts {
        match stmt {
            ast::Stmt::Empty { .. } | ast::Stmt::Break { .. } => {}
            ast::Stmt::Do { body, .. } => check_scalar_control_block(unit, body, phase)?,
            ast::Stmt::If {
                span,
                arms,
                else_body,
            } => {
                let [arm] = arms.as_slice() else {
                    return Err(stmt_error(*span, "if with elseif"));
                };
                if less_than_comparison(&arm.cond).is_none() {
                    return Err(error(
                        unit,
                        phase,
                        arm.cond.span(),
                        PlanErrorKind::UnsupportedExpression {
                            shape: NUMERIC_FOR_SCALAR_CONTROL_CONDITION,
                        },
                    ));
                }
                check_scalar_control_block(unit, &arm.body, phase)?;
                if let Some(else_body) = else_body {
                    check_scalar_control_block(unit, else_body, phase)?;
                }
            }
            ast::Stmt::Assign {
                span,
                targets,
                values,
                ..
            } => {
                let ([target], [_]) = (targets.as_slice(), values.exprs.as_slice()) else {
                    return Err(stmt_error(*span, "assignment width in numeric for body"));
                };
                match target {
                    ast::AssignTarget::Name(_) => {}
                    // The write judges its target class here, before the
                    // planner can reach the statement: the same shape and
                    // target span the draft re-proof uses.
                    ast::AssignTarget::Index { .. } | ast::AssignTarget::Field { .. } => {
                        return Err(stmt_error(
                            target.span(),
                            NUMERIC_FOR_SCALAR_CONTROL_TABLE_WRITE,
                        ));
                    }
                }
            }
            ast::Stmt::Return { span, .. } => {
                return Err(stmt_error(*span, "return in numeric for body"));
            }
            ast::Stmt::Continue { span, .. } => {
                return Err(stmt_error(*span, "continue in numeric for body"));
            }
            ast::Stmt::NumericFor { span, .. }
            | ast::Stmt::GenericFor { span, .. }
            | ast::Stmt::While { span, .. }
            | ast::Stmt::Repeat { span, .. } => {
                return Err(stmt_error(*span, "nested loop in numeric for body"));
            }
            other => {
                return Err(stmt_error(
                    stmt_span(other),
                    "non-assignment statement in numeric for body",
                ));
            }
        }
    }
    Ok(())
}

/// The value classes a scalar-control numeric-for body may store into a number
/// local: a literal, a number local, or `+`/`-` over those. No table read,
/// allocation, call, closure or string can appear, which is what keeps the
/// header-bound unrolling in `number_read` inert on table state — a property
/// this predicate answers without consulting whether the body has a `break`.
pub(super) fn scalar_control_value(value: &ExprPlan, bindings: &[BindingPlan]) -> bool {
    match value {
        ExprPlan::Number { .. } => true,
        ExprPlan::Local { binding, .. } => bindings.get(*binding).is_some_and(|binding| {
            binding.kind == BindingKindPlan::ScalarLocal(ScalarClass::Number)
        }),
        ExprPlan::BinaryAdd { lhs, rhs, .. } | ExprPlan::BinarySub { lhs, rhs, .. } => {
            scalar_control_value(lhs, bindings) && scalar_control_value(rhs, bindings)
        }
        _ => false,
    }
}

/// The plan half of the same scalar proof, from `PlanStmt`/`ExprPlan` classes.
/// It answers whether unrolling the body `proof.trips` times can change observable
/// table state: a number-only body cannot. It does not re-check the loop index
/// rule; `validate_scalar_control_plan_stmts` owns that refusal.
pub(super) fn scalar_control_plan_block(block: &BlockPlan, bindings: &[BindingPlan]) -> bool {
    block.stmts.iter().all(|stmt| match stmt {
        PlanStmt::Break { .. } | PlanStmt::Skipped { .. } => true,
        PlanStmt::SetLocal {
            target: TargetPlan::Name { binding, .. },
            value,
            ..
        } => {
            bindings
                .get(*binding)
                .is_some_and(|b| b.kind == BindingKindPlan::ScalarLocal(ScalarClass::Number))
                && scalar_control_value(value, bindings)
        }
        PlanStmt::Do { block, .. } => scalar_control_plan_block(block, bindings),
        PlanStmt::If {
            cond,
            body,
            else_body,
            ..
        } => {
            let ExprPlan::NumericLt { lhs, rhs, .. } = cond else {
                return false;
            };
            scalar_control_value(lhs, bindings)
                && scalar_control_value(rhs, bindings)
                && scalar_control_plan_block(body, bindings)
                && else_body
                    .as_ref()
                    .is_none_or(|block| scalar_control_plan_block(block, bindings))
        }
        _ => false,
    })
}

pub(super) fn plan_block_contains_break(block: &BlockPlan) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        PlanStmt::Break { .. } => true,
        PlanStmt::Do { block, .. } => plan_block_contains_break(block),
        PlanStmt::If {
            body, else_body, ..
        } => {
            plan_block_contains_break(body)
                || else_body.as_ref().is_some_and(plan_block_contains_break)
        }
        _ => false,
    })
}

/// The first `break` reachable through `if`/`do` inside this statement, for
/// the chunk-level "break outside numeric for body" refusal. Functions and
/// nested loops are not descended into for the same reason the source scan
/// stops there.
fn first_break_span(stmt: &PlanStmt) -> Option<ast::Span> {
    fn in_block(block: &BlockPlan) -> Option<ast::Span> {
        block.stmts.iter().find_map(|stmt| match stmt {
            PlanStmt::Break { span } => Some(*span),
            PlanStmt::Do { block, .. } => in_block(block),
            PlanStmt::If {
                body, else_body, ..
            } => in_block(body).or_else(|| else_body.as_ref().and_then(in_block)),
            _ => None,
        })
    }
    match stmt {
        PlanStmt::Break { span } => Some(*span),
        PlanStmt::Do { block, .. } => in_block(block),
        PlanStmt::If {
            body, else_body, ..
        } => in_block(body).or_else(|| else_body.as_ref().and_then(in_block)),
        _ => None,
    }
}

/// Re-derive the scalar-control body from the draft, refusing forged shapes
/// before `number_read` unrolls the header-bound trip count. Recursion through
/// `do`/`if` keeps the loop-index and value-class rules in force everywhere in
/// the body, not only at its top level. A `break` is judged like any other
/// admitted statement; its absence does not change the body's class.
fn validate_scalar_control_plan_stmts(
    unit: &Unit<'_>,
    phase: Phase,
    loop_binding: BindingId,
    stmts: &[PlanStmt],
    bindings: &[BindingPlan],
) -> Result<(), PlanError> {
    let value_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    let target_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedTarget { shape },
        )
    };
    let stmt_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedStatement { shape },
        )
    };
    for stmt in stmts {
        match stmt {
            PlanStmt::Break { .. } | PlanStmt::Skipped { .. } => {}
            PlanStmt::SetLocal {
                target: TargetPlan::Name { binding, span },
                value,
                ..
            } => {
                if *binding == loop_binding {
                    return Err(target_error(*span, "numeric for index is read-only"));
                }
                if !bindings
                    .get(*binding)
                    .is_some_and(|b| b.kind == BindingKindPlan::ScalarLocal(ScalarClass::Number))
                {
                    return Err(target_error(*span, "name local is not a number scalar"));
                }
                if !scalar_control_value(value, bindings) {
                    let shape = match value {
                        ExprPlan::ReadNumber { .. } | ExprPlan::ReadNamedNumber { .. } => {
                            NUMERIC_FOR_SCALAR_CONTROL_TABLE_READ
                        }
                        _ => NUMERIC_FOR_SCALAR_CONTROL_NON_SCALAR,
                    };
                    return Err(value_error(value.span(), shape));
                }
            }
            PlanStmt::SetLocal { target, .. } => {
                return Err(target_error(target.span(), "table target on a local write"));
            }
            PlanStmt::Do { block, .. } => {
                validate_scalar_control_plan_stmts(
                    unit,
                    phase,
                    loop_binding,
                    &block.stmts,
                    bindings,
                )?;
            }
            PlanStmt::If {
                cond,
                body,
                else_body,
                ..
            } => {
                let ExprPlan::NumericLt { lhs, rhs, .. } = cond else {
                    return Err(value_error(
                        cond.span(),
                        NUMERIC_FOR_SCALAR_CONTROL_CONDITION,
                    ));
                };
                if !scalar_control_value(lhs, bindings) || !scalar_control_value(rhs, bindings) {
                    return Err(value_error(
                        cond.span(),
                        NUMERIC_FOR_SCALAR_CONTROL_CONDITION,
                    ));
                }
                validate_scalar_control_plan_stmts(
                    unit,
                    phase,
                    loop_binding,
                    &body.stmts,
                    bindings,
                )?;
                if let Some(else_body) = else_body {
                    validate_scalar_control_plan_stmts(
                        unit,
                        phase,
                        loop_binding,
                        &else_body.stmts,
                        bindings,
                    )?;
                }
            }
            PlanStmt::Assign { target, .. } => {
                return Err(stmt_error(
                    target.span(),
                    NUMERIC_FOR_SCALAR_CONTROL_TABLE_WRITE,
                ));
            }
            other => {
                return Err(stmt_error(
                    other.span(),
                    "non-assignment statement in numeric for body",
                ));
            }
        }
    }
    Ok(())
}

fn check_numeric_for_body(
    unit: &Unit<'_>,
    stmt: &ast::Stmt,
    phase: Phase,
) -> Result<(), PlanError> {
    let stmt_error = |shape| {
        error(
            unit,
            phase,
            stmt_span(stmt),
            PlanErrorKind::UnsupportedStatement { shape },
        )
    };
    match stmt {
        ast::Stmt::Empty { .. } => Ok(()),
        ast::Stmt::Assign {
            targets, values, ..
        } => {
            let ([target], [_]) = (targets.as_slice(), values.exprs.as_slice()) else {
                return Err(stmt_error("assignment width in numeric for body"));
            };
            if !matches!(
                target,
                ast::AssignTarget::Name(_) | ast::AssignTarget::Index { .. }
            ) {
                return Err(error(
                    unit,
                    phase,
                    target.span(),
                    PlanErrorKind::UnsupportedTarget {
                        shape: "field target in numeric for body",
                    },
                ));
            }
            Ok(())
        }
        ast::Stmt::Break { .. } => Err(stmt_error("break in numeric for body")),
        ast::Stmt::Continue { .. } => Err(stmt_error("continue in numeric for body")),
        ast::Stmt::Return { .. } => Err(stmt_error("return in numeric for body")),
        ast::Stmt::NumericFor { .. }
        | ast::Stmt::GenericFor { .. }
        | ast::Stmt::While { .. }
        | ast::Stmt::Repeat { .. } => Err(stmt_error("nested loop in numeric for body")),
        _ => Err(stmt_error("non-assignment statement in numeric for body")),
    }
}

// Both phases check the loop structure before the numeric-key walk uses it.
// The seal's shape ledger separately ties each operand and the index to source.
fn validate_numeric_for_structure(draft: &PlanDraft<'_>, phase: Phase) -> Result<(), PlanError> {
    let unit = draft.unit;
    let stmt_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedStatement { shape },
        )
    };
    let mut seen_loop = None;
    for stmt in &draft.chunk.stmts {
        if let Some(span) = nested_loop(stmt, |stmt| matches!(stmt, PlanStmt::PairsSum { .. })) {
            return Err(stmt_error(span, "generic for"));
        }
        if let Some(span) = nested_loop(stmt, |stmt| matches!(stmt, PlanStmt::NumericFor { .. })) {
            return Err(stmt_error(span, "numeric for must be at chunk top level"));
        }
        match stmt {
            PlanStmt::PairsSum { span, traversal } => {
                if seen_loop.replace(LoopKind::PairsSum).is_some() {
                    return Err(stmt_error(*span, "generic for"));
                }
                let source = unit
                    .chunk()
                    .body
                    .stmts
                    .iter()
                    .find(|stmt| stmt_span(stmt) == *span)
                    .and_then(|stmt| pairs_sum::prove(unit, stmt));
                let kind = |binding| draft.bindings.get(binding).map(|b: &BindingPlan| b.kind);
                let number = Some(BindingKindPlan::ScalarLocal(ScalarClass::Number));
                if source.as_ref() != Some(&traversal.source)
                    || traversal.source.keys.len() != traversal.calls.len()
                    || kind(traversal.table()) != Some(BindingKindPlan::TableLocal)
                    || kind(traversal.accumulator()) != number
                    || traversal
                        .variables()
                        .into_iter()
                        .any(|id| kind(id) != number)
                {
                    return Err(stmt_error(*span, "generic for"));
                }
            }
            PlanStmt::While { span, body, .. } => {
                if let Some(previous) = seen_loop.replace(LoopKind::While) {
                    return Err(stmt_error(*span, LoopKind::While.quota_refusal(previous)));
                }
                // A while body never owns a source `break`; the planner already
                // names it, and this closes a forged draft at the loop span.
                if plan_block_contains_break(body) {
                    return Err(stmt_error(*span, NUMERIC_FOR_BREAK_WHILE));
                }
            }
            PlanStmt::NumericFor {
                span,
                binding,
                body,
                ipairs,
                ..
            } => {
                if let Some(previous) = seen_loop.replace(LoopKind::NumericFor) {
                    return Err(stmt_error(
                        *span,
                        LoopKind::NumericFor.quota_refusal(previous),
                    ));
                }
                let scalar_control = plan_block_needs_scalar_control(body);
                // The generic-for body shares `PlanStmt::NumericFor` and the
                // same body planner, but it never owns a source `break` or an
                // admitted `if`/`do`.
                if scalar_control && ipairs.is_some() {
                    return Err(stmt_error(*span, NUMERIC_FOR_BREAK_GENERIC));
                }
                if scalar_control {
                    validate_scalar_control_plan_stmts(
                        unit,
                        phase,
                        *binding,
                        &body.stmts,
                        &draft.bindings,
                    )?;
                } else {
                    for stmt in &body.stmts {
                        match stmt {
                            PlanStmt::SetLocal {
                                target:
                                    TargetPlan::Name {
                                        binding: target,
                                        span,
                                    },
                                ..
                            } if target == binding
                                || ipairs
                                    .as_ref()
                                    .is_some_and(|ipairs| target == &ipairs.value_binding) =>
                            {
                                return Err(error(
                                    unit,
                                    phase,
                                    *span,
                                    PlanErrorKind::UnsupportedTarget {
                                        shape: if target == binding {
                                            "numeric for index is read-only"
                                        } else {
                                            "generic for value is read-only"
                                        },
                                    },
                                ));
                            }
                            PlanStmt::SetLocal {
                                target: TargetPlan::Name { .. },
                                ..
                            }
                            | PlanStmt::Skipped { .. } => {}
                            // Like while, admit indexed writes of either kind.
                            // Read proofs track the stored value's class, and
                            // call validation checks the exact store operation.
                            PlanStmt::Assign {
                                target: TargetPlan::Index { .. },
                                ..
                            } => {}
                            _ => {
                                return Err(stmt_error(
                                    stmt.span(),
                                    "non-assignment statement in numeric for body",
                                ));
                            }
                        }
                    }
                }
            }
            _ => {
                if let Some(span) = first_break_span(stmt) {
                    return Err(stmt_error(span, NUMERIC_FOR_BREAK_OUTSIDE));
                }
            }
        }
    }
    validate_ipairs_for_structure(draft, phase)?;
    Ok(())
}

fn validate_ipairs_for_structure(draft: &PlanDraft<'_>, phase: Phase) -> Result<(), PlanError> {
    let unit = draft.unit;
    let refusal = |span| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedStatement {
                shape: "generic for",
            },
        )
    };
    for (source_stmt, planned_stmt) in unit.chunk().body.stmts.iter().zip(&draft.chunk.stmts) {
        match (source_stmt, planned_stmt) {
            (
                ast::Stmt::GenericFor {
                    span,
                    names,
                    iters,
                    body: source_body,
                },
                PlanStmt::NumericFor {
                    span: planned_span,
                    binding,
                    start,
                    limit,
                    step,
                    body,
                    ipairs: Some(ipairs),
                },
            ) => {
                let Some(source) = prove_ipairs_source(unit, *span, names, iters, source_body)
                else {
                    return Err(refusal(*span));
                };
                let matches_number = |expr: &ExprPlan, expected: f64| {
                    matches!(expr, ExprPlan::Number { span, value }
                        if *span == source.iterator_span && *value == expected)
                };
                let Some(index_plan) = draft.bindings.get(*binding) else {
                    return Err(refusal(*span));
                };
                let Some(value_plan) = draft.bindings.get(ipairs.value_binding) else {
                    return Err(refusal(*span));
                };
                let Some(table_plan) = draft.bindings.get(ipairs.table_binding) else {
                    return Err(refusal(*span));
                };
                let Some(call) = draft.calls.get(ipairs.read_call as usize) else {
                    return Err(refusal(*span));
                };
                if *planned_span != *span
                    || *binding != source.index_binding
                    || ipairs.table_binding != source.table_binding
                    || ipairs.value_binding != source.value_binding
                    || ipairs.iterator_span != source.iterator_span
                    || ipairs.callee_span != source.callee_span
                    || ipairs.receiver_span != source.receiver_span
                    || ipairs.limit != source.limit
                    || ipairs.empty_metatable != source.empty_metatable
                    || !matches_number(start, 1.0)
                    || !matches_number(limit, f64::from(source.limit))
                    || step.is_some()
                    || body.span != source_body.span
                    || index_plan.kind != BindingKindPlan::ScalarLocal(ScalarClass::Number)
                    || value_plan.kind != BindingKindPlan::ScalarLocal(ScalarClass::Number)
                    || table_plan.kind != BindingKindPlan::TableLocal
                    || call.id != ipairs.read_call
                    || call.span != source.iterator_span
                    || call.origin != HostOrigin::Compiler(CompilerOp::ReadNumber)
                {
                    return Err(refusal(*span));
                }
            }
            (
                ast::Stmt::GenericFor { span, .. },
                PlanStmt::PairsSum {
                    span: planned_span, ..
                },
            ) if span == planned_span => {
                // The pairs arm above independently rederives the source and key schedule.
            }
            (ast::Stmt::GenericFor { span, .. }, _) => return Err(refusal(*span)),
            (
                _,
                PlanStmt::NumericFor {
                    span,
                    ipairs: Some(_),
                    ..
                },
            ) => {
                return Err(refusal(*span));
            }
            _ => {}
        }
    }
    Ok(())
}

const WHILE_CONDITION_SHAPE: &str = "while condition must be counter < limit";
const WHILE_COUNTER_SHAPE: &str = "while counter must be an earlier local in the same block";
const WHILE_START_SHAPE: &str = "while start must be a decimal integer literal in 0..=32";
const WHILE_LIMIT_SHAPE: &str = "while limit must be a decimal integer literal in 0..=32";
const WHILE_BODY_SHAPE: &str = "while body must contain exactly one counter assignment";
// The refusal text still names only the original `+ 1` spelling because the
// frozen spike tests pin that string. The gate accepts a canonical non-zero
// integer step in `1..=32` whose sign moves the counter toward the bound:
// addition under `<`, subtraction under `>`.
const WHILE_STEP_SHAPE: &str = "while increment must be counter + 1";

fn while_body_refusal(stmt: &ast::Stmt) -> &'static str {
    match stmt {
        ast::Stmt::Break { .. } => "break in while body",
        ast::Stmt::Continue { .. } => "continue in while body",
        ast::Stmt::Return { .. } => "return in while body",
        ast::Stmt::Call { .. } => "call in while body",
        ast::Stmt::Local { .. } => "local declaration in while body",
        ast::Stmt::While { .. }
        | ast::Stmt::Repeat { .. }
        | ast::Stmt::NumericFor { .. }
        | ast::Stmt::GenericFor { .. } => "nested loop in while body",
        ast::Stmt::Do { .. } | ast::Stmt::If { .. } => "nested block in while body",
        _ => "non-assignment statement in while body",
    }
}

fn decimal_loop_integer(unit: &Unit<'_>, span: ast::Span) -> Option<u32> {
    let text = unit.text(span);
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok().filter(|value| *value <= 32)
}

fn loop_literal(unit: &Unit<'_>, expr: &ExprPlan) -> Option<u32> {
    let ExprPlan::Number { span, value } = expr else {
        return None;
    };
    decimal_loop_integer(unit, *span).filter(|integer| f64::from(*integer) == *value)
}

/// A canonical positive step in `1..=32` whose planned bits match that spelling.
///
/// Reuses the numeric-for step proof without widening it. Zero, a leading
/// zero, a float, a hexadecimal form, and a negative spelling fail the match.
/// A forged payload at the `+ 1` token fails because the bits disagree.
fn proven_while_increment(unit: &Unit<'_>, expr: &ExprPlan) -> Option<u32> {
    let ExprPlan::Number { span, value } = expr else {
        return None;
    };
    let spelling = unit.text(*span);
    if spelling.starts_with('-') || !proven_numeric_for_step(spelling, *value) {
        return None;
    }
    spelling.parse().ok()
}

/// Trips of `index < limit` adding `step` once per iteration.
///
/// `step` is at least 1 and both bounds are in `0..=32`, so the count is at
/// most `limit - start` and cannot pass the existing 32-trip cap. Step 1 is
/// exactly `limit.saturating_sub(start)`.
fn bounded_while_trips(start: u32, limit: u32, step: u32) -> u32 {
    let mut index = start;
    let mut trips = 0;
    while index < limit {
        trips += 1;
        index += step;
    }
    trips
}

/// Trips of `index > limit` subtracting `step` once per iteration.
///
/// The last step may pass the bound. Both bounds are in `0..=32` and `step`
/// is at least 1, so the count is at most 32 even when the counter goes
/// negative. A signed counter is required: `u32` subtraction would wrap.
fn descending_while_trips(start: u32, limit: u32, step: u32) -> u32 {
    let mut index = i32::try_from(start).expect("loop bound fits i32");
    let limit = i32::try_from(limit).expect("loop bound fits i32");
    let step = i32::try_from(step).expect("loop step fits i32");
    let mut trips = 0u32;
    while index > limit {
        trips += 1;
        index -= step;
    }
    trips
}

/// `counter = counter + <proven negative step>` walks away from `counter < bound`.
///
/// The span is the step expression. Other unary operands keep the operand
/// refusal from ordinary number planning.
fn step_walks_away_from_bound(
    unit: &Unit<'_>,
    counter: &ast::Expr,
    stmt: &ast::Stmt,
) -> Option<ast::Span> {
    let ast::Expr::Name {
        name: counter_name, ..
    } = counter
    else {
        return None;
    };
    let ast::Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let ([ast::AssignTarget::Name(target)], [value]) =
        (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    if target.bytes != counter_name.bytes {
        return None;
    }
    let ast::Expr::BinaryChain { base, steps, .. } = value else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Add,
            expr: step,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let ast::Expr::Name { name: lhs, .. } = base.as_ref() else {
        return None;
    };
    if lhs.bytes != counter_name.bytes {
        return None;
    }
    let signed = negated_canonical_integer(step)?;
    proven_numeric_for_step(unit.text(step.span()), signed).then_some(step.span())
}

/// `counter = counter - <proven negative step>` walks away from `counter > bound`.
///
/// The span is the step expression. Other unary operands keep the operand
/// refusal from ordinary number planning.
fn decrement_walks_away_from_bound(
    unit: &Unit<'_>,
    counter: &ast::Expr,
    stmt: &ast::Stmt,
) -> Option<ast::Span> {
    let ast::Expr::Name {
        name: counter_name, ..
    } = counter
    else {
        return None;
    };
    let ast::Stmt::Assign {
        targets, values, ..
    } = stmt
    else {
        return None;
    };
    let ([ast::AssignTarget::Name(target)], [value]) =
        (targets.as_slice(), values.exprs.as_slice())
    else {
        return None;
    };
    if target.bytes != counter_name.bytes {
        return None;
    }
    let ast::Expr::BinaryChain { base, steps, .. } = value else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Sub,
            expr: step,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let ast::Expr::Name { name: lhs, .. } = base.as_ref() else {
        return None;
    };
    if lhs.bytes != counter_name.bytes {
        return None;
    }
    let signed = negated_canonical_integer(step)?;
    proven_numeric_for_step(unit.text(step.span()), signed).then_some(step.span())
}

/// Re-run the termination proof on the draft during sealing. The other seal
/// passes tie name uses and literal spans to the resolved source; none of the
/// proof's premises are recorded as trusted metadata in `PlanStmt::While`.
fn prove_bounded_while(
    unit: &Unit<'_>,
    chunk: &[PlanStmt],
    phase: Phase,
) -> Result<Option<u32>, PlanError> {
    let stmt_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedStatement { shape },
        )
    };
    let expr_error = |span, shape| {
        error(
            unit,
            phase,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    let mut loop_parts = None;
    for (index, stmt) in chunk.iter().enumerate() {
        if let Some(span) = nested_loop(stmt, |stmt| matches!(stmt, PlanStmt::While { .. })) {
            return Err(stmt_error(span, "while must be at chunk top level"));
        }
        if let PlanStmt::While { span, cond, body } = stmt
            && loop_parts.replace((index, *span, cond, body)).is_some()
        {
            return Err(stmt_error(*span, "second while in chunk"));
        }
    }
    let Some((index, span, cond, body)) = loop_parts else {
        return Ok(None);
    };
    let (lhs, rhs, descending) = match cond {
        ExprPlan::NumericLt { lhs, rhs, .. } => (lhs, rhs, false),
        ExprPlan::NumericGt { lhs, rhs, .. } => (lhs, rhs, true),
        _ => return Err(expr_error(cond.span(), WHILE_CONDITION_SHAPE)),
    };
    let ExprPlan::Local {
        binding: counter, ..
    } = lhs.as_ref()
    else {
        return Err(expr_error(lhs.span(), WHILE_COUNTER_SHAPE));
    };
    let start = chunk[..index]
        .iter()
        .find_map(|stmt| match stmt {
            PlanStmt::Local { binding, value, .. } if binding == counter => Some(value),
            _ => None,
        })
        .ok_or_else(|| expr_error(lhs.span(), WHILE_COUNTER_SHAPE))?;
    let start =
        loop_literal(unit, start).ok_or_else(|| expr_error(start.span(), WHILE_START_SHAPE))?;
    let limit = loop_literal(unit, rhs).ok_or_else(|| expr_error(rhs.span(), WHILE_LIMIT_SHAPE))?;
    let mut update = None;
    for stmt in &body.stmts {
        match stmt {
            PlanStmt::SetLocal {
                span,
                target: target @ TargetPlan::Name { binding, .. },
                value,
            } if binding == counter => {
                update.get_or_insert((*span, target, value));
            }
            PlanStmt::SetLocal {
                target: TargetPlan::Name { .. },
                ..
            }
            | PlanStmt::Assign {
                target: TargetPlan::Index { .. },
                ..
            } => {}
            _ => {
                return Err(stmt_error(
                    stmt.span(),
                    "non-assignment statement in while body",
                ));
            }
        }
    }
    let (update_span, target, value) = update.ok_or_else(|| stmt_error(span, WHILE_BODY_SHAPE))?;
    if unit.use_at(target.span()).and_then(|site| site.binding) != Some(*counter) {
        return Err(stmt_error(
            target.span(),
            "while assignment must target the counter",
        ));
    }
    let (step_lhs, step_rhs) = if descending {
        let ExprPlan::BinarySub { lhs, rhs, .. } = value else {
            return Err(expr_error(value.span(), WHILE_STEP_SHAPE));
        };
        (lhs, rhs)
    } else {
        let ExprPlan::BinaryAdd { lhs, rhs, .. } = value else {
            return Err(expr_error(value.span(), WHILE_STEP_SHAPE));
        };
        (lhs, rhs)
    };
    if !matches!(step_lhs.as_ref(), ExprPlan::Local { binding, .. } if binding == counter) {
        return Err(expr_error(step_lhs.span(), WHILE_STEP_SHAPE));
    }
    // Source text and the planned bits must name the same canonical step.
    // A forged zero keeps the `+ 1` token span and fails this match.
    let Some(step) = proven_while_increment(unit, step_rhs) else {
        return Err(expr_error(step_rhs.span(), WHILE_STEP_SHAPE));
    };
    if let Some(write) = other_counter_write(chunk, *counter, &mut Some(update_span)) {
        return Err(stmt_error(write, "while counter permits no other write"));
    }
    // The straight-line body advances the counter by `step` once per iteration.
    // Bounds stay in 0..=32 and the step is at least 1, so every tested value
    // is an exact binary64 integer and the trip count cannot pass 32.
    // The position of the update does not affect the next test at the head.
    // Descending uses the same magnitude and subtracts it, so an odd start
    // can finish below the bound. That is the real loop, not a clamped one.
    let trips = if descending {
        descending_while_trips(start, limit, step)
    } else {
        bounded_while_trips(start, limit, step)
    };
    Ok(Some(trips))
}

fn if_blocks<'a>(
    body: &'a BlockPlan,
    else_body: &'a Option<BlockPlan>,
) -> impl Iterator<Item = &'a BlockPlan> {
    std::iter::once(body).chain(else_body)
}

/// Find the first loop of the requested kind below this statement.
fn nested_loop(stmt: &PlanStmt, is_loop: fn(&PlanStmt) -> bool) -> Option<ast::Span> {
    let in_block = |block: &BlockPlan| {
        block.stmts.iter().find_map(|child| {
            if is_loop(child) {
                Some(child.span())
            } else {
                nested_loop(child, is_loop)
            }
        })
    };
    match stmt {
        PlanStmt::If {
            body, else_body, ..
        } => if_blocks(body, else_body).find_map(in_block),
        PlanStmt::Do { block, .. }
        | PlanStmt::While { body: block, .. }
        | PlanStmt::NumericFor { body: block, .. } => in_block(block),
        _ => None,
    }
}

fn other_counter_write(
    stmts: &[PlanStmt],
    counter: BindingId,
    certified_write: &mut Option<ast::Span>,
) -> Option<ast::Span> {
    stmts.iter().find_map(|stmt| match stmt {
        PlanStmt::SetLocal {
            span,
            target: TargetPlan::Name { binding, .. },
            ..
        } if *binding == counter => {
            if *certified_write == Some(*span) {
                certified_write.take();
                None
            } else {
                Some(*span)
            }
        }
        PlanStmt::If {
            body, else_body, ..
        } => if_blocks(body, else_body)
            .find_map(|block| other_counter_write(&block.stmts, counter, certified_write)),
        PlanStmt::Do { block, .. } | PlanStmt::While { body: block, .. } => {
            other_counter_write(&block.stmts, counter, certified_write)
        }
        _ => None,
    })
}

fn if_condition_shape_refusal(expr: &ast::Expr) -> &'static str {
    use ast::BinOp;

    let op = match expr {
        ast::Expr::Binary { op, .. } => *op,
        ast::Expr::BinaryChain { steps, .. } => match steps.as_slice() {
            [step] => step.op,
            [first, _, ..] => {
                // A chain holds operators at one precedence. Comparison
                // chains and arithmetic/boolean chains fail for different reasons.
                return match first.op {
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        "if condition has more than one comparison"
                    }
                    _ => "if condition has an unsupported chain of binary operators",
                };
            }
            [] => return IF_CONDITION_SHAPE,
        },
        _ => return IF_CONDITION_SHAPE,
    };

    // Both callers recognize the two admitted forms before asking for a refusal.
    match op {
        BinOp::Eq => "if condition compares against a non-nil value",
        BinOp::Ne => "if condition does not support the ~= operator",
        BinOp::Le => "if condition does not support the <= operator",
        BinOp::Ge => "if condition does not support the >= operator",
        BinOp::Gt => "if condition does not support the > operator",
        BinOp::Lt => unreachable!("a single < comparison is handled before shape refusal"),
        _ => "if condition uses a binary operator outside the supported comparisons",
    }
}

fn less_than_comparison(expr: &ast::Expr) -> Option<(ast::Span, &ast::Expr, &ast::Expr)> {
    let ast::Expr::BinaryChain { span, base, steps } = expr else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Lt,
            expr: rhs,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((*span, base, rhs))
}

fn greater_than_comparison(expr: &ast::Expr) -> Option<(ast::Span, &ast::Expr, &ast::Expr)> {
    let ast::Expr::BinaryChain { span, base, steps } = expr else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Gt,
            expr: rhs,
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((*span, base, rhs))
}

fn nil_comparison(expr: &ast::Expr) -> Option<(ast::Span, &ast::Expr, ast::Span)> {
    let ast::Expr::BinaryChain { span, base, steps } = expr else {
        return None;
    };
    let [
        ast::BinStep {
            op: ast::BinOp::Eq,
            expr: ast::Expr::Nil { span: nil_span },
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    Some((*span, base, *nil_span))
}

struct NextSnapshot {
    initializer: ast::Span,
    result: ast::Span,
    binding: BindingId,
}

fn direct_single_builtin_argument<'a>(
    unit: &Unit<'_>,
    expr: &'a ast::Expr,
    spelling: &[u8],
) -> Option<&'a ast::Expr> {
    let (_, args) = direct_builtin_call(unit, expr, spelling)?;
    let [arg] = args else {
        return None;
    };
    Some(arg)
}

fn direct_builtin_call<'a>(
    unit: &Unit<'_>,
    expr: &'a ast::Expr,
    spelling: &[u8],
) -> Option<(ast::Span, &'a [ast::Expr])> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let ast::Expr::Name { name, span } = base.as_ref() else {
        return None;
    };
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
    (name.bytes == spelling && uses_implicit_root_env(unit, *span))
        .then_some((*span, args.exprs.as_slice()))
}

/// Recognize one ordinary snapshot, optionally followed by a full collection,
/// and a direct return of that exact local. The seal also runs this against the
/// resolved source: a Boolean class alone cannot authorize the new return.
fn next_snapshot(unit: &Unit<'_>) -> Option<NextSnapshot> {
    let (ast::Stmt::Return { values, .. }, prefix) = unit.chunk().body.stmts.split_last()? else {
        return None;
    };
    let [ast::Expr::Name { span: result, .. }] = values.exprs.as_slice() else {
        return None;
    };
    let (mut declaration, earlier) = prefix.split_last()?;
    if let ast::Stmt::Call { call, .. } = declaration {
        if !next_snapshot_collection(unit, call) {
            return None;
        }
        declaration = earlier.last()?;
    }
    let ast::Stmt::Local { names, values, .. } = declaration else {
        return None;
    };
    let ([name], [expr]) = (names.as_slice(), values.exprs.as_slice()) else {
        return None;
    };
    let (initializer, lhs, _) = nil_comparison(expr)?;
    let ast::Expr::Name { .. } = direct_single_builtin_argument(unit, lhs, b"next")? else {
        return None;
    };
    let binding = unit.use_at(*result)?.binding?;
    let resolved = unit.resolution().bindings.get(binding)?;
    (!name.const_binding && resolved.span == name.name.span).then_some(NextSnapshot {
        initializer,
        result: *result,
        binding,
    })
}

// Only recognize the source suffix here. Ordinary call planning and sealing
// still check the real argument spans and select the full collector.
fn next_snapshot_collection(unit: &Unit<'_>, call: &ast::Expr) -> bool {
    if matches!(direct_single_builtin_argument(unit, call, b"collectgarbage"),
        Some(ast::Expr::String { bytes, .. }) if bytes == b"collect")
    {
        return true;
    }
    let ast::Expr::SuffixChain { base, steps, .. } = call else {
        return false;
    };
    let [
        ast::Suffix::Call {
            args: ast::Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return false;
    };
    matches!(args.exprs.as_slice(), [] | [ast::Expr::Nil { .. }])
        && matches!(base.as_ref(), ast::Expr::Name { name, span }
            if name.is("collectgarbage") && uses_implicit_root_env(unit, *span))
}

/// Both arms may only store numbers in existing number locals. The normal
/// assignment planner and seal check the target binding and operand classes.
fn check_two_arm_statements(
    unit: &Unit<'_>,
    then_body: &ast::Block,
    else_body: &ast::Block,
    phase: Phase,
) -> Result<(), PlanError> {
    for stmt in then_body.stmts.iter().chain(&else_body.stmts) {
        let shape = match stmt {
            ast::Stmt::Assign {
                targets, values, ..
            } => match (targets.as_slice(), values.exprs.as_slice()) {
                ([ast::AssignTarget::Name(_)], [_]) => continue,
                ([ast::AssignTarget::Index { .. }], [_]) => "indexed assignment in if/else arm",
                ([ast::AssignTarget::Field { .. }], [_]) => "field assignment in if/else arm",
                _ => "assignment width in if/else arm",
            },
            ast::Stmt::Call { .. } => "call in if/else arm",
            ast::Stmt::Return { .. } => "return in if/else arm",
            ast::Stmt::If { .. } => "nested if in if/else arm",
            ast::Stmt::Local { .. } | ast::Stmt::LocalFunction { .. } => {
                "local declaration in if/else arm"
            }
            ast::Stmt::Do { .. } => "do block in if/else arm",
            ast::Stmt::While { .. } => "while in if/else arm",
            ast::Stmt::Repeat { .. } => "repeat in if/else arm",
            ast::Stmt::NumericFor { .. } | ast::Stmt::GenericFor { .. } => "for in if/else arm",
            ast::Stmt::Function { .. } => "function declaration in if/else arm",
            ast::Stmt::CompoundAssign { .. } => "compound assignment in if/else arm",
            ast::Stmt::Label { .. } => "label in if/else arm",
            ast::Stmt::Goto { .. } => "goto in if/else arm",
            ast::Stmt::Break { .. } => "break in if/else arm",
            ast::Stmt::Continue { .. } => "continue in if/else arm",
            ast::Stmt::Empty { .. } => "empty statement in if/else arm",
        };
        return Err(error(
            unit,
            phase,
            stmt_span(stmt),
            PlanErrorKind::UnsupportedStatement { shape },
        ));
    }
    Ok(())
}

/// Which source branch rules a sealing path admits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BranchPolicy {
    /// General chunk: one condition, with an optional numeric-only false arm.
    SealedChunk,
    /// The producer prefix retains its existing one-armed subset.
    ProducerPrefix,
}

/// Walk source blocks before comparing the AST and plan shape ledgers.
fn validate_branch_structure(
    unit: &Unit<'_>,
    stmts: &[ast::Stmt],
    policy: BranchPolicy,
) -> Result<(), PlanError> {
    /// Check the syntax independently of the plan. Operand classes for `<`
    /// and the builtin identity for `call == nil` are checked separately.
    fn condition_refusal(cond: &ast::Expr) -> Option<&'static str> {
        if less_than_comparison(cond).is_some() {
            return None;
        }
        let Some((_, lhs, _)) = nil_comparison(cond) else {
            return Some(if_condition_shape_refusal(cond));
        };
        let ast::Expr::SuffixChain { steps, .. } = lhs else {
            return Some("if condition is not a single direct call");
        };
        if matches!(
            steps.as_slice(),
            [ast::Suffix::Call {
                args: ast::Args::List(_),
                nav: false,
                ..
            }]
        ) {
            None
        } else {
            Some("if condition is not a single direct call")
        }
    }

    fn walk(
        unit: &Unit<'_>,
        stmts: &[ast::Stmt],
        policy: BranchPolicy,
        scalar_scope: bool,
    ) -> Result<(), PlanError> {
        for stmt in stmts {
            match stmt {
                ast::Stmt::If {
                    span,
                    arms,
                    else_body,
                } => {
                    match policy {
                        BranchPolicy::SealedChunk => {
                            // The parser appends each `elseif` to `arms`.
                            if arms.len() != 1 {
                                return Err(error(
                                    unit,
                                    Phase::Validate,
                                    *span,
                                    PlanErrorKind::BranchArmCount { arms: arms.len() },
                                ));
                            }
                            let [arm] = arms.as_slice() else {
                                unreachable!("arm count checked above")
                            };
                            if scalar_scope {
                                // Inside a scalar-control numeric-for body
                                // (with or without a `break`) the two arms are
                                // re-proved by the same scalar recursion the
                                // planner used. This replaces only the generic
                                // arm matrix, never the arm count or condition
                                // checks above.
                                check_scalar_control_arm(unit, &arm.body, Phase::Validate)?;
                                if let Some(else_body) = else_body {
                                    check_scalar_control_arm(unit, else_body, Phase::Validate)?;
                                }
                            } else if let Some(else_body) = else_body {
                                check_two_arm_statements(
                                    unit,
                                    &arm.body,
                                    else_body,
                                    Phase::Validate,
                                )?;
                            }
                            if let Some(shape) = condition_refusal(&arm.cond) {
                                return Err(error(
                                    unit,
                                    Phase::Validate,
                                    arm.cond.span(),
                                    PlanErrorKind::BranchCondition { shape },
                                ));
                            }
                        }
                        BranchPolicy::ProducerPrefix => {
                            if else_body.is_some() {
                                return Err(error(
                                    unit,
                                    Phase::Validate,
                                    *span,
                                    PlanErrorKind::BranchElseBody,
                                ));
                            }
                        }
                    }
                    // Descend into every arm body so a nested `if` in a `do`
                    // arm, or an arm inside a nested block, is covered too.
                    for arm in arms {
                        walk(unit, &arm.body.stmts, policy, scalar_scope)?;
                    }
                    if let Some(body) = else_body {
                        walk(unit, &body.stmts, policy, scalar_scope)?;
                    }
                }
                ast::Stmt::Do { body, .. } => walk(unit, &body.stmts, policy, scalar_scope)?,
                ast::Stmt::While { body, .. } | ast::Stmt::Repeat { body, .. } => {
                    // A nested loop owns its own break target. It is refused by
                    // the loop-structure pass, and its source break must not
                    // inherit the enclosing numeric for's scalar scope.
                    walk(unit, &body.stmts, policy, false)?
                }
                ast::Stmt::NumericFor { body, .. } => {
                    let scalar_control = body_needs_scalar_control(body);
                    walk(unit, &body.stmts, policy, scalar_scope || scalar_control)?;
                }
                ast::Stmt::GenericFor { body, .. } => {
                    // Generic for never admits a source break.
                    walk(unit, &body.stmts, policy, false)?;
                }
                ast::Stmt::LocalFunction { func, .. } | ast::Stmt::Function { body: func, .. } => {
                    walk(unit, &func.body.stmts, policy, false)?
                }
                // Every leaf variant is named. A wildcard here would silently
                // accept a future statement that owns a block: the planner
                // would learn to plan it while this pass skipped it, and any
                // `if` inside it would escape the arm check. Naming the leaves
                // makes a new `ast::Stmt` variant a compile error here until
                // it has been classified.
                ast::Stmt::Empty { .. }
                | ast::Stmt::Local { .. }
                | ast::Stmt::Assign { .. }
                | ast::Stmt::CompoundAssign { .. }
                | ast::Stmt::Call { .. }
                | ast::Stmt::Label { .. }
                | ast::Stmt::Goto { .. }
                | ast::Stmt::Break { .. }
                | ast::Stmt::Continue { .. }
                | ast::Stmt::Return { .. } => {}
            }
        }
        Ok(())
    }

    walk(unit, stmts, policy, false)
}

#[cfg(test)]
/// Test-only door to the source structure pass `seal_draft` runs, including
/// refusals that prevent `build_draft` from producing a draft.
pub(super) fn seal_branch_structure(unit: &Unit<'_>) -> Result<(), PlanError> {
    validate_branch_structure(unit, &unit.chunk().body.stmts, BranchPolicy::SealedChunk)
}

fn ast_expr_shape(expr: &ast::Expr, out: &mut Vec<(NodeKind, ast::Span)>) {
    ast_expr_shape_at(expr, out, false);
}

fn ast_expr_shape_at(expr: &ast::Expr, out: &mut Vec<(NodeKind, ast::Span)>, call_statement: bool) {
    if let Some((spans, args)) = unpack::syntax(expr) {
        out.push((NodeKind::ExprUnpack, expr.span()));
        unpack::ledger(spans, out);
        for arg in args {
            ast_expr_shape(arg, out);
        }
        return;
    }
    if let Some((spans, args)) = pack::syntax(expr) {
        out.push((NodeKind::ExprPackTable, expr.span()));
        pack::ledger(spans, out);
        for arg in args {
            if let Some(kind) = pack::literal_shape(arg) {
                out.push((kind, arg.span()));
            } else {
                ast_expr_shape(arg, out);
            }
        }
        return;
    }
    match expr {
        ast::Expr::Nil { span } => out.push((NodeKind::ExprNil, *span)),
        ast::Expr::Bool { span, value } => out.push((NodeKind::ExprBool(*value), *span)),
        ast::Expr::Number { span, raw, .. } => out.push((
            raw.parse::<f64>()
                .map_or(NodeKind::AstOther("number"), |value| {
                    NodeKind::ExprNumber(value.to_bits())
                }),
            *span,
        )),
        ast::Expr::String { span, bytes } => out.push((NodeKind::ExprString(bytes.clone()), *span)),
        ast::Expr::Name { span, .. } => out.push((NodeKind::ExprName, *span)),
        ast::Expr::Table { span, fields } => {
            out.push((NodeKind::ExprTable, *span));
            for field in fields {
                match field {
                    ast::Field::Index { span, key, value } => {
                        out.push((NodeKind::FieldIndex, *span));
                        ast_expr_shape(key, out);
                        ast_expr_shape(value, out);
                    }
                    ast::Field::Name { span, value, .. } => {
                        out.push((NodeKind::FieldName, *span));
                        ast_expr_shape(value, out);
                    }
                    ast::Field::Item { span, value } => {
                        out.push((NodeKind::FieldItem, *span));
                        ast_expr_shape(value, out);
                    }
                }
            }
        }
        ast::Expr::SuffixChain { span, base, steps }
            if matches!(
                steps.as_slice(),
                [ast::Suffix::Call {
                    args: ast::Args::List(_),
                    nav: false,
                    ..
                }]
            ) =>
        {
            out.push((NodeKind::ExprCall, *span));
            ast_expr_shape(base, out);
            if let [
                ast::Suffix::Call {
                    args: ast::Args::List(list),
                    ..
                },
            ] = steps.as_slice()
            {
                // Re-derive the signed sentinel from the source, binding its
                // full span and numeric bits to this call statement's ledger.
                if call_statement
                    && matches!(base.as_ref(), ast::Expr::Name { name, .. } if name.bytes == b"collectgarbage")
                    && let Some(data) = restart_minus_one(&list.exprs)
                {
                    ast_expr_shape(&list.exprs[0], out);
                    out.push((NodeKind::ExprNumber((-1.0_f64).to_bits()), data));
                    return;
                }
                for (index, arg) in list.exprs.iter().enumerate() {
                    if index == 1
                        && matches!(base.as_ref(), ast::Expr::Name { name, .. } if name.bytes == b"rawget")
                        && matches!(arg, ast::Expr::Unary { .. })
                        && let Some(value) = number_read::decimal_key(arg)
                    {
                        out.push((NodeKind::ExprNumber(value.to_bits()), arg.span()));
                    } else {
                        ast_expr_shape(arg, out);
                    }
                }
            }
        }
        ast::Expr::SuffixChain { span, base, steps }
            if matches!(steps.as_slice(), [ast::Suffix::Index { nav: false, .. }]) =>
        {
            let [ast::Suffix::Index { key, .. }] = steps.as_slice() else {
                unreachable!()
            };
            out.push((NodeKind::ExprIndex, *span));
            ast_expr_shape(base, out);
            if matches!(key, ast::Expr::Unary { .. })
                && let Some(number) = number_read::decimal_key(key)
            {
                out.push((NodeKind::ExprNumber(number.to_bits()), key.span()));
            } else {
                ast_expr_shape(key, out);
            }
        }
        ast::Expr::SuffixChain { span, .. } if number_read::field(expr).is_some() => {
            let (base, name) = number_read::field(expr).expect("direct field");
            out.push((NodeKind::ExprNamedField(name.bytes.clone()), *span));
            ast_expr_shape(base, out);
        }
        ast::Expr::Binary {
            span,
            op: ast::BinOp::Concat,
            left,
            right,
        } => {
            out.push((NodeKind::ExprConcatStrings, *span));
            ast_expr_shape(left, out);
            ast_expr_shape(right, out);
        }
        ast::Expr::Unary {
            span,
            op: ast::UnOp::Len,
            expr,
        } => {
            out.push((NodeKind::ExprStringLength, *span));
            ast_expr_shape(expr, out);
        }
        // A single `+` or `-` gets its own node at the full chain span,
        // followed by the two operands in source order.
        ast::Expr::BinaryChain { span, base, steps }
            if matches!(
                steps.as_slice(),
                [ast::BinStep {
                    op: ast::BinOp::Add | ast::BinOp::Sub,
                    ..
                }]
            ) =>
        {
            let [ast::BinStep { op, expr }] = steps.as_slice() else {
                unreachable!()
            };
            let kind = match op {
                ast::BinOp::Add => NodeKind::ExprBinaryAdd,
                ast::BinOp::Sub => NodeKind::ExprBinarySub,
                _ => unreachable!(),
            };
            out.push((kind, *span));
            ast_expr_shape(base, out);
            ast_expr_shape(expr, out);
        }
        // A same-operator `*` or `/` of two or three factors gets one operator
        // node at the full chain span, then the factors in source order.
        ast::Expr::BinaryChain { span, .. } if same_operator_product(expr).is_some() => {
            let Some((op, factors)) = same_operator_product(expr) else {
                unreachable!("guard")
            };
            let kind = match op {
                ast::BinOp::Mul => NodeKind::ExprBinaryMul,
                ast::BinOp::Div => NodeKind::ExprBinaryDiv,
                _ => unreachable!("same-operator product is * or /"),
            };
            out.push((kind, *span));
            for factor in factors {
                ast_expr_shape(factor, out);
            }
        }
        other => {
            if let Some((span, lhs, rhs)) = less_than_comparison(other) {
                out.push((NodeKind::ExprNumericLt, span));
                ast_expr_shape(lhs, out);
                ast_expr_shape(rhs, out);
            } else if let Some((span, lhs, rhs)) = greater_than_comparison(other) {
                out.push((NodeKind::ExprNumericGt, span));
                ast_expr_shape(lhs, out);
                ast_expr_shape(rhs, out);
            } else if let Some((span, lhs, nil_span)) = nil_comparison(other) {
                out.push((NodeKind::ExprEqualsNil, span));
                ast_expr_shape(lhs, out);
                out.push((NodeKind::ExprNil, nil_span));
            } else if let Some(check) = weak_value_entry::syntax(other) {
                weak_value_entry::ast_ledger(&check, out);
            } else {
                out.push((NodeKind::AstOther("expr"), other.span()));
            }
        }
    }
}

fn plan_block_shape(
    block: &BlockPlan,
    draft: &PlanDraft<'_>,
    out: &mut Vec<(NodeKind, ast::Span)>,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        out.push((stmt.kind(), stmt.span()));
        match stmt {
            PlanStmt::Local { value, .. } => plan_expr_shape(value, draft, out)?,
            PlanStmt::UnpackLocals {
                expr_span,
                operands,
                ..
            } => {
                out.push((NodeKind::ExprUnpack, *expr_span));
                operands.ledger(out);
            }
            PlanStmt::Assign { target, value, .. } | PlanStmt::SetLocal { target, value, .. } => {
                plan_target_shape(target, draft, out)?;
                plan_expr_shape(value, draft, out)?;
            }
            PlanStmt::Call { call, .. } => plan_expr_shape(call, draft, out)?,
            PlanStmt::Return { value, .. } => plan_expr_shape(value, draft, out)?,
            PlanStmt::Do { block, .. } => {
                plan_block_shape(block, draft, out)?;
                out.push((NodeKind::BlockEnd, stmt.span()));
            }
            PlanStmt::If {
                cond,
                body,
                else_body,
                ..
            } => {
                plan_expr_shape(cond, draft, out)?;
                for arm in if_blocks(body, else_body) {
                    plan_block_shape(arm, draft, out)?;
                    out.push((NodeKind::BlockEnd, stmt.span()));
                }
            }
            PlanStmt::While { cond, body, .. } => {
                plan_expr_shape(cond, draft, out)?;
                plan_block_shape(body, draft, out)?;
                out.push((NodeKind::BlockEnd, stmt.span()));
            }
            PlanStmt::NumericFor {
                binding,
                start,
                limit,
                step,
                body,
                ipairs,
                ..
            } => {
                if let Some(ipairs) = ipairs {
                    out.push((NodeKind::ForIndex, draft.bindings[*binding].decl_span));
                    out.push((
                        NodeKind::ForIndex,
                        draft.bindings[ipairs.value_binding].decl_span,
                    ));
                    out.push((NodeKind::ExprCall, ipairs.iterator_span));
                    out.push((NodeKind::ExprName, ipairs.callee_span));
                    out.push((NodeKind::ExprName, ipairs.receiver_span));
                } else {
                    for expr in [start, limit].into_iter().chain(step) {
                        plan_expr_shape(expr, draft, out)?;
                    }
                    out.push((NodeKind::ForIndex, draft.bindings[*binding].decl_span));
                }
                plan_block_shape(body, draft, out)?;
                out.push((NodeKind::BlockEnd, stmt.span()));
            }
            PlanStmt::PairsSum { span, traversal } => {
                traversal.source.ledger(out);
                out.push((NodeKind::BlockEnd, *span));
            }
            PlanStmt::Skipped { .. } | PlanStmt::Break { .. } => {}
        }
    }
    Ok(())
}

fn plan_target_shape(
    target: &TargetPlan,
    draft: &PlanDraft<'_>,
    out: &mut Vec<(NodeKind, ast::Span)>,
) -> Result<(), PlanError> {
    out.push((target.kind(), target.span()));
    match target {
        TargetPlan::Name { .. } => Ok(()),
        TargetPlan::Field { table, .. } => plan_expr_shape(table, draft, out),
        TargetPlan::Index { table, key, .. } => {
            plan_expr_shape(table, draft, out)?;
            plan_expr_shape(key, draft, out)
        }
    }
}

/// Emit the same normalized shape as [`ast_expr_shape`]. A planned call owns
/// its callee and argument expression plans in the site table, so the walker
/// expands them here rather than storing duplicate expression nodes.
fn plan_expr_shape(
    expr: &ExprPlan,
    draft: &PlanDraft<'_>,
    out: &mut Vec<(NodeKind, ast::Span)>,
) -> Result<(), PlanError> {
    out.push((expr.kind(), expr.span()));
    match expr {
        ExprPlan::Unpack { operands, .. } => operands.ledger(out),
        ExprPlan::PackTable { spans, args, .. } => {
            pack::ledger(*spans, out);
            for (span, value) in args {
                out.push((value.shape(), *span));
            }
        }
        ExprPlan::NumericList { items, .. } => {
            for item in items {
                out.push((NodeKind::FieldItem, item.span));
                out.push((NodeKind::ExprNumber(item.value.to_bits()), item.span));
            }
        }
        ExprPlan::AllocUserdataLocal {
            callee_span,
            arg_span,
            with_metatable,
            ..
        } => {
            out.push((NodeKind::ExprName, *callee_span));
            out.push((NodeKind::ExprBool(*with_metatable), *arg_span));
        }
        ExprPlan::UserdataNumberIndex { table, key, .. }
        | ExprPlan::ReadNumber { table, key, .. } => {
            plan_expr_shape(table, draft, out)?;
            plan_expr_shape(key, draft, out)?;
        }
        ExprPlan::ReadNamedNumber { table, .. } => plan_expr_shape(table, draft, out)?,
        ExprPlan::StringLength { operand, .. } | ExprPlan::TableLength { operand, .. } => {
            plan_expr_shape(operand, draft, out)?;
        }
        ExprPlan::ParenthesizedCollect { call, .. } => plan_expr_shape(call, draft, out)?,
        // The operator node is already pushed above; the operands follow in
        // source order, matching `ast_expr_shape`'s `base`/step order.
        ExprPlan::BinaryAdd { lhs, rhs, .. }
        | ExprPlan::BinarySub { lhs, rhs, .. }
        | ExprPlan::ConcatStrings { lhs, rhs, .. }
        | ExprPlan::NumericLt { lhs, rhs, .. }
        | ExprPlan::NumericGt { lhs, rhs, .. } => {
            plan_expr_shape(lhs, draft, out)?;
            plan_expr_shape(rhs, draft, out)?;
        }
        ExprPlan::Product { factors, .. } => {
            for factor in factors {
                plan_expr_shape(factor, draft, out)?;
            }
        }
        ExprPlan::WeakValueEntryCheck(plan) => plan.ledger(out),
        _ => {}
    }
    if let ExprPlan::NextIsEmpty {
        call_span,
        nil_span,
        site,
        ..
    } = expr
    {
        plan_expr_shape(
            &ExprPlan::Call {
                span: *call_span,
                site: *site,
            },
            draft,
            out,
        )?;
        out.push((NodeKind::ExprNil, *nil_span));
        return Ok(());
    }
    if let ExprPlan::Call { site, .. } = expr {
        let planned = draft.sites.get(*site as usize).ok_or_else(|| {
            error_from_lines(
                &draft.positions,
                expr.span(),
                Phase::Validate,
                PlanErrorKind::OutOfRangeReference {
                    what: "site",
                    value: u64::from(*site),
                    len: u32::try_from(draft.sites.len()).unwrap_or(u32::MAX),
                },
            )
        })?;
        if planned.id != *site {
            return Err(error_from_lines(
                &draft.positions,
                expr.span(),
                Phase::Validate,
                PlanErrorKind::MissingSiteReference { site: *site },
            ));
        }
        out.push((planned.callee.kind(), planned.callee.span()));
        for arg in &planned.args {
            plan_expr_shape(arg, draft, out)?;
        }
    }
    Ok(())
}

fn validate_shape(
    unit: &Unit<'_>,
    ast_shape: &[(NodeKind, ast::Span)],
    plan_shape: &[(NodeKind, ast::Span)],
) -> Result<(), PlanError> {
    let common = ast_shape.len().min(plan_shape.len());
    for index in 0..common {
        if ast_shape[index] != plan_shape[index] {
            return Err(error(
                unit,
                Phase::Validate,
                ast_shape[index].1,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("{:?}@{:?}", ast_shape[index].0, ast_shape[index].1),
                    plan_shape: format!("{:?}@{:?}", plan_shape[index].0, plan_shape[index].1),
                },
            ));
        }
    }
    if ast_shape.len() > plan_shape.len() {
        let span = ast_shape[plan_shape.len()].1;
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnplannedAstNode { span },
        ));
    }
    if plan_shape.len() > ast_shape.len() {
        let span = plan_shape[ast_shape.len()].1;
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::ExtraPlanNode { span },
        ));
    }
    Ok(())
}

/// How much of the resolver's binding inventory a draft is required to cover.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingCoverage {
    /// A whole-chunk draft: every resolver binding must be declared. A draft
    /// with fewer declarations can still leave the missing local's statement in
    /// the AST for the shape walk, but the seal must refuse it on its own
    /// instead of relying on that walk.
    WholeChunk,
    /// The producer's prefix draft. It plans a chunk prefix only, so the rest
    /// of the resolver's inventory belongs to the producer. Its separate
    /// inventory check joins these verified prefix bindings with its own
    /// declaration claims and requires exact coverage.
    Prefix,
}

fn validate_bindings(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    coverage: BindingCoverage,
) -> Result<(), PlanError> {
    validate_bindings_in(unit, draft, coverage, &draft.chunk)
}

/// Same declaration proof as [`validate_bindings`], against an explicit plan
/// block. The allocation seal keeps the full chunk for this one walk while the
/// shared block/mark walks see only its prefix.
fn validate_bindings_in(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    coverage: BindingCoverage,
    walk: &BlockPlan,
) -> Result<(), PlanError> {
    let resolved = unit.resolution().bindings.len();
    let out_of_range = match coverage {
        BindingCoverage::WholeChunk => draft.bindings.len() != resolved,
        BindingCoverage::Prefix => draft.bindings.len() > resolved,
    };
    if out_of_range {
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::BindingOutOfRange {
                binding: draft.bindings.len(),
                len: u32::try_from(resolved).unwrap_or(u32::MAX),
            },
        ));
    }
    for (index, binding) in draft.bindings.iter().enumerate() {
        if binding.id != index {
            return Err(error(
                unit,
                Phase::Validate,
                binding.decl_span,
                PlanErrorKind::LocalDeclarationMismatch {
                    binding: binding.id,
                },
            ));
        }
        let resolved = &unit.resolution().bindings[index];
        if resolved.span != binding.decl_span
            || resolved.name != binding.name.as_bytes()
            || resolved.function_id != 0
            || !matches!(
                resolved.kind,
                resolve::BindingKind::Local | resolve::BindingKind::ForIndex
            )
            || resolved.const_binding
            || resolved.scope_id != binding.scope_id
            || resolved.visible_from != binding.visible_from
            || resolved.visible_to != binding.visible_to
        {
            return Err(error(
                unit,
                Phase::Validate,
                binding.decl_span,
                PlanErrorKind::ForeignBinding {
                    binding: binding.id,
                },
            ));
        }
    }

    // Every plan binding is declared by exactly one Local plan statement, in
    // resolver declaration order. This ties the plan slot to the resolver
    // declaration decision.
    let mut declared = Vec::new();
    declare_walk(walk, draft, &mut declared)?;
    if declared.len() != draft.bindings.len()
        || declared
            .iter()
            .enumerate()
            .any(|(index, binding)| *binding != index)
    {
        let offending = declared
            .iter()
            .enumerate()
            .find_map(|(index, binding)| (*binding != index).then_some(*binding))
            .unwrap_or_else(|| {
                draft
                    .bindings
                    .get(declared.len())
                    .map(|binding| binding.id)
                    .unwrap_or(declared.len())
            });
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::LocalDeclarationMismatch { binding: offending },
        ));
    }
    Ok(())
}

/// Derive the value class a local declaration binds from its initializer.
///
/// Both the planning pass and the seal re-derivation call this, so the two
/// cannot drift. The admitted initializers are the empty constructor,
/// `newproxy(false)`, scalar literals, admitted arithmetic, and checked table
/// reads, table length, string concatenation, literal `rawlen`, or a checked GC count sample.
/// Other call results and binding aliases are not admitted here.
fn binding_kind_for(value: &ExprPlan, sites: &[SitePlan]) -> Option<BindingKindPlan> {
    match value {
        ExprPlan::Call { site, .. } => {
            let site = sites.get(*site as usize)?;
            match (site.origin, site.decision.op()) {
                (SiteOrigin::LocalInitializer, BuiltinOp::RawGetObject) => {
                    Some(BindingKindPlan::ProvenStringLocal)
                }
                (
                    SiteOrigin::LocalInitializer,
                    BuiltinOp::CollectGarbageCount | BuiltinOp::RawLen,
                ) => Some(BindingKindPlan::ScalarLocal(ScalarClass::Number)),
                _ => None,
            }
        }
        ExprPlan::ConcatStrings { .. } => Some(BindingKindPlan::ProvenStringLocal),
        ExprPlan::Table { .. } | ExprPlan::NumericList { .. } | ExprPlan::PackTable { .. } => {
            Some(BindingKindPlan::TableLocal)
        }
        ExprPlan::AllocUserdataLocal { .. } => Some(BindingKindPlan::UserdataLocal),
        ExprPlan::Number { .. }
        | ExprPlan::BinaryAdd { .. }
        | ExprPlan::BinarySub { .. }
        | ExprPlan::Product { .. }
        | ExprPlan::ReadNumber { .. }
        | ExprPlan::ReadNamedNumber { .. }
        | ExprPlan::TableLength { .. } => Some(BindingKindPlan::ScalarLocal(ScalarClass::Number)),
        ExprPlan::String { .. } => Some(BindingKindPlan::ScalarLocal(ScalarClass::String)),
        ExprPlan::Bool { .. } => Some(BindingKindPlan::ScalarLocal(ScalarClass::Bool)),
        ExprPlan::NextIsEmpty { site, .. }
            if sites.get(*site as usize).is_some_and(|site| {
                site.origin == SiteOrigin::LocalNilComparison
                    && site.decision.op() == BuiltinOp::NextIsEmpty
            }) =>
        {
            Some(BindingKindPlan::ScalarLocal(ScalarClass::Bool))
        }
        ExprPlan::Nil { .. } => Some(BindingKindPlan::ScalarLocal(ScalarClass::Nil)),
        ExprPlan::Unpack { result, .. } => Some(result.binding_kind()),
        ExprPlan::UserdataLocal { .. }
        | ExprPlan::UserdataNumberIndex { .. }
        | ExprPlan::Local { .. }
        | ExprPlan::GlobalName { .. }
        | ExprPlan::NumericLt { .. }
        | ExprPlan::NumericGt { .. }
        | ExprPlan::StringLength { .. }
        | ExprPlan::NextIsEmpty { .. }
        | ExprPlan::WeakValueEntryCheck(_)
        | ExprPlan::ParenthesizedCollect { .. }
        | ExprPlan::RootedWeakLookup { .. } => None,
    }
}

/// Name the class of an initializer [`binding_kind_for`] refuses.
///
/// Only the planner's defensive `None` arm calls this: no source reaches it,
/// because `plan_local_initializer` refuses every non-fresh shape first. The
/// match stays exhaustive so a new `ExprPlan` variant is classified rather
/// than admitted silently.
fn non_fresh_initializer(value: &ExprPlan) -> &'static str {
    match value {
        ExprPlan::Local { .. } => LOCAL_INITIALIZER_ALIAS,
        ExprPlan::Call { .. } | ExprPlan::ParenthesizedCollect { .. } => {
            "local initializer is a call result"
        }
        ExprPlan::NextIsEmpty { .. } => "local initializer is a call comparison",
        ExprPlan::NumericLt { .. } | ExprPlan::NumericGt { .. } => {
            "local initializer is a numeric comparison"
        }
        ExprPlan::StringLength { .. } => STRING_LENGTH_POSITION,
        ExprPlan::WeakValueEntryCheck(_) => weak_value_entry::POSITION,
        ExprPlan::RootedWeakLookup { .. } => "rooted weak lookup is not a local initializer",
        ExprPlan::GlobalName { .. } => "local initializer is a global name",
        ExprPlan::UserdataLocal { .. } => "local initializer is a userdata handle",
        ExprPlan::UserdataNumberIndex { .. } => "local initializer is an index",
        // `binding_kind_for` answers `Some` for these, so the planner never
        // asks for a refusal. They are listed to keep the match total.
        ExprPlan::Table { .. }
        | ExprPlan::NumericList { .. }
        | ExprPlan::PackTable { .. }
        | ExprPlan::Unpack { .. }
        | ExprPlan::AllocUserdataLocal { .. }
        | ExprPlan::String { .. }
        | ExprPlan::Number { .. }
        | ExprPlan::ReadNumber { .. }
        | ExprPlan::ReadNamedNumber { .. }
        | ExprPlan::TableLength { .. }
        | ExprPlan::BinaryAdd { .. }
        | ExprPlan::BinarySub { .. }
        | ExprPlan::Product { .. }
        | ExprPlan::ConcatStrings { .. }
        | ExprPlan::Bool { .. }
        | ExprPlan::Nil { .. } => "local initializer is not a fresh value",
    }
}

fn return_local_admitted(
    unit: &Unit<'_>,
    bindings: &[BindingPlan],
    binding: BindingId,
    span: ast::Span,
) -> bool {
    match bindings.get(binding).map(|binding| binding.kind) {
        Some(
            BindingKindPlan::ScalarLocal(ScalarClass::Number) | BindingKindPlan::ProvenStringLocal,
        ) => true,
        Some(BindingKindPlan::ScalarLocal(ScalarClass::Bool)) => next_snapshot(unit)
            .is_some_and(|snapshot| snapshot.binding == binding && snapshot.result == span),
        _ => false,
    }
}

fn declare_walk(
    block: &BlockPlan,
    draft: &PlanDraft<'_>,
    out: &mut Vec<BindingId>,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local { binding, value, .. } => {
                if *binding >= draft.bindings.len() {
                    return Err(error_from_lines(
                        &draft.positions,
                        stmt.span(),
                        Phase::Validate,
                        PlanErrorKind::BindingOutOfRange {
                            binding: *binding,
                            len: u32::try_from(draft.bindings.len()).unwrap_or(u32::MAX),
                        },
                    ));
                }
                let expected = binding_kind_for(value, &draft.sites);
                if expected != Some(draft.bindings[*binding].kind)
                    || draft.unit.resolution().bindings[*binding].kind
                        != resolve::BindingKind::Local
                {
                    return Err(error_from_lines(
                        &draft.positions,
                        stmt.span(),
                        Phase::Validate,
                        PlanErrorKind::LocalDeclarationMismatch { binding: *binding },
                    ));
                }
                out.push(*binding);
            }
            PlanStmt::UnpackLocals { positions, .. } => {
                for &(binding, result) in positions.as_slice() {
                    let declaration = draft.bindings.get(out.len());
                    if matches!(positions, unpack::Fixed::Triple(_) | unpack::Fixed::Quad(_))
                        && binding != out.len()
                    {
                        return Err(error(
                            draft.unit,
                            Phase::Validate,
                            declaration.map_or_else(|| stmt.span(), |item| item.decl_span),
                            PlanErrorKind::LocalDeclarationMismatch { binding },
                        ));
                    }
                    if !draft
                        .bindings
                        .get(binding)
                        .is_some_and(|item| item.kind == result.binding_kind())
                        || !draft
                            .unit
                            .resolution()
                            .bindings
                            .get(binding)
                            .is_some_and(|item| item.kind == resolve::BindingKind::Local)
                    {
                        return Err(error(
                            draft.unit,
                            Phase::Validate,
                            stmt.span(),
                            PlanErrorKind::LocalDeclarationMismatch { binding },
                        ));
                    }
                    out.push(binding);
                }
            }
            PlanStmt::Do { block, .. } => declare_walk(block, draft, out)?,
            PlanStmt::If {
                body, else_body, ..
            } => {
                for arm in if_blocks(body, else_body) {
                    declare_walk(arm, draft, out)?;
                }
            }
            PlanStmt::While { body, .. } => declare_walk(body, draft, out)?,
            PlanStmt::PairsSum { traversal, .. } => out.extend(traversal.variables()),
            PlanStmt::NumericFor {
                binding,
                body,
                ipairs,
                ..
            } => {
                let is_index = draft.bindings.get(*binding).is_some_and(|binding| {
                    binding.kind == BindingKindPlan::ScalarLocal(ScalarClass::Number)
                        && draft.unit.resolution().bindings[binding.id].kind
                            == resolve::BindingKind::ForIndex
                });
                if !is_index {
                    return Err(error(
                        draft.unit,
                        Phase::Validate,
                        stmt.span(),
                        PlanErrorKind::LocalDeclarationMismatch { binding: *binding },
                    ));
                }
                out.push(*binding);
                if let Some(ipairs) = ipairs {
                    let value = ipairs.value_binding;
                    let is_value = draft.bindings.get(value).is_some_and(|binding| {
                        binding.kind == BindingKindPlan::ScalarLocal(ScalarClass::Number)
                            && draft.unit.resolution().bindings[binding.id].kind
                                == resolve::BindingKind::ForIndex
                    });
                    if !is_value {
                        return Err(error(
                            draft.unit,
                            Phase::Validate,
                            stmt.span(),
                            PlanErrorKind::LocalDeclarationMismatch { binding: value },
                        ));
                    }
                    out.push(value);
                }
                declare_walk(body, draft, out)?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn binding_visible_at(unit: &Unit<'_>, binding: BindingId, at: u32) -> Result<bool, PlanError> {
    let Some(resolved) = unit.resolution().bindings.get(binding) else {
        return Err(error(
            unit,
            Phase::Validate,
            ast::Span { start: at, end: at },
            PlanErrorKind::BindingOutOfRange {
                binding,
                len: u32::try_from(unit.resolution().bindings.len()).unwrap_or(u32::MAX),
            },
        ));
    };
    Ok(resolved.visible_from <= at && at < resolved.visible_to)
}

fn validate_expr(unit: &Unit<'_>, draft: &PlanDraft<'_>, expr: &ExprPlan) -> Result<(), PlanError> {
    match expr {
        ExprPlan::Local { span, binding, .. } | ExprPlan::UserdataLocal { span, binding } => {
            let use_span = match expr {
                ExprPlan::Local { use_span, .. } => *use_span,
                _ => *span,
            };
            if *binding >= draft.bindings.len() {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::BindingOutOfRange {
                        binding: *binding,
                        len: u32::try_from(draft.bindings.len()).unwrap_or(u32::MAX),
                    },
                ));
            }
            let Some(use_site) = unit.use_at(use_span) else {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::ForeignBinding { binding: *binding },
                ));
            };
            // A `Local` expression is an ordinary guest value, so any binding
            // that may hold one is admitted. The handle operand names the
            // userdata reference exactly.
            let admitted = match expr {
                ExprPlan::Local { .. } => draft.bindings[*binding].kind.is_guest_value(),
                _ => draft.bindings[*binding].kind == BindingKindPlan::UserdataLocal,
            };
            if use_site.binding != Some(*binding)
                || use_span != *span
                || !admitted
                || use_site.function_id != 0
                || !binding_visible_at(unit, *binding, span.start)?
            {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::ForeignBinding { binding: *binding },
                ));
            }
            Ok(())
        }
        ExprPlan::AllocUserdataLocal { callee_span, .. } => {
            validate_expr(
                unit,
                draft,
                &ExprPlan::GlobalName {
                    span: *callee_span,
                    name: "newproxy".into(),
                },
            )?;
            if unit.text(*callee_span) != "newproxy" {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *callee_span,
                    PlanErrorKind::UnsupportedCall {
                        shape: "userdata allocator spelling",
                    },
                ));
            }
            Ok(())
        }
        ExprPlan::ConcatStrings { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: CONCAT_POSITION,
            },
        )),
        ExprPlan::StringLength { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: STRING_LENGTH_POSITION,
            },
        )),
        ExprPlan::TableLength { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: TABLE_LENGTH_POSITION,
            },
        )),
        ExprPlan::ReadNamedNumber { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: number_read::NAMED_POSITION,
            },
        )),
        ExprPlan::WeakValueEntryCheck(plan) => Err(error(
            unit,
            Phase::Validate,
            plan.span,
            PlanErrorKind::UnsupportedExpression {
                shape: weak_value_entry::POSITION,
            },
        )),
        ExprPlan::RootedWeakLookup { .. } => {
            weak_lookup_rooted_delete::certify_read(unit, draft, expr)
        }
        ExprPlan::ReadNumber { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: number_read::POSITION,
            },
        )),
        ExprPlan::UserdataNumberIndex { span, table, key } => {
            // The class rule first, at the receiver's span; the operand-shape
            // guard below keeps its whole-observation span for anything else.
            if let Some(shape) =
                receiver_refusal(&draft.bindings, table, TablePosition::RawequalOperand)
            {
                return Err(error(
                    unit,
                    Phase::Validate,
                    table.span(),
                    PlanErrorKind::UnsupportedExpression { shape },
                ));
            }
            if !is_table_local(&draft.bindings, table)
                || !matches!(key.as_ref(), ExprPlan::Number { .. })
            {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::UnsupportedExpression {
                        shape: "userdata observation operands",
                    },
                ));
            }
            validate_expr(unit, draft, table)?;
            validate_expr(unit, draft, key)
        }
        ExprPlan::GlobalName { span, .. } => {
            let Some(use_site) = unit.use_at(*span) else {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::ForeignBinding {
                        binding: usize::MAX,
                    },
                ));
            };
            if use_site.binding.is_some() || use_site.function_id != 0 {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::ShadowedBuiltin {
                        spelling: "lexical callee".to_string(),
                        binding: use_site.binding.unwrap_or(usize::MAX),
                    },
                ));
            }
            Ok(())
        }
        ExprPlan::ParenthesizedCollect { call, .. } => validate_expr(unit, draft, call),
        ExprPlan::Call { span, site }
        | ExprPlan::NextIsEmpty {
            call_span: span,
            site,
            ..
        } => {
            let Some(planned) = draft.sites.get(*site as usize) else {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::OutOfRangeReference {
                        what: "site",
                        value: u64::from(*site),
                        len: u32::try_from(draft.sites.len()).unwrap_or(u32::MAX),
                    },
                ));
            };
            if planned.id != *site || planned.span != *span {
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::MissingSiteReference { site: *site },
                ));
            }
            validate_expr(unit, draft, &planned.callee)?;
            for arg in &planned.args {
                validate_expr(unit, draft, arg)?;
            }
            Ok(())
        }
        ExprPlan::BinaryAdd { lhs, rhs, .. }
        | ExprPlan::BinarySub { lhs, rhs, .. }
        | ExprPlan::NumericLt { lhs, rhs, .. }
        | ExprPlan::NumericGt { lhs, rhs, .. } => {
            // Re-derive the numeric class rather than accepting all guest
            // values. Leave an out-of-range binding to the recursive check
            // below so it keeps its index diagnostic.
            for operand in [lhs.as_ref(), rhs.as_ref()] {
                let admitted = match operand {
                    ExprPlan::Number { .. } => Some(true),
                    ExprPlan::Local { binding, .. } => draft.bindings.get(*binding).map(|local| {
                        matches!(
                            local.kind,
                            BindingKindPlan::ScalarLocal(ScalarClass::Number)
                        )
                    }),
                    _ => Some(false),
                };
                if admitted == Some(false) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        operand.span(),
                        PlanErrorKind::UnsupportedExpression {
                            shape: if matches!(
                                expr,
                                ExprPlan::NumericLt { .. } | ExprPlan::NumericGt { .. }
                            ) {
                                "comparison operand is not a number literal or a number local"
                            } else {
                                "arithmetic operand is not a number literal or a number local"
                            },
                        },
                    ));
                }
            }
            validate_expr(unit, draft, lhs)?;
            validate_expr(unit, draft, rhs)
        }
        ExprPlan::Product {
            span, op, factors, ..
        } => validate_product(unit, draft, *span, *op, factors),
        ExprPlan::Unpack { span, .. } => Err(unpack::refuse(
            unit,
            Phase::Validate,
            *span,
            unpack::POSITION,
        )),
        ExprPlan::PackTable { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: "table.pack requires a whole local initializer",
            },
        )),
        ExprPlan::NumericList { span, .. } => Err(error(
            unit,
            Phase::Validate,
            *span,
            PlanErrorKind::UnsupportedExpression {
                shape: NUMERIC_LIST_POSITION,
            },
        )),
        ExprPlan::Table { .. }
        | ExprPlan::String { .. }
        | ExprPlan::Number { .. }
        | ExprPlan::Bool { .. }
        | ExprPlan::Nil { .. } => Ok(()),
    }
}

/// True only when the draft says the binding holds a table the runtime can key.
///
/// `declare_walk` derives the binding kinds from the declaration's initializer,
/// so this reads the provenance the seal already re-derives instead of
/// inventing a second one: a `UserdataLocal` binding is a handle, and the
/// `host_owner` object operations reject it with "requires a Lua table". A
/// scalar local is not a table either. A binding the draft does not contain is
/// left to `validate_expr`, which reports the index itself, so an out-of-range
/// binding keeps its own diagnostic instead of being reported as a shape
/// refusal.
fn is_table_local(bindings: &[BindingPlan], expr: &ExprPlan) -> bool {
    match expr {
        ExprPlan::Local { binding, .. } => bindings
            .get(*binding)
            .is_none_or(|local| local.kind.is_table()),
        _ => false,
    }
}

fn is_numeric_target(bindings: &[BindingPlan], target: &TargetPlan) -> bool {
    matches!(target, TargetPlan::Index { table, key, .. }
        if is_table_local(bindings, table) && matches!(key.as_ref(), ExprPlan::Number { .. }))
}

/// The value class one expression carries, resolving a `Local` through the
/// class its binding was declared with. This is the only classifier the key and
/// object-key-value rules read, so a literal and a local holding the same class
/// cannot be judged differently.
///
/// `None` means the plan carries no class for the expression at all — a call, a
/// global name, an out-of-range binding. Callers keep the shape refusal that
/// already names those, so this predicate stays silent there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExprClass {
    Table,
    Userdata,
    Number,
    String,
    Bool,
    Nil,
}

const CONCAT_OPERAND: &str =
    "string concatenation requires a string literal or a proven string local";
const CONCAT_NUMBER: &str =
    "string concatenation requires two proven strings; numeric coercion is not admitted";
const CONCAT_POSITION: &str =
    "string concatenation is only admitted as a local initializer or terminal return value";
const CONCAT_PARENTHESIZED: &str = "string concatenation does not admit parenthesized operands";
const CONCAT_CHAIN: &str =
    "string concatenation chains are not admitted; bind an inner result to a local first";

const STRING_LENGTH_OPERAND: &str =
    "string length requires a string literal or a proven string local";
const STRING_LENGTH_POSITION: &str = "string length is only admitted as a terminal return value";
const TABLE_LENGTH_OPERAND: &str =
    "table length requires a table local declared with a fresh table constructor";
const TABLE_LENGTH_POSITION: &str = "table length is only admitted as a local initializer, number local assignment value, or terminal return value";

fn local_expr_class(bindings: &[BindingPlan], binding: BindingId) -> Option<ExprClass> {
    Some(match bindings.get(binding)?.kind {
        BindingKindPlan::TableLocal => ExprClass::Table,
        BindingKindPlan::UserdataLocal => ExprClass::Userdata,
        BindingKindPlan::ScalarLocal(ScalarClass::Number) => ExprClass::Number,
        BindingKindPlan::ScalarLocal(ScalarClass::String) | BindingKindPlan::ProvenStringLocal => {
            ExprClass::String
        }
        BindingKindPlan::ScalarLocal(ScalarClass::Bool) => ExprClass::Bool,
        BindingKindPlan::ScalarLocal(ScalarClass::Nil) => ExprClass::Nil,
    })
}

fn expr_class(bindings: &[BindingPlan], expr: &ExprPlan) -> Option<ExprClass> {
    match expr {
        ExprPlan::Table { .. } | ExprPlan::NumericList { .. } | ExprPlan::PackTable { .. } => {
            Some(ExprClass::Table)
        }
        ExprPlan::Number { .. }
        | ExprPlan::BinaryAdd { .. }
        | ExprPlan::BinarySub { .. }
        | ExprPlan::Product { .. }
        | ExprPlan::ReadNumber { .. }
        | ExprPlan::ReadNamedNumber { .. }
        | ExprPlan::TableLength { .. } => Some(ExprClass::Number),
        ExprPlan::String { .. } => Some(ExprClass::String),
        ExprPlan::Bool { .. } => Some(ExprClass::Bool),
        ExprPlan::Nil { .. } => Some(ExprClass::Nil),
        ExprPlan::Unpack { result, .. } => Some(match result {
            unpack::ResultPlan::Number { .. } => ExprClass::Number,
            unpack::ResultPlan::Text { .. } => ExprClass::String,
            unpack::ResultPlan::Nil => ExprClass::Nil,
        }),
        ExprPlan::UserdataLocal { .. } => Some(ExprClass::Userdata),
        ExprPlan::Local { binding, .. } => local_expr_class(bindings, *binding),
        _ => None,
    }
}

/// The one index-key rule, called from both walks.
///
/// `host_owner::set_edge` dispatches a write by the runtime key value: a
/// `Value::String` key takes the named arms, a `Value::Float` key the numeric
/// arms, and every other value the object arm, which requires a live table. A
/// string or number key is therefore admitted by class — literally or through a
/// scalar local — and a table key is admitted only through the object-key path,
/// which requires a table *local* and carries its own value rule. A boolean or
/// nil key has no dispatch arm: it falls to the object arm, whose
/// `checked_object_operand` faults on it, so the plan refuses it here at the
/// key's own span. A userdata handle is not a class the dispatcher keys on at
/// all.
fn index_key_refusal(bindings: &[BindingPlan], key: &ExprPlan) -> Option<&'static str> {
    match expr_class(bindings, key)? {
        ExprClass::String | ExprClass::Number => None,
        ExprClass::Table if matches!(key, ExprPlan::Local { .. }) => None,
        ExprClass::Table => Some("index key is a table value"),
        ExprClass::Bool => Some("index key is a boolean value"),
        ExprClass::Nil => Some("index key is a nil value"),
        ExprClass::Userdata => Some("index key is a userdata local"),
    }
}

/// The object-key value rule, called from both walks.
///
/// The dispatcher's object arm stores a live table, a Lua string or nil and
/// faults on every other class, so those three are admitted; a table is
/// admitted only as a table *local*, because a constructor at the key is a
/// value this subset does not carry. A number or a boolean under an object key
/// is a legal Lua write the host has no arm for, so refusing it is a subset
/// limit, not a host rule.
///
/// Only a table-class key reaches this rule: a string or number key takes a
/// dispatch arm where a number and a boolean are ordinary scalar values. The
/// decision is the value's class, so a string or nil held in a local is admitted
/// exactly where the literal is.
fn object_key_value_refusal(
    bindings: &[BindingPlan],
    key: &ExprPlan,
    value: &ExprPlan,
) -> Option<&'static str> {
    if expr_class(bindings, key) != Some(ExprClass::Table) {
        return None;
    }
    let admitted = match expr_class(bindings, value) {
        Some(ExprClass::String | ExprClass::Nil) => true,
        Some(ExprClass::Table) => matches!(value, ExprPlan::Local { .. }),
        Some(ExprClass::Number | ExprClass::Bool | ExprClass::Userdata) => false,
        None => return None,
    };
    (!admitted).then_some("object-key value requires a string, nil or table local")
}

/// The write forms `host_owner::set_edge` would fault on.
///
/// The dispatcher keys a write by the runtime key value: a `Value::String`
/// named key, a `Value::Float` numeric key, or an issued table object. A named
/// key accepts a string, bool, nil, number or live table target; a numeric key
/// accepts a string, nil, number or live table target. A bool at a numeric key
/// falls through to the dispatcher's last arm and faults with "edge target is
/// not an admitted Lua value", so a plan that admitted it would be a sealed
/// program the runtime rejects.
///
/// `__mode` has no exception in the value rule. A non-string mode is a legal
/// Lua write that the mode reader ignores, which disables weak mode; refusing
/// it would be stricter than the language, and accepting only some scalar
/// classes there would make identical Lua semantics depend on the value class.
///
/// A table-class key is the object form and keeps the object arm's own rule,
/// which [`object_key_value_refusal`] applies.
///
/// The decision is the value's class, not the expression shape that spells it:
/// once a local can hold a scalar, `t[1] = b` presents `ExprPlan::Local` and
/// must reach the same refusal as `t[1] = true`, because the runtime dispatcher
/// has no numeric-key bool writer for either. The key is resolved the same way,
/// so a numeric key held in a local takes the numeric arm here too.
fn edge_value_refusal(
    bindings: &[BindingPlan],
    target: &TargetPlan,
    value: &ExprPlan,
) -> Option<&'static str> {
    match target {
        TargetPlan::Name { .. } | TargetPlan::Field { .. } => None,
        TargetPlan::Index { key, .. } => match expr_class(bindings, key) {
            Some(ExprClass::Number)
                if value_scalar_class(bindings, value) == Some(ScalarClass::Bool) =>
            {
                Some("numeric key write does not admit a boolean")
            }
            _ => None,
        },
    }
}

#[cfg(test)]
#[test]
fn computed_numeric_keys_refuse_boolean_values() {
    let span = ast::Span { start: 0, end: 0 };
    let number = || Box::new(ExprPlan::Number { span, value: 1.0 });
    let table = || {
        Box::new(ExprPlan::Local {
            span,
            binding: 0,
            use_span: span,
        })
    };
    for key in [
        ExprPlan::BinaryAdd {
            span,
            lhs: number(),
            rhs: number(),
        },
        ExprPlan::BinarySub {
            span,
            lhs: number(),
            rhs: number(),
        },
        ExprPlan::ReadNumber {
            span,
            table: table(),
            key: number(),
            call: 0,
        },
    ] {
        let target = TargetPlan::Index {
            span,
            table: table(),
            key: Box::new(key),
        };
        assert_eq!(
            edge_value_refusal(&[], &target, &ExprPlan::Bool { span, value: true }),
            Some("numeric key write does not admit a boolean"),
            "{target:?}",
        );
    }
}

/// The scalar class a value expression carries, reading a `Local` through the
/// class its binding was declared with. `None` for a table-class value and for
/// every expression that is not a scalar guest value.
fn value_scalar_class(bindings: &[BindingPlan], value: &ExprPlan) -> Option<ScalarClass> {
    match value {
        ExprPlan::Number { .. } => Some(ScalarClass::Number),
        ExprPlan::String { .. } => Some(ScalarClass::String),
        ExprPlan::Bool { .. } => Some(ScalarClass::Bool),
        ExprPlan::Nil { .. } => Some(ScalarClass::Nil),
        ExprPlan::Local { binding, .. } => match bindings.get(*binding)?.kind {
            BindingKindPlan::ScalarLocal(class) => Some(class),
            BindingKindPlan::ProvenStringLocal => Some(ScalarClass::String),
            BindingKindPlan::TableLocal | BindingKindPlan::UserdataLocal => None,
        },
        _ => None,
    }
}

/// One operand position whose host operation requires a live table.
///
/// The list is closed so the planning walk and the validation walk can share
/// one rule: a position is added here once and both walks see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TablePosition {
    /// The receiver of a field or index write (`set_edge`).
    WriteReceiver,
    /// `setmetatable(owner, metatable)`'s first argument.
    MetatableOwner,
    /// `setmetatable`'s second argument. Nil is the documented way to clear a
    /// metatable, and the host honours it.
    MetatableTarget,
    /// `rawlen(value)`. The host answers a string's byte length, so a string
    /// operand is a value it can honour even though it is not a table.
    RawLenOperand,
    /// `rawget(owner, key)`'s owner.
    RawGetOwner,
    /// `rawget`'s key: the object-key form requires a live table.
    RawGetKey,
    /// `next(owner)`'s owner.
    NextOwner,
    /// The table read by the `rawequal(t[index], userdata)` observation.
    RawequalOperand,
}

impl TablePosition {
    /// Whether the host accepts nil here.
    fn admits_nil(self) -> bool {
        matches!(self, Self::MetatableTarget)
    }

    /// Whether the host accepts a string here.
    fn admits_string(self) -> bool {
        matches!(self, Self::RawLenOperand)
    }
}

/// The value class a receiver operand carries in the plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReceiverClass {
    Table,
    Userdata,
    Number,
    String,
    Bool,
    Nil,
}

/// The class of one receiver operand, read through the binding the plan sealed.
///
/// `None` means the plan has no class for the expression at all — a literal
/// operand, a call, a global name, an out-of-range binding. Those keep the
/// shape refusals that already name them, so this predicate stays silent and
/// the caller's shape guard decides. Only a `Local` can reach a receiver
/// position from source, so the class is the binding's declared kind.
fn receiver_class(bindings: &[BindingPlan], operand: &ExprPlan) -> Option<ReceiverClass> {
    match operand {
        ExprPlan::Nil { .. } => Some(ReceiverClass::Nil),
        ExprPlan::UserdataLocal { .. } => Some(ReceiverClass::Userdata),
        ExprPlan::Local { binding, .. } => bindings.get(*binding).map(|local| match local.kind {
            BindingKindPlan::TableLocal => ReceiverClass::Table,
            BindingKindPlan::UserdataLocal => ReceiverClass::Userdata,
            BindingKindPlan::ScalarLocal(ScalarClass::Number) => ReceiverClass::Number,
            BindingKindPlan::ScalarLocal(ScalarClass::String)
            | BindingKindPlan::ProvenStringLocal => ReceiverClass::String,
            BindingKindPlan::ScalarLocal(ScalarClass::Bool) => ReceiverClass::Bool,
            BindingKindPlan::ScalarLocal(ScalarClass::Nil) => ReceiverClass::Nil,
        }),
        _ => None,
    }
}

/// The one table-receiver rule.
///
/// Every place that needs a live table — a field or index write receiver, a
/// `setmetatable` owner, a `setmetatable` target that is not nil, a `rawlen`
/// operand, a `rawget` owner or object key, a `next` owner, and the `rawequal`
/// observation operand — calls this predicate with the position it guards.
/// A table is admitted. Nil is admitted only where the host clears rather than
/// keys, and a string only where the host reads bytes. Anything else is refused
/// here, before the host can fault on it, and the message names the class the
/// plan saw so a scalar receiver is distinguishable from a userdata handle.
///
/// The span the caller reports is the operand's own, not the statement's, so
/// the diagnostic points at the value whose class is wrong.
fn receiver_refusal(
    bindings: &[BindingPlan],
    operand: &ExprPlan,
    position: TablePosition,
) -> Option<&'static str> {
    let class = receiver_class(bindings, operand)?;
    match class {
        ReceiverClass::Table => None,
        ReceiverClass::Nil if position.admits_nil() => None,
        ReceiverClass::String if position.admits_string() => None,
        ReceiverClass::Userdata if position == TablePosition::WriteReceiver => {
            Some("write receiver is a userdata local")
        }
        ReceiverClass::Number if position == TablePosition::WriteReceiver => {
            Some("write receiver is a number local")
        }
        ReceiverClass::String if position == TablePosition::WriteReceiver => {
            Some("write receiver is a string local")
        }
        ReceiverClass::Bool if position == TablePosition::WriteReceiver => {
            Some("write receiver is a boolean local")
        }
        ReceiverClass::Nil if position == TablePosition::WriteReceiver => {
            Some("write receiver is a nil local")
        }
        ReceiverClass::Userdata => Some("table operand is a userdata local"),
        ReceiverClass::Number => Some("table operand is a number local"),
        ReceiverClass::String => Some("table operand is a string local"),
        ReceiverClass::Bool => Some("table operand is a boolean local"),
        ReceiverClass::Nil => Some("table operand is a nil local"),
    }
}

fn rawlen_literal_syntax(expr: &ast::Expr) -> Option<(ast::Span, ast::Span, &[u8])> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let ast::Expr::Name { span: callee, name } = base.as_ref() else {
        return None;
    };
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
    let [ast::Expr::String { span, bytes }] = args.exprs.as_slice() else {
        return None;
    };
    name.is("rawlen").then_some((*callee, *span, bytes))
}

fn rawlen_operand_admitted(
    unit: &Unit<'_>,
    call: ast::Span,
    callee: ast::Span,
    origin: SiteOrigin,
    operand: &ExprPlan,
    ordinary_chunk: bool,
) -> bool {
    match (origin, operand) {
        (SiteOrigin::LocalInitializer, ExprPlan::String { span, value })
            if ordinary_chunk && uses_implicit_root_env(unit, callee) =>
        {
            // Re-derive the declaration and literal from the source, not just
            // the draft's origin and the plan's string value class.
            unit.chunk().body.stmts.iter().any(|stmt| {
                let ast::Stmt::Local { names, values, .. } = stmt else {
                    return false;
                };
                let ([name], [initializer]) = (names.as_slice(), values.exprs.as_slice()) else {
                    return false;
                };
                !name.const_binding
                    && initializer.span() == call
                    && rawlen_literal_syntax(initializer) == Some((callee, *span, value.as_bytes()))
            })
        }
        (SiteOrigin::LocalInitializer, _) => false,
        (_, ExprPlan::Local { .. }) => true,
        (SiteOrigin::ReturnValue, ExprPlan::String { .. }) => uses_implicit_root_env(unit, callee),
        _ => false,
    }
}

fn uses_implicit_root_env(unit: &Unit<'_>, callee: ast::Span) -> bool {
    unit.use_at(callee).is_some_and(|resolved| {
        resolved.binding.is_none()
            && resolved.function_id == 0
            && has_no_visible_env(unit.resolution(), callee, resolved.function_id)
    })
}

/// Whether no `_ENV` declaration of `function_id` covers the callee byte.
///
/// A free name reads the lexically visible Lua 5.2 environment, so the builtin
/// proof holds only while no source `_ENV` binding of the same function is in
/// view. The interval is the resolver's half-open visibility: `visible_from`
/// is included and `visible_to` is not. This certifies only the builtin-name
/// proofs that call it: the specialised seals and the generic `rawget` string
/// read. Other builtin admissions do not consult this predicate. The
/// fixed-module grammar passes its own `Resolution` because it never builds a
/// `Unit`.
pub(super) fn has_no_visible_env(
    resolution: &resolve::Resolution,
    callee: ast::Span,
    function_id: u32,
) -> bool {
    !resolution.bindings.iter().any(|binding| {
        binding.name == b"_ENV"
            && binding.function_id == function_id
            && binding.visible_from <= callee.start
            && callee.start < binding.visible_to
    })
}

fn for_limit_receiver(
    bindings: &[BindingPlan],
    value: &ExprPlan,
) -> Result<BindingId, &'static str> {
    if let ExprPlan::Local { binding, .. } = value
        && is_table_local(bindings, value)
    {
        return Ok(*binding);
    }
    Err(match receiver_class(bindings, value) {
        Some(ReceiverClass::String) => {
            "numeric for rawlen bound requires an exact length of a table local, not a string local"
        }
        Some(ReceiverClass::Number) => {
            "numeric for rawlen bound requires an exact length of a table local, not a number local"
        }
        Some(ReceiverClass::Bool) => {
            "numeric for rawlen bound requires an exact length of a table local, not a boolean local"
        }
        Some(ReceiverClass::Nil) => {
            "numeric for rawlen bound requires an exact length of a table local, not nil"
        }
        _ => "numeric for rawlen bound requires an exact length of a fresh table local",
    })
}

fn rawget_key_admitted(bindings: &[BindingPlan], origin: SiteOrigin, key: &ExprPlan) -> bool {
    is_table_local(bindings, key)
        || (origin == SiteOrigin::LocalInitializer
            && matches!(key, ExprPlan::Number { value, .. } if value.is_finite()))
}

fn literal_mode(args: &[ExprPlan]) -> Option<&str> {
    match args.first() {
        Some(ExprPlan::String { value, .. }) => Some(value),
        _ => None,
    }
}

fn default_collect_arguments(args: &[ast::Expr]) -> bool {
    matches!(args, [] | [ast::Expr::Nil { .. }])
}

fn parenthesized_collect_call(expr: &ast::Expr) -> Option<(ast::Span, &ast::Expr)> {
    let ast::Expr::Paren { span, inner } = expr else {
        return None;
    };
    let ast::Expr::SuffixChain { base, .. } = inner.as_ref() else {
        return None;
    };
    matches!(base.as_ref(), ast::Expr::Name { name, .. } if name.bytes == b"collectgarbage")
        .then_some((*span, inner))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalCollect {
    Bare,
    Parenthesized(ast::Span),
}

impl TerminalCollect {
    fn origin(self) -> SiteOrigin {
        match self {
            Self::Bare => SiteOrigin::ReturnValue,
            Self::Parenthesized(_) => SiteOrigin::ParenthesizedCollectReturn,
        }
    }
}

/// Re-read the resolved root return and its original operands, including
/// whether the entire call has one layer of parentheses.
fn terminal_collect(
    unit: &Unit<'_>,
    call_span: ast::Span,
    callee_span: ast::Span,
    args: &[ExprPlan],
) -> Option<TerminalCollect> {
    let ast::Stmt::Return { values, .. } = unit.chunk().body.stmts.last()? else {
        return None;
    };
    let [value] = values.exprs.as_slice() else {
        return None;
    };
    let (form, call) = parenthesized_collect_call(value)
        .map_or((TerminalCollect::Bare, value), |(span, call)| {
            (TerminalCollect::Parenthesized(span), call)
        });
    if call.span() != call_span {
        return None;
    }
    let (callee, source_args) = direct_builtin_call(unit, call, b"collectgarbage")?;
    (callee == callee_span
        && match (source_args, args) {
            ([], []) => true,
            ([ast::Expr::Nil { span }], [ExprPlan::Nil { span: planned }]) => span == planned,
            (
                [ast::Expr::String { span, bytes }],
                [
                    ExprPlan::String {
                        span: planned,
                        value,
                    },
                ],
            ) => span == planned && bytes == b"collect" && value == "collect",
            _ => false,
        })
    .then_some(form)
}

fn default_collect_site(
    unit: &Unit<'_>,
    call_span: ast::Span,
    callee_span: ast::Span,
    origin: SiteOrigin,
    args: &[ExprPlan],
) -> bool {
    match origin {
        SiteOrigin::CallStatement => default_collect_statement(unit, call_span, callee_span, args),
        SiteOrigin::ReturnValue | SiteOrigin::ParenthesizedCollectReturn => {
            matches!(args, [] | [ExprPlan::Nil { .. }])
                && terminal_collect(unit, call_span, callee_span, args)
                    .is_some_and(|form| form.origin() == origin)
        }
        _ => false,
    }
}

/// Default collection is a direct top-level statement in the ordinary chunk,
/// not a general conversion from a nil value to a collector option. Compare
/// the real argument tokens instead of inserting a synthetic mode.
fn default_collect_statement(
    unit: &Unit<'_>,
    call_span: ast::Span,
    callee_span: ast::Span,
    args: &[ExprPlan],
) -> bool {
    if !matches!(args, [] | [ExprPlan::Nil { .. }]) || unit.text(callee_span) != "collectgarbage" {
        return false;
    }
    // The weak-entry terminal witness requires its own explicit collection
    // markers. Do not consume a near miss as an ordinary collection site.
    if let Some(ast::Stmt::Return { values, .. }) = unit.chunk().body.stmts.last()
        && let [value] = values.exprs.as_slice()
        && weak_value_entry::syntax(value).is_some()
    {
        return false;
    }
    unit.chunk().body.stmts.iter().any(|stmt| {
        let ast::Stmt::Call { call, .. } = stmt else {
            return false;
        };
        if call.span() != call_span {
            return false;
        }
        let Some((callee, source_args)) = direct_builtin_call(unit, call, b"collectgarbage") else {
            return false;
        };
        callee == callee_span
            && default_collect_arguments(source_args)
            && source_args.first().map(ast::Expr::span) == args.first().map(ExprPlan::span)
    })
}

/// Recognize exactly a decoded `restart` option with a single negated integer
/// token `1`. No parenthesized expression, other radix or equivalent numeric
/// value is folded into this source exception.
fn restart_minus_one(args: &[ast::Expr]) -> Option<ast::Span> {
    let [
        ast::Expr::String { bytes, .. },
        ast::Expr::Unary {
            span,
            op: ast::UnOp::Neg,
            expr,
        },
    ] = args
    else {
        return None;
    };
    (bytes == b"restart"
        && matches!(expr.as_ref(), ast::Expr::Number { raw, kind: ast::NumberKind::Integer, .. } if raw == "1"))
    .then_some(*span)
}

/// The table positions one admitted builtin call guards, in the order the host
/// inspects them, paired with the operand each one reads.
///
/// Both the planning walk and the validation walk call this, so a position
/// cannot be checked in one walk and forgotten in the other.
fn site_receiver_refusal(
    bindings: &[BindingPlan],
    op: BuiltinOp,
    origin: SiteOrigin,
    args: &[ExprPlan],
) -> Option<(ast::Span, &'static str)> {
    let positions: &[(TablePosition, &ExprPlan)] = match (op, args) {
        (BuiltinOp::SetMetatable, [owner, target]) => &[
            (TablePosition::MetatableOwner, owner),
            (TablePosition::MetatableTarget, target),
        ],
        (BuiltinOp::RawLen, [value]) => &[(TablePosition::RawLenOperand, value)],
        (BuiltinOp::RawGetObject, [owner, _]) if origin == SiteOrigin::LocalInitializer => {
            &[(TablePosition::RawGetOwner, owner)]
        }
        (BuiltinOp::RawGetObject, [owner, key]) => &[
            (TablePosition::RawGetOwner, owner),
            (TablePosition::RawGetKey, key),
        ],
        (BuiltinOp::NextIsEmpty, [owner]) => &[(TablePosition::NextOwner, owner)],
        (BuiltinOp::UserdataRawEqualNumber, [ExprPlan::UserdataNumberIndex { table, .. }, _]) => {
            &[(TablePosition::RawequalOperand, table.as_ref())]
        }
        _ => &[],
    };
    positions.iter().find_map(|(position, operand)| {
        receiver_refusal(bindings, operand, *position).map(|shape| (operand.span(), shape))
    })
}

fn validate_concat_or_expr(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    expr: &ExprPlan,
) -> Result<(), PlanError> {
    let ExprPlan::ConcatStrings { lhs, rhs, .. } = expr else {
        return validate_expr(unit, draft, expr);
    };
    for operand in [lhs.as_ref(), rhs.as_ref()] {
        validate_expr(unit, draft, operand)?;
        let shape = match expr_class(&draft.bindings, operand) {
            Some(ExprClass::String)
                if matches!(operand, ExprPlan::String { .. } | ExprPlan::Local { .. }) =>
            {
                continue;
            }
            Some(ExprClass::Number) => CONCAT_NUMBER,
            _ => CONCAT_OPERAND,
        };
        return Err(error(
            unit,
            Phase::Validate,
            operand.span(),
            PlanErrorKind::UnsupportedExpression { shape },
        ));
    }
    Ok(())
}

// The remaining expression contexts reject the read node directly.
fn validate_product(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    span: ast::Span,
    op: ProductOp,
    factors: &[ExprPlan],
) -> Result<(), PlanError> {
    let refuse = |span: ast::Span, shape: &'static str| {
        error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::UnsupportedExpression { shape },
        )
    };
    if !(2..=3).contains(&factors.len()) {
        return Err(refuse(span, "product chain has more than three factors"));
    }
    let Some(ast_expr) = local_initializer_at(&unit.chunk().body, span) else {
        return Err(refuse(span, "product chain is not a local initializer"));
    };
    let Some((ast_op, ast_factors)) = same_operator_product(ast_expr) else {
        return Err(refuse(
            span,
            "product chain operator is not multiplication or division",
        ));
    };
    let expected = match op {
        ProductOp::Mul => ast::BinOp::Mul,
        ProductOp::Div => ast::BinOp::Div,
    };
    if ast_op != expected || ast_factors.len() != factors.len() {
        return Err(refuse(
            span,
            "product chain operator is not multiplication or division",
        ));
    }
    let mut saw_local = false;
    for (planned, ast_factor) in factors.iter().zip(ast_factors) {
        if planned.span() != ast_factor.span() {
            return Err(refuse(
                planned.span(),
                "product operand span does not match the source",
            ));
        }
        match planned {
            ExprPlan::Number { value, span } => {
                let Some(canonical) = canonical_product_integer(unit.text(*span)) else {
                    return Err(refuse(
                        *span,
                        "product operand is not a canonical decimal integer literal",
                    ));
                };
                if canonical.to_bits() != value.to_bits() {
                    return Err(refuse(
                        *span,
                        "product operand is not a canonical decimal integer literal",
                    ));
                }
            }
            ExprPlan::Local { binding, span, .. } => {
                saw_local = true;
                let numeric = draft.bindings.get(*binding).is_some_and(|local| {
                    matches!(
                        local.kind,
                        BindingKindPlan::ScalarLocal(ScalarClass::Number)
                    )
                });
                if !numeric {
                    return Err(refuse(
                        *span,
                        "product operand is not a numeric chunk local",
                    ));
                }
                if unit
                    .resolution()
                    .bindings
                    .get(*binding)
                    .is_none_or(|binding| binding.const_binding || binding.function_id != 0)
                {
                    return Err(refuse(*span, "product operand is a const local"));
                }
            }
            other => {
                return Err(refuse(
                    other.span(),
                    "product operand is not a numeric chunk local or a canonical decimal integer literal",
                ));
            }
        }
        validate_expr(unit, draft, planned)?;
    }
    if !saw_local {
        return Err(refuse(span, "product chain has no numeric chunk local"));
    }
    Ok(())
}

fn validate_local_value(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    value: &ExprPlan,
) -> Result<(), PlanError> {
    if let ExprPlan::ReadNumber {
        span, table, key, ..
    } = value
    {
        if !is_table_local(&draft.bindings, table) {
            return Err(error(
                unit,
                Phase::Validate,
                *span,
                PlanErrorKind::UnsupportedExpression {
                    shape: number_read::RECEIVER,
                },
            ));
        }
        if !matches!(key.as_ref(), ExprPlan::Number { value, .. } if value.is_finite()) {
            return Err(error(
                unit,
                Phase::Validate,
                *span,
                PlanErrorKind::UnsupportedExpression {
                    shape: number_read::KEY,
                },
            ));
        }
        validate_expr(unit, draft, table)?;
        validate_expr(unit, draft, key)
    } else {
        validate_expr(unit, draft, value)
    }
}

fn validate_table_length_operand(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    operand: &ExprPlan,
) -> Result<(), PlanError> {
    validate_expr(unit, draft, operand)?;
    // The resolver checks the use at the operand span. The declaration walk
    // checks that the corresponding slot really holds a fresh table local.
    if !is_table_local(&draft.bindings, operand) {
        return Err(error(
            unit,
            Phase::Validate,
            operand.span(),
            PlanErrorKind::UnsupportedExpression {
                shape: TABLE_LENGTH_OPERAND,
            },
        ));
    }
    Ok(())
}

fn set_local_subtraction_order_refusal(
    value: &ExprPlan,
    target: BindingId,
) -> Option<&'static str> {
    let ExprPlan::BinarySub { lhs, rhs, .. } = value else {
        return None;
    };
    if matches!(lhs.as_ref(), ExprPlan::Number { .. }) {
        return Some("number subtraction assignment requires the target local on the left");
    }
    let (ExprPlan::Local { binding: left, .. }, ExprPlan::Local { binding: right, .. }) =
        (lhs.as_ref(), rhs.as_ref())
    else {
        return None;
    };
    if *left != target && *right == target {
        Some("number subtraction assignment requires the target local on the left")
    } else {
        None
    }
}

fn validate_block_exprs(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    block: &BlockPlan,
    ordinary_chunk: bool,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local {
                span: statement,
                value: ExprPlan::Unpack { span, operands, .. },
                ..
            } => unpack::validate(
                unit,
                draft,
                *statement,
                *span,
                operands,
                None,
                ordinary_chunk && std::ptr::eq(block, &draft.chunk),
            )?,
            PlanStmt::UnpackLocals {
                span,
                expr_span,
                operands,
                positions,
            } => unpack::validate(
                unit,
                draft,
                *span,
                *expr_span,
                operands,
                Some(positions.map(|(binding, _)| binding)),
                ordinary_chunk && std::ptr::eq(block, &draft.chunk),
            )?,
            PlanStmt::Local {
                value: ExprPlan::PackTable { .. },
                ..
            } => {
                pack::validate(
                    unit,
                    draft,
                    stmt,
                    ordinary_chunk && std::ptr::eq(block, &draft.chunk),
                )?;
            }
            PlanStmt::Local {
                value: ExprPlan::NumericList { span, items, .. },
                ..
            } => {
                let refuse = |span, shape| {
                    error(
                        unit,
                        Phase::Validate,
                        span,
                        PlanErrorKind::UnsupportedExpression { shape },
                    )
                };
                let last = items
                    .last()
                    .ok_or_else(|| refuse(*span, NUMERIC_LIST_ITEM))?;
                for item in items {
                    if !item.value.is_finite() {
                        return Err(refuse(item.span, NUMERIC_LIST_ITEM));
                    }
                }
                if let Some(separator) = trailing_list_separator(unit, last.span, *span) {
                    return Err(refuse(separator, NUMERIC_LIST_TRAILING));
                }
            }
            PlanStmt::Local {
                value: value @ ExprPlan::ConcatStrings { .. },
                ..
            } => {
                validate_concat_or_expr(unit, draft, value)?;
            }
            PlanStmt::Local {
                value: ExprPlan::TableLength { operand, .. },
                ..
            } => validate_table_length_operand(unit, draft, operand)?,
            PlanStmt::Local {
                value:
                    ExprPlan::ReadNamedNumber {
                        span, table, name, ..
                    },
                ..
            } => {
                let shape = if !ordinary_chunk {
                    number_read::NAMED_POSITION
                } else if name.starts_with("__") {
                    number_read::NAMED_KEY
                } else if !is_table_local(&draft.bindings, table) {
                    number_read::NAMED_RECEIVER
                } else {
                    validate_expr(unit, draft, table)?;
                    continue;
                };
                return Err(error(
                    unit,
                    Phase::Validate,
                    *span,
                    PlanErrorKind::UnsupportedExpression { shape },
                ));
            }
            PlanStmt::Local { value, .. } => validate_local_value(unit, draft, value)?,
            PlanStmt::Assign { target, value, .. } => {
                // The receiver first: a scalar or userdata handle faults before
                // the key or the value is looked at, so it is the shape to
                // name, at the receiver's own span. A name target returned in
                // the plan path and is not a table write.
                let Some(receiver) = target.receiver() else {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        target.span(),
                        PlanErrorKind::UnsupportedTarget {
                            shape: "name target on a table write",
                        },
                    ));
                };
                if let Some(shape) =
                    receiver_refusal(&draft.bindings, receiver, TablePosition::WriteReceiver)
                {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        receiver.span(),
                        PlanErrorKind::UnsupportedTarget { shape },
                    ));
                }
                if matches!(value, ExprPlan::UserdataLocal { .. })
                    && !is_numeric_target(&draft.bindings, target)
                {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        target.span(),
                        PlanErrorKind::UnsupportedTarget {
                            shape: "userdata store requires a numeric literal key",
                        },
                    ));
                }
                // The value classes `host_owner::set_edge` accepts, re-derived
                // from the draft rather than trusted from the planner. The
                // object-key rule below is the third target form and keeps its
                // own shape.
                if let Some(shape) = edge_value_refusal(&draft.bindings, target, value) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        target.span(),
                        PlanErrorKind::UnsupportedTarget { shape },
                    ));
                }
                match target {
                    TargetPlan::Name { .. } => {}
                    TargetPlan::Field { table, name, .. } => {
                        validate_expr(unit, draft, table)?;
                        if let ExprPlan::RootedWeakLookup { .. } = table.as_ref() {
                            weak_lookup_rooted_delete::certify_write(unit, name, value)?;
                        }
                    }
                    TargetPlan::Index { table, key, .. } => {
                        // The same two class rules the planning walk applies,
                        // re-derived from the draft and reported at the same
                        // operands: the key's own span for its class, and the
                        // value's own span for the object-key arm.
                        if let Some(shape) = index_key_refusal(&draft.bindings, key) {
                            return Err(error(
                                unit,
                                Phase::Validate,
                                key.span(),
                                PlanErrorKind::UnsupportedTarget { shape },
                            ));
                        }
                        if let Some(shape) = object_key_value_refusal(&draft.bindings, key, value) {
                            return Err(error(
                                unit,
                                Phase::Validate,
                                value.span(),
                                PlanErrorKind::UnsupportedExpression { shape },
                            ));
                        }
                        validate_expr(unit, draft, table)?;
                        validate_expr(unit, draft, key)?;
                    }
                }
                validate_expr(unit, draft, value)?;
            }
            PlanStmt::SetLocal { target, value, .. } => {
                let TargetPlan::Name { binding, .. } = target else {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        target.span(),
                        PlanErrorKind::UnsupportedTarget {
                            shape: "table target on a local write",
                        },
                    ));
                };
                // Re-derive the subset's number-to-number rule from the draft
                // instead of trusting the planner: the declared class and the
                // value's number shape are the two facts the store depends on.
                // An addition carries a number too, and `validate_expr` below
                // re-checks its two operands, so admitting it here does not
                // widen what the store can hold.
                let number_local = draft.bindings.get(*binding).is_some_and(|binding| {
                    matches!(
                        binding.kind,
                        BindingKindPlan::ScalarLocal(ScalarClass::Number)
                    )
                });
                if !number_local {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        target.span(),
                        PlanErrorKind::UnsupportedTarget {
                            shape: "name local is not a number scalar",
                        },
                    ));
                }
                if let Some(shape) = set_local_subtraction_order_refusal(value, *binding) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        value.span(),
                        PlanErrorKind::UnsupportedExpression { shape },
                    ));
                }
                if let ExprPlan::TableLength { operand, .. } = value {
                    if !ordinary_chunk {
                        return Err(error(
                            unit,
                            Phase::Validate,
                            value.span(),
                            PlanErrorKind::UnsupportedExpression {
                                shape: "table length assignment requires the ordinary whole-chunk seal",
                            },
                        ));
                    }
                    let span = target.span();
                    if !unit
                        .use_at(span)
                        .is_some_and(|site| site.binding == Some(*binding) && site.function_id == 0)
                        || !binding_visible_at(unit, *binding, span.start)?
                    {
                        return Err(error(
                            unit,
                            Phase::Validate,
                            span,
                            PlanErrorKind::ForeignBinding { binding: *binding },
                        ));
                    }
                    if unit.resolution().bindings[*binding].kind == resolve::BindingKind::ForIndex {
                        return Err(error(
                            unit,
                            Phase::Validate,
                            span,
                            PlanErrorKind::UnsupportedTarget {
                                shape: "numeric for index is read-only",
                            },
                        ));
                    }
                    validate_table_length_operand(unit, draft, operand)?;
                    continue;
                }
                if !matches!(
                    value,
                    ExprPlan::Number { .. }
                        | ExprPlan::ReadNumber { .. }
                        | ExprPlan::BinaryAdd { .. }
                        | ExprPlan::BinarySub { .. }
                ) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        value.span(),
                        PlanErrorKind::UnsupportedExpression {
                            shape: "number local assignment value is not a number literal",
                        },
                    ));
                }
                validate_local_value(unit, draft, value)?;
            }
            PlanStmt::Call { call, .. } => validate_expr(unit, draft, call)?,
            PlanStmt::Return {
                value: ExprPlan::StringLength { operand, .. },
                ..
            } if draft
                .chunk
                .stmts
                .last()
                .is_some_and(|last| std::ptr::eq(last, stmt)) =>
            {
                validate_expr(unit, draft, operand)?;
                if expr_class(&draft.bindings, operand) != Some(ExprClass::String) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        operand.span(),
                        PlanErrorKind::UnsupportedExpression {
                            shape: STRING_LENGTH_OPERAND,
                        },
                    ));
                }
            }
            PlanStmt::Return {
                value: ExprPlan::TableLength { operand, .. },
                ..
            } if draft
                .chunk
                .stmts
                .last()
                .is_some_and(|last| std::ptr::eq(last, stmt)) =>
            {
                validate_table_length_operand(unit, draft, operand)?;
            }
            PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(plan),
                ..
            } => {
                weak_value_entry::validate(
                    unit,
                    draft,
                    stmt,
                    plan,
                    ordinary_chunk && std::ptr::eq(block, &draft.chunk),
                )?;
            }
            PlanStmt::Return { value, .. } => validate_concat_or_expr(unit, draft, value)?,
            PlanStmt::Do { block, .. } => validate_block_exprs(unit, draft, block, ordinary_chunk)?,
            PlanStmt::If {
                cond,
                body,
                else_body,
                ..
            } => {
                validate_expr(unit, draft, cond)?;
                for arm in if_blocks(body, else_body) {
                    validate_block_exprs(unit, draft, arm, ordinary_chunk)?;
                }
            }
            PlanStmt::While { cond, body, .. } => {
                validate_expr(unit, draft, cond)?;
                validate_block_exprs(unit, draft, body, ordinary_chunk)?;
            }
            PlanStmt::NumericFor {
                limit,
                body,
                ipairs,
                ..
            } => {
                if ipairs.is_none() {
                    validate_expr(unit, draft, limit)?;
                }
                validate_block_exprs(unit, draft, body, ordinary_chunk)?;
            }
            PlanStmt::PairsSum { .. } | PlanStmt::Skipped { .. } | PlanStmt::Break { .. } => {}
        }
    }
    Ok(())
}

/// The value one binding can hold across this straight-line chunk.
///
/// The subset declares every local once and never copies a binding
/// (`local b = a` is refused as a non-table initializer), and the only
/// rebinding it admits is a number local from a number literal. A `SetLocal`
/// therefore never changes a binding's class, so a binding's class is still
/// fixed by the initializer that declared it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeldValue {
    Table,
    Scalar,
}

fn initializer_class(value: &ExprPlan) -> HeldValue {
    match value {
        // Both constructors establish a fresh table identity. A numeric list
        // writes only numeric keys, so the object-key holds are unchanged.
        ExprPlan::Table { .. } | ExprPlan::NumericList { .. } | ExprPlan::PackTable { .. } => {
            HeldValue::Table
        }
        _ => HeldValue::Scalar,
    }
}

/// What the walk knows about one `owner[key]` object-key pair.
#[derive(Clone, Copy)]
struct ObjectKeyHold {
    owner: BindingId,
    key: BindingId,
    /// The last write that is known to have run stored a table there.
    may_hold_table: bool,
}

impl ObjectKeyHold {
    /// Fold one write into the summary.
    ///
    /// A write that definitely ran replaces the pair's class: a table marks the
    /// pair and a scalar clears it. A write inside the single-armed `if` body
    /// may not have run, so a table there marks the pair and a scalar there
    /// cannot clear an earlier table.
    fn record(&mut self, table_value: bool, conditional: bool) {
        if table_value {
            self.may_hold_table = true;
        } else if !conditional {
            self.may_hold_table = false;
        }
    }
}

/// The value `owner[key]` may hold at one `rawget` site.
///
/// `host_owner::raw_get_object` can only return a Lua string or nil. A table
/// stored under the object key reaches that match as an issued array and faults
/// with "object rawget requires a Lua string or nil result". Relaxing the host
/// would not help: the value still has to come back through
/// `CompilerOp::ReturnScalar`, which accepts a scalar and nothing else. So the
/// plan is refused here, where the write that put the table there is still
/// visible.
///
/// One ordered walk of the chunk carries a summary of the object-key writes seen
/// so far, keyed by the owner and key bindings. The summary records the last
/// write at a pair, so it does tell a table value from a scalar at the same key:
///
/// - an unconditional write sets the pair to its value class, so
///   `o[k] = v; o[k] = "s"` accepts the later `rawget(o, k)`;
/// - a write inside the single-armed `if` body runs on one path only, so a
///   table written there marks the pair and a scalar written there cannot clear
///   it;
/// - a write under another owner or another key binding is another object
///   identity, and this subset cannot alias either: one binding is one table
///   for its whole scope, and `local b = a` is refused. Such a write therefore
///   neither marks nor clears the pair the rawget reads.
///
/// What it refuses conservatively: a table written at the pair inside an `if`
/// body, even when the branch cannot be taken, because the summary does not
/// evaluate the condition. Any write shape the summary does not model, such as
/// a future aliasing form, would have to be added for it to stay exact. It is
/// also a whole-pair refusal rather than a proof about the one execution that
/// runs.
fn validate_rawget_values(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    loop_trips: Option<u32>,
) -> Result<(), PlanError> {
    let mut held = vec![HeldValue::Scalar; draft.bindings.len()];
    let mut holds: Vec<ObjectKeyHold> = Vec::new();
    scan_rawget_block(
        unit,
        draft,
        &draft.chunk,
        false,
        loop_trips,
        &mut held,
        &mut holds,
    )
}

fn scan_rawget_block(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    block: &BlockPlan,
    conditional: bool,
    loop_trips: Option<u32>,
    held: &mut [HeldValue],
    holds: &mut Vec<ObjectKeyHold>,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local { binding, value, .. } => {
                if let Some(slot) = held.get_mut(*binding) {
                    *slot = initializer_class(value);
                }
            }
            PlanStmt::UnpackLocals { .. } => {}
            // A rebinding only stores a number into a number local, so the
            // held class it could change is already `Scalar`: nothing to fold.
            PlanStmt::SetLocal { .. } => {}
            PlanStmt::Assign { target, value, .. } => {
                let TargetPlan::Index { table, key, .. } = target else {
                    continue;
                };
                let (
                    ExprPlan::Local { binding: owner, .. },
                    ExprPlan::Local {
                        binding: key_binding,
                        ..
                    },
                ) = (table.as_ref(), key.as_ref())
                else {
                    continue;
                };
                if !is_table_local(&draft.bindings, table) || !is_table_local(&draft.bindings, key)
                {
                    continue;
                }
                let table_value = match value {
                    ExprPlan::Local { binding, .. } => {
                        held.get(*binding) == Some(&HeldValue::Table)
                    }
                    // A table constructor cannot reach here: the object-key
                    // value rule refuses it at the write. The arm keeps the
                    // summary correct if that rule ever widens.
                    value => initializer_class(value) == HeldValue::Table,
                };
                match holds
                    .iter_mut()
                    .find(|hold| hold.owner == *owner && hold.key == *key_binding)
                {
                    Some(hold) => hold.record(table_value, conditional),
                    None => holds.push(ObjectKeyHold {
                        owner: *owner,
                        key: *key_binding,
                        may_hold_table: table_value,
                    }),
                }
            }
            PlanStmt::Return { value, .. } => {
                let ExprPlan::Call { span, site } = value else {
                    continue;
                };
                let Some(planned) = draft.sites.get(*site as usize) else {
                    continue;
                };
                if planned.decision.op() != BuiltinOp::RawGetObject {
                    continue;
                }
                let [
                    ExprPlan::Local { binding: owner, .. },
                    ExprPlan::Local {
                        binding: key_binding,
                        ..
                    },
                ] = planned.args.as_slice()
                else {
                    continue;
                };
                if holds.iter().any(|hold| {
                    hold.owner == *owner && hold.key == *key_binding && hold.may_hold_table
                }) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        *span,
                        PlanErrorKind::UnsupportedCall {
                            shape: "rawget key may hold a table value",
                        },
                    ));
                }
            }
            PlanStmt::Do { block, .. } => {
                scan_rawget_block(unit, draft, block, conditional, None, held, holds)?;
            }
            PlanStmt::If {
                body, else_body, ..
            } => {
                // Two-armed source is numeric-only, so its stores cannot
                // change table state or require joining two table summaries.
                for arm in if_blocks(body, else_body) {
                    scan_rawget_block(unit, draft, arm, true, None, held, holds)?;
                }
            }
            PlanStmt::While { body, .. } | PlanStmt::NumericFor { body, .. } => {
                // Sealing re-proved the trip count. Object keys and value
                // classes are invariant, so the last trip has the same effects
                // as one pass over the writes in source order.
                if loop_trips.is_some_and(|trips| trips > 0) {
                    scan_rawget_block(unit, draft, body, conditional, None, held, holds)?;
                }
            }
            PlanStmt::Call { .. }
            | PlanStmt::PairsSum { .. }
            | PlanStmt::Skipped { .. }
            | PlanStmt::Break { .. } => {}
        }
    }
    Ok(())
}

fn validate_site_references(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    extra: &[ExprPlan],
) -> Result<(), PlanError> {
    fn visit(
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        expr: &ExprPlan,
        counts: &mut [u8],
    ) -> Result<(), PlanError> {
        match expr {
            ExprPlan::ParenthesizedCollect { call, .. } => visit(unit, draft, call, counts),
            ExprPlan::Call { span, site }
            | ExprPlan::NextIsEmpty {
                call_span: span,
                site,
                ..
            } => {
                let Some(planned) = draft.sites.get(*site as usize) else {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        *span,
                        PlanErrorKind::OutOfRangeReference {
                            what: "site",
                            value: u64::from(*site),
                            len: u32::try_from(draft.sites.len()).unwrap_or(u32::MAX),
                        },
                    ));
                };
                if planned.id != *site {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        *span,
                        PlanErrorKind::MissingSiteReference { site: *site },
                    ));
                }
                counts[*site as usize] = counts[*site as usize].saturating_add(1);
                // This grammar has no nested call in a callee or argument.
                // Do not follow corrupted indices recursively.
                if std::iter::once(&planned.callee)
                    .chain(&planned.args)
                    .any(|expr| {
                        matches!(
                            expr,
                            ExprPlan::Call { .. }
                                | ExprPlan::NextIsEmpty { .. }
                                | ExprPlan::ParenthesizedCollect { .. }
                        )
                    })
                {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        *span,
                        PlanErrorKind::MissingSiteReference { site: *site },
                    ));
                }
                Ok(())
            }
            ExprPlan::StringLength { operand, .. } => visit(unit, draft, operand, counts),
            ExprPlan::TableLength { operand, .. } => visit(unit, draft, operand, counts),
            // Descend into the operands so a corrupted plan that hides a call
            // under a native numeric operator still has its site checked.
            ExprPlan::BinaryAdd { lhs, rhs, .. }
            | ExprPlan::BinarySub { lhs, rhs, .. }
            | ExprPlan::ConcatStrings { lhs, rhs, .. }
            | ExprPlan::NumericLt { lhs, rhs, .. }
            | ExprPlan::NumericGt { lhs, rhs, .. } => {
                visit(unit, draft, lhs, counts)?;
                visit(unit, draft, rhs, counts)
            }
            ExprPlan::Product { factors, .. } => {
                for factor in factors {
                    visit(unit, draft, factor, counts)?;
                }
                Ok(())
            }
            ExprPlan::Table { .. }
            | ExprPlan::NumericList { .. }
            | ExprPlan::PackTable { .. }
            | ExprPlan::Unpack { .. }
            | ExprPlan::String { .. }
            | ExprPlan::Number { .. }
            | ExprPlan::Bool { .. }
            | ExprPlan::Nil { .. }
            | ExprPlan::Local { .. }
            | ExprPlan::GlobalName { .. }
            | ExprPlan::AllocUserdataLocal { .. }
            | ExprPlan::UserdataLocal { .. }
            | ExprPlan::UserdataNumberIndex { .. }
            | ExprPlan::ReadNumber { .. }
            | ExprPlan::ReadNamedNumber { .. }
            | ExprPlan::WeakValueEntryCheck(_)
            | ExprPlan::RootedWeakLookup { .. } => Ok(()),
        }
    }
    fn walk(
        unit: &Unit<'_>,
        draft: &PlanDraft<'_>,
        block: &BlockPlan,
        counts: &mut [u8],
    ) -> Result<(), PlanError> {
        for stmt in &block.stmts {
            match stmt {
                PlanStmt::Local { value, .. } => visit(unit, draft, value, counts)?,
                PlanStmt::UnpackLocals { .. } => {}
                PlanStmt::Assign { target, value, .. } => {
                    match target {
                        TargetPlan::Name { .. } => {}
                        TargetPlan::Field { table, .. } => visit(unit, draft, table, counts)?,
                        TargetPlan::Index { table, key, .. } => {
                            visit(unit, draft, table, counts)?;
                            visit(unit, draft, key, counts)?;
                        }
                    }
                    visit(unit, draft, value, counts)?;
                }
                PlanStmt::SetLocal { value, .. } => visit(unit, draft, value, counts)?,
                PlanStmt::Call { call, .. } => visit(unit, draft, call, counts)?,
                PlanStmt::Return { value, .. } => visit(unit, draft, value, counts)?,
                PlanStmt::Do { block, .. } => walk(unit, draft, block, counts)?,
                PlanStmt::If {
                    cond,
                    body,
                    else_body,
                    ..
                } => {
                    visit(unit, draft, cond, counts)?;
                    for arm in if_blocks(body, else_body) {
                        walk(unit, draft, arm, counts)?;
                    }
                }
                PlanStmt::While { cond, body, .. } => {
                    visit(unit, draft, cond, counts)?;
                    walk(unit, draft, body, counts)?;
                }
                PlanStmt::NumericFor { limit, body, .. } => {
                    visit(unit, draft, limit, counts)?;
                    walk(unit, draft, body, counts)?;
                }
                PlanStmt::PairsSum { .. } | PlanStmt::Skipped { .. } | PlanStmt::Break { .. } => {}
            }
        }
        Ok(())
    }

    let mut counts = vec![0u8; draft.sites.len()];
    walk(unit, draft, &draft.chunk, &mut counts)?;
    for expr in extra {
        visit(unit, draft, expr, &mut counts)?;
    }
    for (index, site) in draft.sites.iter().enumerate() {
        if site.id as usize != index {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::DuplicateSite { site: site.id },
            ));
        }
    }
    for (index, count) in counts.iter().enumerate() {
        if *count > 1 {
            let site = &draft.sites[index];
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::DuplicateSiteReference { site: site.id },
            ));
        }
    }
    for (index, count) in counts.iter().enumerate() {
        if *count == 0 {
            let site = &draft.sites[index];
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::UnreferencedSite { site: site.id },
            ));
        }
    }
    Ok(())
}

/// Every binding visible at `at`, in resolution order and before any class
/// filter.
///
/// The caller checks the userdata class on this unfiltered set and only then
/// narrows to table roots: filtering first would hide the handle the
/// `WrongRoots` refusal exists to catch.
fn visible_binding_ids(
    unit: &Unit<'_>,
    bindings: &[BindingPlan],
    at: u32,
) -> Result<Vec<BindingId>, PlanError> {
    let mut visible = Vec::new();
    for (index, resolved) in unit.resolution().bindings.iter().enumerate() {
        if resolved.function_id != 0
            || resolved.kind != resolve::BindingKind::Local
            || resolved.const_binding
        {
            continue;
        }
        if resolved.visible_from <= at && at < resolved.visible_to {
            if index >= bindings.len() {
                return Err(error(
                    unit,
                    Phase::Validate,
                    resolved.span,
                    PlanErrorKind::BindingOutOfRange {
                        binding: index,
                        len: u32::try_from(bindings.len()).unwrap_or(u32::MAX),
                    },
                ));
            }
            visible.push(index);
        }
    }
    Ok(visible)
}

fn validate_sites_and_calls(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: &PlanDraft<'_>,
    callable: Option<&CallablePlan>,
) -> Result<(), PlanError> {
    if let Some(call) = draft
        .calls
        .iter()
        .find(|call| call.origin == HostOrigin::RootedWeakLookupRead)
        && !weak_lookup_rooted_delete::profile_admits(profile)
    {
        return Err(error(
            unit,
            Phase::Validate,
            call.span,
            PlanErrorKind::UnsupportedTarget {
                shape: "unproven rooted weak lookup",
            },
        ));
    }
    for (index, call) in draft.calls.iter().enumerate() {
        if call.id != u32::try_from(index).unwrap_or(u32::MAX) {
            return Err(error(
                unit,
                Phase::Validate,
                call.span,
                PlanErrorKind::BudgetMismatch {
                    counter: "host_calls",
                    planned: call.id,
                    actual: u32::try_from(index).unwrap_or(u32::MAX),
                },
            ));
        }
        if call.target.name != call.target.schema.name
            || call.target.params
                != call
                    .target
                    .schema
                    .params
                    .iter()
                    .map(|param| param.schema.clone())
                    .collect::<Vec<_>>()
            || call.target.return_type != call.target.schema.return_type
        {
            return Err(error(
                unit,
                Phase::Validate,
                call.span,
                PlanErrorKind::CatalogSchemaMismatch {
                    name: call.target.name.clone(),
                    expected: format!("{:?}", call.target.params),
                    actual: format!("{:?}", call.target.schema),
                },
            ));
        }
    }

    for call in &draft.calls {
        let expected = match call.origin {
            HostOrigin::SafepointNewTable => Some(validate_target(
                catalog,
                profile,
                super::host_owner::NEW_TABLE_AT_SAFEPOINT,
                call.span,
                diagnostic_position(unit, call.span),
            )?),
            HostOrigin::Compiler(op) => {
                let name = profile
                    .compiler_op(op)
                    .ok_or_else(|| {
                        error(
                            unit,
                            Phase::Validate,
                            call.span,
                            PlanErrorKind::MissingCatalogEntry {
                                name: op.name().into(),
                            },
                        )
                    })?
                    .name;
                Some(validate_target(
                    catalog,
                    profile,
                    name,
                    call.span,
                    diagnostic_position(unit, call.span),
                )?)
            }
            HostOrigin::UserdataCallableObserver => Some(validate_target(
                catalog,
                profile,
                userdata_callable::observer_target(unit, profile, call.span)?,
                call.span,
                diagnostic_position(unit, call.span),
            )?),
            HostOrigin::StringLength | HostOrigin::TableLength => Some(validate_target(
                catalog,
                profile,
                RAW_LEN_HOST,
                call.span,
                diagnostic_position(unit, call.span),
            )?),
            HostOrigin::PendingTableRead
            | HostOrigin::WeakValueEntryRead
            | HostOrigin::RootedWeakLookupRead => Some(pending_table_argument::read_target(
                unit,
                call.span,
                Phase::Validate,
            )?),
            HostOrigin::PendingTableConsume => Some(validate_target(
                catalog,
                profile,
                "lua_internal::set_metatable",
                call.span,
                diagnostic_position(unit, call.span),
            )?),
            HostOrigin::RunningCallAllocation
            | HostOrigin::RunningCallControl
            | HostOrigin::ClosureQualification
            | HostOrigin::SharedUpvalueQualification
            | HostOrigin::TableFieldCallable
            | HostOrigin::MethodCall
            | HostOrigin::TableCall
            | HostOrigin::IndexMeta
            | HostOrigin::TableLengthCallback
            | HostOrigin::TableIteration
            | HostOrigin::NestedTableFieldChain
            | HostOrigin::DetachedInnerCapture
            | HostOrigin::MutableNumberUpvalue
            | HostOrigin::Source(_) => None,
        };
        if let Some(target) = expected
            && target != call.target
        {
            return Err(error(
                unit,
                Phase::Validate,
                call.span,
                PlanErrorKind::CallOwnerMismatch { call: call.id },
            ));
        }
    }
    let mut referenced = 0;
    mark_block_calls(unit, draft, &draft.chunk, &mut referenced)?;
    match callable {
        Some(CallablePlan::ClosureQualification(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::SharedUpvalueQualification(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TableFieldCallable(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::MethodCall(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TableCall(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::IndexFallback(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::NewindexStore(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TableIteration(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TableLength(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::NextTableSum(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::RecursiveSum(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::RecursiveAccumulator(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TwoParamSum(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalBranch(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalEquality(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLessThan(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalNotEqual(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalArms(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLeLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalMixedArms(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameEquality(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameInequality(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalEqNameThen(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameLe(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalNotEqualLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameLeLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameLtMixed(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameNeMixed(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameEqMixed(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameEqArms(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoNameLeMixed(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLeNameThen(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalNeNameThen(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalGuardReturn(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TwoNameLocal(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::LocalSwap(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalAdd(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSub(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalProduct(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoLocalSum(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalMinusLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalMulAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfAddAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalAddAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalAddAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSubAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalTimesLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalDivLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalModLiteral(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSelfSum(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSelfDiff(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSelfProduct(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSelfQuotient(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalSelfRemainder(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfMulAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfSubAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfDivAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfRemAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalModAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalDivAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoLocalMod(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalModAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalDivAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalMulAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalSubAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalCmpAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalSelfConcatAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalConcatAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalTwoLocalConcatAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnParenthesisedSelf(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNegatedLocal(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnDoubleParenthesisedSelf(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNegatedParenthesisedLocal(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalNegAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::TerminalLocalParenAssign(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::NestedTableFieldChain(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::DetachedInnerCapture(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::MutableNumberUpvalue(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::FloatProducer(plan)) => {
            plan.validate_calls(unit, draft, &mut referenced)?;
        }
        Some(CallablePlan::UserdataBool(plan, finish)) => {
            plan.validate_calls(unit, draft, &mut referenced)?;
            mark_call(
                unit,
                draft,
                &mut referenced,
                *finish,
                HostOrigin::Compiler(CompilerOp::ReturnScalar),
                plan.finish_span,
            )?;
        }
        Some(CallablePlan::UserdataCompletion(plan, _) | CallablePlan::UserdataResult(plan, _)) => {
            plan.validate_calls(unit, draft, &mut referenced)?;
        }
        Some(CallablePlan::ZeroArgCollect(plan)) => {
            plan.validate_calls(unit, draft, &mut referenced, profile)?;
        }
        Some(CallablePlan::LexicalTableResult(plan)) => {
            plan.validate_calls(unit, draft, &mut referenced, profile)?;
        }
        Some(CallablePlan::RunningCallGc(plan)) => {
            plan.validate_calls(unit, catalog, draft, &mut referenced, profile)?;
        }
        Some(CallablePlan::ParallelAssignmentGc(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::AllocationSafepoint(plan)) => {
            plan.validate_calls(unit, draft, &mut referenced, profile)?;
        }
        Some(CallablePlan::PendingTableArgument(plan)) => {
            plan.validate_calls(unit, draft, &mut referenced, profile)?;
        }
        Some(CallablePlan::DynamicCall(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::DynamicCallMissingArgument(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::DynamicCallParenthesized(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::DynamicCallTailCollect(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLiteralQuotient(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLiteralConcatChain(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNegatedLiteralMod(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNegatedPower(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnRightPower(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoLiteralPower(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnZeroAndString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNilOrString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnFalseOrString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTrueOrString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnZeroOrString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTrueAndString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnFalseAndString(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNotFalse(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnNotTrue(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnOneLtTwo(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoLtOne(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnOneGtTwo(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoGtOne(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnOneGeTwo(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoGeOne(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnOneLeTwo(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnTwoLeOne(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnOneEqTwo(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnListIndex(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnAliasWrite(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ObjectKeyAlias(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnParallelIndexSwap(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ParallelIndexValueSwap(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ParallelIndexSavedIndex(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::MissingKeyRead(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ReturnLocalIndex(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ExecCalls(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ProtectedCall(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::ShortCircuit(plan)) => {
            plan.validate(unit, catalog, profile, draft, &mut referenced)?;
        }
        Some(CallablePlan::UserdataFinalizer(plan, _, install)) => {
            plan.validate_calls(unit, draft, &mut referenced)?;
            if let Some(ExprPlan::Call { span, site }) = &install.run_control {
                mark_source_call(
                    unit,
                    draft,
                    &mut referenced,
                    *site,
                    *span,
                    SiteOrigin::FinalizerRunControl,
                )?;
            }
            mark_block_calls(unit, draft, &install.setup, &mut referenced)?;
            mark_call(
                unit,
                draft,
                &mut referenced,
                install.write,
                HostOrigin::Compiler(CompilerOp::InstallUserdataGc),
                install.write_span,
            )?;
            if let Some(publish) = &install.publish {
                mark_call(
                    unit,
                    draft,
                    &mut referenced,
                    publish.call,
                    HostOrigin::Compiler(CompilerOp::CollectPendingFinalizers),
                    publish.span,
                )?;
                if let Some(handoff) = &publish.handoff {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        handoff.call,
                        HostOrigin::Compiler(CompilerOp::FinishFinalizerHandoff),
                        handoff.span,
                    )?;
                    if let Some(invoke) = &handoff.invoke {
                        mark_call(
                            unit,
                            draft,
                            &mut referenced,
                            invoke.issue,
                            HostOrigin::Compiler(CompilerOp::IssueRootedFinalizer),
                            invoke.span,
                        )?;
                        if let Some(complete) = &invoke.complete {
                            mark_call(
                                unit,
                                draft,
                                &mut referenced,
                                complete.call,
                                HostOrigin::Compiler(CompilerOp::CompleteRootedFinalizer),
                                complete.span,
                            )?;
                            if let Some(retire) = &complete.retire {
                                mark_call(
                                    unit,
                                    draft,
                                    &mut referenced,
                                    retire.call,
                                    HostOrigin::Compiler(CompilerOp::RetireRootedFinalizer),
                                    retire.span,
                                )?;
                                if let Some((call, span)) = retire.collect {
                                    mark_call(
                                        unit,
                                        draft,
                                        &mut referenced,
                                        call,
                                        HostOrigin::Compiler(
                                            CompilerOp::CollectAfterFinalizerRetirement,
                                        ),
                                        span,
                                    )?;
                                }
                            }
                        }
                    }
                }
            }
            if let Some(setup) = &install.shared_table {
                // The attachment's import follows the unchanged handoff prefix.
                mark_block_calls(unit, draft, setup, &mut referenced)?;
                validate_block_exprs(unit, draft, setup, false)?;
            }
            if let Some((call, span)) = install.child_metatable_write {
                mark_call(
                    unit,
                    draft,
                    &mut referenced,
                    call,
                    HostOrigin::Compiler(CompilerOp::GetRootedFinalizerMetatable),
                    span,
                )?;
            }
            if let Some((call, span)) = install.read_metatable {
                mark_call(
                    unit,
                    draft,
                    &mut referenced,
                    call,
                    HostOrigin::Compiler(CompilerOp::ReadRetainedFinalizerUserdata),
                    span,
                )?;
            }
            if let Some(fresh) = &install.fresh {
                for (call, span, op) in [
                    (
                        fresh.alloc.0,
                        fresh.alloc.1,
                        CompilerOp::AllocFreshFinalizerUserdata,
                    ),
                    (
                        fresh.clear.0,
                        fresh.clear.1,
                        CompilerOp::ClearRetainedFinalizerEdge,
                    ),
                    (
                        fresh.select.0,
                        fresh.select.1,
                        CompilerOp::SelectFreshFinalizer,
                    ),
                ] {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        call,
                        HostOrigin::Compiler(op),
                        span,
                    )?;
                }
                if let Some((call, span)) = fresh.handoff {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        call,
                        HostOrigin::Compiler(CompilerOp::FinishFinalizerHandoff),
                        span,
                    )?;
                }
                if let Some((call, span)) = fresh.invoke {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        call,
                        HostOrigin::Compiler(CompilerOp::IssueRootedFinalizer),
                        span,
                    )?;
                }
                if let Some((call, span)) = fresh.complete {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        call,
                        HostOrigin::Compiler(CompilerOp::CompleteRootedFinalizer),
                        span,
                    )?;
                }
                if let Some((call, span)) = fresh.retire {
                    mark_call(
                        unit,
                        draft,
                        &mut referenced,
                        call,
                        HostOrigin::Compiler(CompilerOp::RetireRootedFinalizer),
                        span,
                    )?;
                }
                if let Some(reclaim) = &fresh.reclaim {
                    for (call, span, op) in [
                        (
                            reclaim.clear.0,
                            reclaim.clear.1,
                            CompilerOp::ClearRetainedFinalizerEdge,
                        ),
                        (
                            reclaim.collect.0,
                            reclaim.collect.1,
                            CompilerOp::CollectAfterFinalizerRetirement,
                        ),
                    ] {
                        mark_call(
                            unit,
                            draft,
                            &mut referenced,
                            call,
                            HostOrigin::Compiler(op),
                            span,
                        )?;
                    }
                }
            }
        }
        None => {}
    }
    if let Some(call) = draft.calls.get(referenced) {
        return Err(error(
            unit,
            Phase::Validate,
            call.span,
            PlanErrorKind::CallWithoutSite { call: call.id },
        ));
    }
    // Only the ordinary seal has no callable and re-proves a table length's
    // numeric border and metatable constraints after this walk.
    validate_block_exprs(unit, draft, &draft.chunk, callable.is_none())?;

    for site in &draft.sites {
        let call = &draft.calls[site.call as usize]; // checked by mark_block_calls
        if site.callee.span() != site.callee_span
            || !matches!(site.callee, ExprPlan::GlobalName { .. })
        {
            return Err(error(
                unit,
                Phase::Validate,
                site.callee_span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: "expr:name(global)".to_string(),
                    plan_shape: format!("{:?}", site.callee.kind()),
                },
            ));
        }
        let position = draft.positions.position(site.span).ok_or_else(|| {
            error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::OutOfRangeReference {
                    what: "span",
                    value: u64::from(site.span.start),
                    len: unit.source_len(),
                },
            )
        })?;
        if site.line != position.line || site.column != position.column {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::ShapeMismatch {
                    ast_shape: format!("line:{} column:{}", position.line, position.column),
                    plan_shape: format!("line:{} column:{}", site.line, site.column),
                },
            ));
        }

        let op = site.decision.op();
        let ExprPlan::GlobalName { name, .. } = &site.callee else {
            unreachable!("checked above")
        };
        if op == BuiltinOp::CollectGarbageCollect
            && matches!(
                site.origin,
                SiteOrigin::ReturnValue | SiteOrigin::ParenthesizedCollectReturn
            )
            && callable.is_some()
        {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::WrongSiteTarget { site: site.id },
            ));
        }
        let default_collect = callable.is_none()
            && default_collect_site(unit, site.span, site.callee_span, site.origin, &site.args);
        let mode = if default_collect {
            Some("collect")
        } else {
            literal_mode(&site.args)
        };
        let mode_rule = site_mode_rule(profile, name, mode, site.args.len());
        if unit.text(site.callee_span) != name || mode_rule.map(|rule| rule.op) != Some(op) {
            return Err(error(
                unit,
                Phase::Validate,
                site.callee_span,
                PlanErrorKind::WrongSiteTarget { site: site.id },
            ));
        }
        let gc_option_site = mode_rule.is_some_and(is_gc_option_target);
        let expected_args = if gc_option_site {
            mode_rule.map(|rule| rule.target.params.len()).unwrap_or(0)
        } else {
            match op {
                BuiltinOp::SetMetatable
                | BuiltinOp::RawGetObject
                | BuiltinOp::UserdataRawEqualNumber => 2,
                BuiltinOp::CollectGarbageCollect
                | BuiltinOp::CollectGarbageCount
                | BuiltinOp::CollectGarbageStep
                | BuiltinOp::CollectGarbageIsRunning
                | BuiltinOp::RawLen
                | BuiltinOp::NextIsEmpty => 1,
            }
        };
        if !default_collect && site.args.len() != expected_args {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::WrongArity {
                    expected: u8::try_from(expected_args).unwrap_or(u8::MAX),
                    actual: site.args.len(),
                },
            ));
        }
        // The shared class rule, re-derived from the draft. An operand whose
        // class the plan knows is refused here, at its own span, instead of
        // reaching the host or surfacing as a whole-site shape mismatch.
        if site.origin != SiteOrigin::ForLimit
            && let Some((operand_span, shape)) =
                site_receiver_refusal(&draft.bindings, op, site.origin, &site.args)
        {
            return Err(error(
                unit,
                Phase::Validate,
                operand_span,
                PlanErrorKind::UnsupportedCall { shape },
            ));
        }
        let operands_match = if default_collect {
            op == BuiltinOp::CollectGarbageCollect
        } else if gc_option_site {
            match site.args.as_slice() {
                [ExprPlan::String { .. }] | [ExprPlan::String { .. }, ExprPlan::Nil { .. }] => true,
                [
                    ExprPlan::String { value: mode, .. },
                    ExprPlan::Number { value, .. },
                ] => {
                    *value >= 0.0
                        || (*value == -1.0
                            && mode == "restart"
                            && site.origin == SiteOrigin::CallStatement)
                }
                [ExprPlan::String { .. }, ExprPlan::String { span, value }] => {
                    if super::host_owner::parse_gc_numeric_string(value).is_none() {
                        return Err(error(
                            unit,
                            Phase::Validate,
                            *span,
                            PlanErrorKind::UnsupportedCall {
                                shape: GC_NUMERIC_STRING_REQUIRED,
                            },
                        ));
                    }
                    // The shape ledger still compares the original decoded AST bytes.
                    true
                }
                _ => false,
            }
        } else {
            match (op, site.args.as_slice()) {
                (
                    BuiltinOp::SetMetatable,
                    [
                        ExprPlan::Local { .. },
                        ExprPlan::Local { .. } | ExprPlan::Nil { .. },
                    ],
                ) => true,
                // The mode-aware lookup above already checked the literal's value.
                (
                    BuiltinOp::CollectGarbageCollect | BuiltinOp::CollectGarbageCount,
                    [ExprPlan::String { .. }],
                ) => true,
                // The numeric-key proof will independently check the ForLimit
                // operand's class and length at the header, after this site is sealed.
                (BuiltinOp::RawLen, [_]) if site.origin == SiteOrigin::ForLimit => true,
                (BuiltinOp::RawLen, [operand]) => rawlen_operand_admitted(
                    unit,
                    site.span,
                    site.callee_span,
                    site.origin,
                    operand,
                    callable.is_none(),
                ),
                (BuiltinOp::RawGetObject, [owner, key]) => {
                    is_table_local(&draft.bindings, owner)
                        && rawget_key_admitted(&draft.bindings, site.origin, key)
                }
                (BuiltinOp::NextIsEmpty, [owner]) => is_table_local(&draft.bindings, owner),
                (
                    BuiltinOp::UserdataRawEqualNumber,
                    [
                        ExprPlan::UserdataNumberIndex { .. },
                        ExprPlan::UserdataLocal { .. },
                    ],
                ) => true,
                _ => false,
            }
        };
        if !operands_match {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::WrongSiteTarget { site: site.id },
            ));
        }
        let Some(target_name) = mode_rule.map(|rule| rule.target.name) else {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::MissingCatalogEntry {
                    name: op.name().to_string(),
                },
            ));
        };
        let default_target = validate_target(catalog, profile, target_name, site.span, position)?;
        #[cfg(test)]
        let effective = match draft
            .target_overrides
            .iter()
            .find(|(override_site, _)| *override_site == site.id)
        {
            Some((_, target)) => {
                let credentialed =
                    validate_target(catalog, profile, &target.name, site.span, position)?;
                if credentialed != *target
                    || !target.same_schema_shape(&default_target)
                    || !target.same_schema_shape(&call.target)
                {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        site.span,
                        PlanErrorKind::WrongSiteTarget { site: site.id },
                    ));
                }
                target
            }
            None => &default_target,
        };
        #[cfg(not(test))]
        let effective = &default_target;
        if call.target != *effective {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::WrongSiteTarget { site: site.id },
            ));
        }

        if matches!(
            op,
            BuiltinOp::CollectGarbageCollect | BuiltinOp::CollectGarbageStep
        ) {
            // The lexical table-result seal has already checked each packet
            // against its own activation. The ordinary walk sees only root
            // frame locals and would omit the child-owned table.
            if matches!(callable, Some(CallablePlan::LexicalTableResult(_))) {
                continue;
            }
            // The producer path builds its roots from the plan's bindings rather
            // than from the resolution, so it gets the same unfiltered visible
            // set the resolution path reports. The userdata check runs on that
            // set *before* the table filter: a filter first would drop the
            // handle and leave `WrongRoots` unable to fire.
            let visible = if matches!(callable, Some(CallablePlan::FloatProducer(_))) {
                draft
                    .bindings
                    .iter()
                    .filter(|binding| {
                        binding.visible_from <= site.span.start
                            && site.span.start < binding.visible_to
                    })
                    .map(|binding| binding.id)
                    .collect()
            } else {
                visible_binding_ids(unit, &draft.bindings, site.span.start)?
            };
            if visible
                .iter()
                .any(|&id| draft.bindings[id].kind == BindingKindPlan::UserdataLocal)
            {
                return Err(error(
                    unit,
                    Phase::Validate,
                    site.span,
                    PlanErrorKind::WrongRoots { site: site.id },
                ));
            }
            // The root array is tables only: a scalar local is a guest value
            // with no heap object to root.
            let live: Vec<BindingId> = visible
                .into_iter()
                .filter(|&id| draft.bindings[id].kind.is_table())
                .collect();
            if site.roots != live {
                let kind = site.roots.iter().find(|root| !live.contains(root)).map_or(
                    PlanErrorKind::WrongRoots { site: site.id },
                    |binding| PlanErrorKind::RootNotLive {
                        site: site.id,
                        binding: *binding,
                    },
                );
                return Err(error(unit, Phase::Validate, site.span, kind));
            }
            let count = u32::try_from(site.roots.len()).unwrap_or(u32::MAX);
            let limit = draft.caps.collection_roots.min(S1A_ROOT_SLOTS);
            if count > limit {
                return Err(cap_error(unit, "collection_roots", count, limit, site.span));
            }
        } else if !site.roots.is_empty() {
            return Err(error(
                unit,
                Phase::Validate,
                site.span,
                PlanErrorKind::WrongRoots { site: site.id },
            ));
        }
    }
    Ok(())
}

fn validate_target(
    catalog: &HostApiCatalog,
    profile: &Profile,
    name: &str,
    span: ast::Span,
    position: Position,
) -> Result<HostTarget, PlanError> {
    resolve_target(catalog, profile, name, span, position).map_err(|mut error| {
        error.phase = Phase::Validate;
        error
    })
}

fn mark_call(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    next: &mut usize,
    id: HostCallId,
    origin: HostOrigin,
    span: ast::Span,
) -> Result<(), PlanError> {
    let ordinal = id as usize;
    let Some(call) = draft.calls.get(ordinal) else {
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::OutOfRangeReference {
                what: "host call",
                value: u64::from(id),
                len: draft.calls.len() as u32,
            },
        ));
    };
    let position = unit.position(span);
    if call.id != id
        || call.origin != origin
        || call.span != span
        || position
            != Some(Position {
                line: call.line,
                column: call.column,
            })
    {
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::CallOwnerMismatch { call: id },
        ));
    }
    // Follow the seal's call-record order, which drives import projection.
    if *next != ordinal {
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::CallOwnerMismatch { call: id },
        ));
    }
    *next += 1;
    Ok(())
}

fn mark_block_calls(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    block: &BlockPlan,
    next: &mut usize,
) -> Result<(), PlanError> {
    for stmt in &block.stmts {
        match stmt {
            PlanStmt::Local {
                value:
                    ExprPlan::PackTable {
                        span, call, args, ..
                    },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *call,
                    HostOrigin::Compiler(pack::operation(args)),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value: ExprPlan::NumericList { alloc, span, items },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *alloc,
                    HostOrigin::Compiler(CompilerOp::NewTable),
                    *span,
                )?;
                for item in items {
                    mark_call(
                        unit,
                        draft,
                        next,
                        item.edge,
                        HostOrigin::Compiler(CompilerOp::SetEdge),
                        item.span,
                    )?;
                }
            }
            PlanStmt::Local {
                value: ExprPlan::Table { alloc, span },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *alloc,
                    HostOrigin::Compiler(CompilerOp::NewTable),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value:
                    ExprPlan::AllocUserdataLocal {
                        alloc,
                        span,
                        finalizable,
                        ..
                    },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *alloc,
                    HostOrigin::Compiler(if *finalizable {
                        CompilerOp::AllocFinalizableUserdataLocal
                    } else {
                        CompilerOp::AllocUserdataLocal
                    }),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value:
                    ExprPlan::Unpack {
                        span,
                        result: unpack::ResultPlan::Number { call, .. },
                        ..
                    },
                ..
            }
            | PlanStmt::Local {
                value: ExprPlan::ReadNumber { call, span, .. },
                ..
            }
            | PlanStmt::SetLocal {
                value: ExprPlan::ReadNumber { call, span, .. },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *call,
                    HostOrigin::Compiler(CompilerOp::ReadNumber),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value: ExprPlan::ReadNamedNumber { span, call, .. },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *call,
                    HostOrigin::Compiler(CompilerOp::ReadNamedNumber),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value: ExprPlan::ConcatStrings { span, call, .. },
                ..
            } => {
                mark_call(
                    unit,
                    draft,
                    next,
                    *call,
                    HostOrigin::Compiler(CompilerOp::ConcatStrings),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value: ExprPlan::TableLength { span, call, .. },
                ..
            }
            | PlanStmt::SetLocal {
                value: ExprPlan::TableLength { span, call, .. },
                ..
            } => mark_call(unit, draft, next, *call, HostOrigin::TableLength, *span)?,
            PlanStmt::Local {
                value: ExprPlan::Call { site, span },
                ..
            } => {
                mark_source_call(
                    unit,
                    draft,
                    next,
                    *site,
                    *span,
                    SiteOrigin::LocalInitializer,
                )?;
            }
            PlanStmt::Local {
                binding,
                value:
                    ExprPlan::NextIsEmpty {
                        span,
                        call_span,
                        site,
                        ..
                    },
                ..
            } => {
                if !next_snapshot(unit).is_some_and(|snapshot| {
                    snapshot.initializer == *span && snapshot.binding == *binding
                }) {
                    return Err(error(
                        unit,
                        Phase::Validate,
                        *span,
                        PlanErrorKind::LocalDeclarationMismatch { binding: *binding },
                    ));
                }
                mark_source_call(
                    unit,
                    draft,
                    next,
                    *site,
                    *call_span,
                    SiteOrigin::LocalNilComparison,
                )?;
            }
            // A scalar initializer installs a guest value with no host call, so
            // it marks nothing and consumes no call ordinal. An addition is
            // native Core IR too: its operands are constants or slot reads and
            // it emits no host call either. The seal requires the marked
            // records to appear in plan order; a scalar statement simply sits
            // between the calls it does mark.
            PlanStmt::Local {
                value:
                    ExprPlan::Number { .. }
                    | ExprPlan::String { .. }
                    | ExprPlan::Bool { .. }
                    | ExprPlan::Nil { .. }
                    | ExprPlan::BinaryAdd { .. }
                    | ExprPlan::BinarySub { .. }
                    | ExprPlan::Product { .. },
                ..
            } => {}
            PlanStmt::Assign {
                target,
                value,
                edge,
                ..
            } => {
                if let ExprPlan::Table { alloc, span } = value {
                    mark_call(
                        unit,
                        draft,
                        next,
                        *alloc,
                        HostOrigin::Compiler(CompilerOp::NewTable),
                        *span,
                    )?;
                }
                if let TargetPlan::Field { table, .. } = target
                    && let ExprPlan::RootedWeakLookup {
                        call, call_span, ..
                    } = table.as_ref()
                {
                    mark_call(
                        unit,
                        draft,
                        next,
                        *call,
                        HostOrigin::RootedWeakLookupRead,
                        *call_span,
                    )?;
                }
                mark_call(
                    unit,
                    draft,
                    next,
                    *edge,
                    HostOrigin::Compiler(if matches!(value, ExprPlan::UserdataLocal { .. }) {
                        CompilerOp::SetNumberUserdata
                    } else {
                        CompilerOp::SetEdge
                    }),
                    target.span(),
                )?;
            }
            // A local rebinding emits a slot store, not a host call, so it
            // marks nothing and consumes no call ordinal.
            PlanStmt::SetLocal { .. } => {}
            PlanStmt::Call {
                call: ExprPlan::Call { site, span },
                ..
            } => {
                mark_source_call(unit, draft, next, *site, *span, SiteOrigin::CallStatement)?;
            }
            PlanStmt::Return {
                value,
                finish,
                span: return_span,
            } => {
                match value {
                    ExprPlan::ParenthesizedCollect { span, call } => {
                        let ExprPlan::Call {
                            span: call_span,
                            site,
                        } = **call
                        else {
                            return Err(error(
                                unit,
                                Phase::Validate,
                                *span,
                                PlanErrorKind::ShapeMismatch {
                                    ast_shape: "parenthesized terminal collection".into(),
                                    plan_shape: format!("{:?}", call.kind()),
                                },
                            ));
                        };
                        let planned = &draft.sites[site as usize]; // Checked by validate_site_references.
                        if terminal_collect(unit, call_span, planned.callee_span, &planned.args)
                            != Some(TerminalCollect::Parenthesized(*span))
                        {
                            return Err(error(
                                unit,
                                Phase::Validate,
                                *span,
                                PlanErrorKind::MissingSiteReference { site },
                            ));
                        }
                        mark_source_call(
                            unit,
                            draft,
                            next,
                            site,
                            call_span,
                            SiteOrigin::ParenthesizedCollectReturn,
                        )?;
                    }
                    ExprPlan::StringLength { span, call, .. } => {
                        mark_call(unit, draft, next, *call, HostOrigin::StringLength, *span)?;
                    }
                    ExprPlan::TableLength { span, call, .. } => {
                        mark_call(unit, draft, next, *call, HostOrigin::TableLength, *span)?;
                    }
                    ExprPlan::ConcatStrings { span, call, .. } => {
                        mark_call(
                            unit,
                            draft,
                            next,
                            *call,
                            HostOrigin::Compiler(CompilerOp::ConcatStrings),
                            *span,
                        )?;
                    }
                    // A terminal decimal token reads nothing from the host:
                    // the constant is native Core IR and the `ReturnScalar`
                    // call below is the only call this statement marks.
                    // Re-derive the token from the AST so a forged payload or a
                    // numeric suffix kind cannot ride the shape ledger's
                    // coalesced number bits.
                    ExprPlan::Number { span, value } => {
                        prove_terminal_decimal_return(unit, *return_span, *span, *value)?;
                    }
                    ExprPlan::WeakValueEntryCheck(plan) => {
                        mark_call(
                            unit,
                            draft,
                            next,
                            plan.weak.call,
                            HostOrigin::WeakValueEntryRead,
                            plan.weak.call_span,
                        )?;
                        mark_call(
                            unit,
                            draft,
                            next,
                            plan.strong.call,
                            HostOrigin::WeakValueEntryRead,
                            plan.strong.call_span,
                        )?;
                    }
                    // A scalar local is returned through `ReturnScalar` alone:
                    // the value already lives in its slot, so there is no
                    // source call to mark, only the compiler call below. The
                    // class is re-derived from the declared binding because
                    // `ReturnScalar` also answers a string, boolean or null,
                    // and the operand's schema is `Unknown`.
                    ExprPlan::Local { binding, .. } => {
                        if !return_local_admitted(unit, &draft.bindings, *binding, value.span()) {
                            let class = match draft.bindings.get(*binding) {
                                Some(local) => format!("{:?}", local.kind),
                                None => format!("out-of-range binding {binding}"),
                            };
                            return Err(error(
                                unit,
                                Phase::Validate,
                                value.span(),
                                PlanErrorKind::ShapeMismatch {
                                    ast_shape: "number local or call return value".into(),
                                    plan_shape: class,
                                },
                            ));
                        }
                    }
                    _ => {
                        let (site, span, origin) = match value {
                            ExprPlan::Call { span, site } => {
                                (*site, *span, SiteOrigin::ReturnValue)
                            }
                            ExprPlan::NextIsEmpty {
                                call_span, site, ..
                            } => (*site, *call_span, SiteOrigin::ReturnNilComparison),
                            _ => {
                                return Err(error(
                                    unit,
                                    Phase::Validate,
                                    value.span(),
                                    PlanErrorKind::ShapeMismatch {
                                        ast_shape: "host-bearing return".into(),
                                        plan_shape: format!("{:?}", value.kind()),
                                    },
                                ));
                            }
                        };
                        mark_source_call(unit, draft, next, site, span, origin)?;
                    }
                }
                mark_call(
                    unit,
                    draft,
                    next,
                    *finish,
                    HostOrigin::Compiler(CompilerOp::ReturnScalar),
                    *return_span,
                )?;
            }
            PlanStmt::Do { block, .. } => mark_block_calls(unit, draft, block, next)?,
            PlanStmt::If {
                cond,
                body,
                else_body,
                ..
            } => {
                match cond {
                    ExprPlan::NextIsEmpty {
                        call_span, site, ..
                    } => mark_source_call(
                        unit,
                        draft,
                        next,
                        *site,
                        *call_span,
                        SiteOrigin::IfCondition,
                    )?,
                    ExprPlan::NumericLt { .. } => {}
                    _ => {
                        return Err(error(
                            unit,
                            Phase::Validate,
                            cond.span(),
                            PlanErrorKind::ShapeMismatch {
                                ast_shape: IF_CONDITION_SHAPE.into(),
                                plan_shape: format!("{:?}", cond.kind()),
                            },
                        ));
                    }
                }
                for arm in if_blocks(body, else_body) {
                    mark_block_calls(unit, draft, arm, next)?;
                }
            }
            PlanStmt::While { body, .. } => mark_block_calls(unit, draft, body, next)?,
            PlanStmt::NumericFor {
                limit,
                body,
                ipairs,
                ..
            } => {
                if let Some(ipairs) = ipairs {
                    mark_call(
                        unit,
                        draft,
                        next,
                        ipairs.read_call,
                        HostOrigin::Compiler(CompilerOp::ReadNumber),
                        ipairs.iterator_span,
                    )?;
                }
                if let ExprPlan::Call { span, site } = limit {
                    mark_source_call(unit, draft, next, *site, *span, SiteOrigin::ForLimit)?;
                }
                // Visit the body once, independently of the runtime trip count.
                mark_block_calls(unit, draft, body, next)?;
            }
            PlanStmt::PairsSum { traversal, .. } => {
                for &call in &traversal.calls {
                    mark_call(
                        unit,
                        draft,
                        next,
                        call,
                        HostOrigin::Compiler(CompilerOp::ReadNumber),
                        traversal.source.iterator_span,
                    )?;
                }
            }
            PlanStmt::Local {
                value:
                    ExprPlan::Unpack {
                        span,
                        result: unpack::ResultPlan::Text { call, .. },
                        ..
                    },
                ..
            } => {
                // The packed-slot read has its own ownership certificate:
                // the compiler op, not the ordinary `rawget` source site.
                mark_call(
                    unit,
                    draft,
                    next,
                    *call,
                    HostOrigin::Compiler(CompilerOp::ReadPackedText),
                    *span,
                )?;
            }
            PlanStmt::Local {
                value:
                    ExprPlan::Unpack {
                        result: unpack::ResultPlan::Nil,
                        ..
                    },
                ..
            }
            | PlanStmt::Skipped { .. }
            | PlanStmt::Break { .. } => {}
            PlanStmt::UnpackLocals {
                expr_span,
                positions,
                ..
            } => {
                for &(_, result) in positions.as_slice() {
                    if let unpack::ResultPlan::Number { call, .. } = result {
                        mark_call(
                            unit,
                            draft,
                            next,
                            call,
                            HostOrigin::Compiler(CompilerOp::ReadNumber),
                            *expr_span,
                        )?;
                    }
                }
            }
            _ => {
                return Err(error(
                    unit,
                    Phase::Validate,
                    stmt.span(),
                    PlanErrorKind::ShapeMismatch {
                        ast_shape: "host-bearing statement".into(),
                        plan_shape: format!("{:?}", stmt.kind()),
                    },
                ));
            }
        }
    }
    Ok(())
}

/// The terminal decimal return is the one plan position that carries a bare
/// number token to `ReturnScalar`. Re-read the AST token there: it must cover
/// the planned value's span, be an unsuffixed decimal `Integer` or `Float`
/// kind, be finite, and convert to the same binary64. `NodeKind::ExprNumber`
/// already compares bits, but it does not distinguish `Integer` from a
/// suffixed kind that happens to scan as a number, and a forged draft can hold
/// another payload at the same span, so neither the shape ledger nor the
/// planner's admission proves this position.
fn prove_terminal_decimal_return(
    unit: &Unit<'_>,
    return_span: ast::Span,
    value_span: ast::Span,
    value: f64,
) -> Result<(), PlanError> {
    let refused = |plan_shape: String| {
        error(
            unit,
            Phase::Validate,
            value_span,
            PlanErrorKind::ShapeMismatch {
                ast_shape: "finite decimal number literal return value".into(),
                plan_shape,
            },
        )
    };
    let Some(ast::Expr::Number { span, raw, kind }) = terminal_return_token(unit, return_span)
    else {
        return Err(refused("the return position is not a number token".into()));
    };
    if *span != value_span {
        return Err(refused(format!(
            "token span {:?} does not cover the planned value {:?}",
            *span, value_span
        )));
    }
    if !matches!(kind, ast::NumberKind::Integer | ast::NumberKind::Float) {
        return Err(refused(format!("{kind:?} numeric token")));
    }
    let Ok(token) = raw.parse::<f64>() else {
        return Err(refused(format!("unparseable {kind:?} token")));
    };
    if !token.is_finite() {
        return Err(refused(format!("non-finite token {:?}", raw)));
    }
    if token.to_bits() != value.to_bits() {
        return Err(refused(format!(
            "planned payload {value:?} bits {:#x}",
            value.to_bits()
        )));
    }
    Ok(())
}

/// The single value of the top-level return statement at `return_span`. Strict
/// planning refuses every nested return, so the chunk's own statement list is
/// the only place this can appear.
fn terminal_return_token<'a>(unit: &'a Unit<'_>, return_span: ast::Span) -> Option<&'a ast::Expr> {
    unit.chunk().body.stmts.iter().find_map(|stmt| match stmt {
        ast::Stmt::Return { span, values } if *span == return_span => match values.exprs.as_slice()
        {
            [value] => Some(value),
            _ => None,
        },
        _ => None,
    })
}

/// Only the first step of a fresh, empty Strict chunk is qualified, and only
/// for a proven decimal amount in `1..=2147483647` or that amount's decimal
/// string. The single statement excludes earlier GC work, roots, and any
/// lexical `_ENV` declaration. Check the builtin binding even though the
/// shape leaves no place for a shadowing declaration.
fn terminal_large_step(unit: &Unit<'_>, call_span: ast::Span) -> bool {
    let [ast::Stmt::Return { values, .. }] = unit.chunk().body.stmts.as_slice() else {
        return false;
    };
    let [ast::Expr::SuffixChain { span, base, steps }] = values.exprs.as_slice() else {
        return false;
    };
    let ast::Expr::Name { span: callee, name } = base.as_ref() else {
        return false;
    };
    let [
        ast::Suffix::Call {
            args: ast::Args::List(args),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return false;
    };
    let [ast::Expr::String { bytes, .. }, data] = args.exprs.as_slice() else {
        return false;
    };
    // Other numeric strings may convert to the same amount. Only the canonical
    // decimal spelling joins the integer token at this terminal site.
    let qualified_amount = match data {
        ast::Expr::Number {
            raw,
            kind: ast::NumberKind::Integer,
            ..
        } => proven_terminal_step_amount(raw),
        ast::Expr::String { bytes, .. } => {
            std::str::from_utf8(bytes).is_ok_and(proven_terminal_step_amount)
        }
        _ => false,
    };
    bytes == b"step"
        && qualified_amount
        && *span == call_span
        && name.is("collectgarbage")
        && unit
            .use_at(*callee)
            .is_some_and(|use_site| use_site.binding.is_none())
}

/// Canonical decimal digits of an integer in `1..=2147483647`. Leading zeros,
/// signs, and other numeric spellings are not this proof.
fn proven_terminal_step_amount(raw: &str) -> bool {
    if raw.is_empty()
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return false;
    }
    let Ok(amount) = raw.parse::<i64>() else {
        return false;
    };
    (1..=i64::from(i32::MAX)).contains(&amount)
}

/// Scheduler setters share an emission carrier with setmetatable and other
/// GC options. Returning the carrier is allowed only for this exact root
/// chunk shape, not for other uses of the operation or import.
fn pacing_setter_admits_origin(unit: &Unit<'_>, site: &SitePlan, origin: SiteOrigin) -> bool {
    let op = site.decision.op();
    if origin != SiteOrigin::ReturnValue || op != BuiltinOp::SetMetatable {
        return false;
    }
    let Some((ast::Stmt::Return { values, .. }, prefix)) = unit.chunk().body.stmts.split_last()
    else {
        return false;
    };
    let [call] = values.exprs.as_slice() else {
        return false;
    };
    let Some((callee, mode, data)) = decimal_pacing_setter(unit, call) else {
        return false;
    };
    if call.span() != site.span
        || callee != site.callee_span
        || literal_mode(&site.args).map(str::as_bytes) != Some(mode)
        || !matches!(site.args.as_slice(), [_, ExprPlan::Number { value, .. }]
            if value.to_bits() == f64::from(data).to_bits())
    {
        return false;
    }
    match prefix {
        [] => true,
        [ast::Stmt::Call { call, .. }] => {
            decimal_pacing_setter(unit, call).is_some_and(|(_, prefix_mode, _)| prefix_mode == mode)
        }
        _ => false,
    }
}

fn decimal_pacing_setter<'a>(
    unit: &Unit<'_>,
    expr: &'a ast::Expr,
) -> Option<(ast::Span, &'a [u8], i32)> {
    let ast::Expr::SuffixChain { base, steps, .. } = expr else {
        return None;
    };
    let ast::Expr::Name { span, name } = base.as_ref() else {
        return None;
    };
    if !name.is("collectgarbage")
        || !unit
            .use_at(*span)
            .is_some_and(|site| site.binding.is_none())
    {
        return None;
    }
    let [
        ast::Suffix::Call {
            args: ast::Args::List(list),
            nav: false,
            ..
        },
    ] = steps.as_slice()
    else {
        return None;
    };
    let [
        ast::Expr::String { bytes, .. },
        ast::Expr::Number {
            raw,
            kind: ast::NumberKind::Integer,
            ..
        },
    ] = list.exprs.as_slice()
    else {
        return None;
    };
    if !matches!(bytes.as_slice(), b"setpause" | b"setstepmul")
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return None;
    }
    Some((*span, bytes, raw.parse().ok()?))
}

fn mark_source_call(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    next: &mut usize,
    id: SiteId,
    span: ast::Span,
    origin: SiteOrigin,
) -> Result<(), PlanError> {
    let site = &draft.sites[id as usize]; // checked by validate_site_references
    let op = site.decision.op();
    let admitted = op.admits_origin(origin)
        || op == BuiltinOp::CollectGarbageCollect
            && match origin {
                // The table roots have also been checked against visibility.
                SiteOrigin::ReturnValue => {
                    site.roots.is_empty()
                        && terminal_collect(unit, span, site.callee_span, &site.args)
                            == Some(TerminalCollect::Bare)
                }
                SiteOrigin::ParenthesizedCollectReturn => {
                    terminal_collect(unit, span, site.callee_span, &site.args)
                        .is_some_and(|form| form.origin() == origin)
                }
                _ => false,
            }
        || origin == SiteOrigin::ReturnValue
            && op == BuiltinOp::CollectGarbageStep
            && terminal_large_step(unit, span)
        || pacing_setter_admits_origin(unit, site, origin);
    if site.origin != origin || site.span != span || !admitted {
        return Err(error(
            unit,
            Phase::Validate,
            span,
            PlanErrorKind::MissingSiteReference { site: id },
        ));
    }
    mark_call(unit, draft, next, site.call, HostOrigin::Source(id), span)
}

fn project_imports(
    calls: &[HostCallPlan],
    positions: &Positions,
) -> Result<Vec<PlannedImport>, PlanError> {
    let mut imports: Vec<PlannedImport> = Vec::new();
    for call in calls {
        let import = PlannedImport {
            name: call.target.name.clone(),
            arity: u8::try_from(call.target.schema.params.len()).unwrap_or(u8::MAX),
            return_type: call.target.schema.return_type.clone(),
            schema: call.target.schema.clone(),
        };
        if let Some(existing) = imports.iter().find(|existing| existing.name == import.name) {
            if existing.schema != import.schema {
                return Err(error_from_lines(
                    positions,
                    call.span,
                    Phase::Validate,
                    PlanErrorKind::DuplicateImportIdentity { name: import.name },
                ));
            }
            continue;
        }
        imports.push(import);
    }
    Ok(imports)
}

/// Count the entries that are real AST or plan nodes. `BlockEnd` entries exist
/// only in the shape vectors; charging them would drift `ast_nodes` and
/// `plan_nodes` away from the planner's one-per-node counters, which are what
/// the recount compares against.
fn counted_nodes(shape: &[(NodeKind, ast::Span)]) -> usize {
    shape
        .iter()
        .filter(|(kind, _)| !kind.is_block_end())
        .count()
}

fn count_budget(
    unit: &Unit<'_>,
    draft: &PlanDraft<'_>,
    ast_nodes: usize,
    plan_nodes: usize,
) -> Budget {
    let mut budget = Budget {
        source_bytes: unit.source_len(),
        ast_nodes: u32::try_from(ast_nodes).unwrap_or(u32::MAX),
        plan_nodes: u32::try_from(plan_nodes).unwrap_or(u32::MAX),
        bindings: u32::try_from(draft.bindings.len()).unwrap_or(u32::MAX),
        // Reads have source spans and one exact compiler call record each,
        // but do not have a named builtin callee in `sites`.
        call_sites: u32::try_from(
            draft.sites.len()
                + draft
                    .calls
                    .iter()
                    .filter(|call| {
                        matches!(
                            call.origin,
                            HostOrigin::Compiler(
                                CompilerOp::ReadNumber
                                    | CompilerOp::ReadNamedNumber
                                    | CompilerOp::ReadPackedText
                                    | CompilerOp::PackTable
                                    | CompilerOp::PackTableText
                            ) | HostOrigin::WeakValueEntryRead
                                | HostOrigin::RootedWeakLookupRead
                        )
                    })
                    .count(),
        )
        .unwrap_or(u32::MAX),
        host_calls: u32::try_from(draft.calls.len()).unwrap_or(u32::MAX),
        ..Budget::default()
    };
    budget.blocks = count_blocks(&draft.chunk);
    budget.instructions = count_instructions(&draft.chunk, &draft.sites);
    let has_count_result = draft.chunk.stmts.iter().any(|stmt| {
        matches!(stmt, PlanStmt::Return { value, .. } if is_count_return(value, &draft.sites))
    });
    budget.locals = budget
        .bindings
        .saturating_add(
            draft
                .chunk
                .stmts
                .iter()
                .map(|stmt| match stmt {
                    PlanStmt::UnpackLocals { positions, .. } => positions.as_slice().len() as u32,
                    _ => 0,
                })
                .sum::<u32>(),
        )
        .saturating_add(u32::from(draft.chunk.stmts.iter().any(|stmt| {
            matches!(
                stmt,
                PlanStmt::Local {
                    value: ExprPlan::PackTable { .. },
                    ..
                }
            )
        })))
        .saturating_add(u32::from(has_ignored_slot(&draft.chunk)))
        .saturating_add(u32::from(has_count_result))
        .saturating_add(u32::from(
            draft
                .chunk
                .stmts
                .iter()
                .any(|stmt| matches!(stmt, PlanStmt::NumericFor { .. })),
        ))
        .saturating_add(u32::from(draft.chunk.stmts.iter().any(|stmt| {
            matches!(
                stmt,
                PlanStmt::NumericFor {
                    limit: ExprPlan::Call { .. },
                    ..
                }
            )
        })));
    budget
}

fn count_blocks(block: &BlockPlan) -> u32 {
    block
        .stmts
        .iter()
        .map(|stmt| match stmt {
            PlanStmt::Local {
                value: ExprPlan::NumericList { .. },
                ..
            } => 1,
            PlanStmt::Do { block, .. } => 1 + count_blocks(block),
            PlanStmt::If {
                body, else_body, ..
            } => if_blocks(body, else_body)
                .map(|arm| 1 + count_blocks(arm))
                .sum(),
            PlanStmt::While { body, .. } | PlanStmt::NumericFor { body, .. } => {
                1 + count_blocks(body)
            }
            PlanStmt::PairsSum { .. } => 1,
            PlanStmt::Return {
                value: ExprPlan::WeakValueEntryCheck(_),
                ..
            } => 1,
            _ => 0,
        })
        .sum()
}

pub(super) fn is_count_return(value: &ExprPlan, sites: &[SitePlan]) -> bool {
    matches!(value, ExprPlan::Call { site, .. }
        if sites.get(*site as usize).is_some_and(|site| site.decision.op() == BuiltinOp::CollectGarbageCount))
}

fn count_instructions(block: &BlockPlan, sites: &[SitePlan]) -> u32 {
    block
        .stmts
        .iter()
        .map(|stmt| match stmt {
            PlanStmt::Local {
                value: ExprPlan::PackTable { args, .. },
                ..
            } => 1 + pack::extra_instructions(args.len()),
            PlanStmt::UnpackLocals { positions, .. } => 2 * positions.as_slice().len() as u32,
            PlanStmt::Local {
                value: ExprPlan::NumericList { items, .. },
                ..
            } => 2_u32.saturating_add(u32::try_from(items.len()).unwrap_or(u32::MAX)),
            PlanStmt::Local { .. }
            | PlanStmt::Assign { .. }
            | PlanStmt::SetLocal { .. }
            | PlanStmt::Call { .. }
            | PlanStmt::Break { .. } => 1,
            PlanStmt::Return { value, .. } => 1 + u32::from(is_count_return(value, sites)),
            PlanStmt::Do { block, .. } => count_instructions(block, sites),
            PlanStmt::If {
                body, else_body, ..
            } => {
                1 + if_blocks(body, else_body)
                    .map(|arm| count_instructions(arm, sites))
                    .sum::<u32>()
            }
            PlanStmt::While { body, .. } => 1 + count_instructions(body, sites),
            PlanStmt::NumericFor {
                limit,
                body,
                ipairs,
                ..
            } => {
                NUMERIC_FOR_INSTRUCTIONS
                    + u32::from(matches!(limit, ExprPlan::Call { .. }))
                    + u32::from(ipairs.is_some())
                    + count_instructions(body, sites)
            }
            PlanStmt::PairsSum { traversal, .. } => traversal.calls.len() as u32,
            PlanStmt::Skipped { .. } => 0,
        })
        .sum()
}

fn has_ignored_slot(block: &BlockPlan) -> bool {
    block.stmts.iter().any(|stmt| match stmt {
        PlanStmt::Assign { .. } | PlanStmt::Call { .. } => true,
        PlanStmt::Do { block, .. } => has_ignored_slot(block),
        PlanStmt::If {
            body, else_body, ..
        } => if_blocks(body, else_body).any(has_ignored_slot),
        PlanStmt::While { body, .. } | PlanStmt::NumericFor { body, .. } => has_ignored_slot(body),
        _ => false,
    })
}

fn check_caps(unit: &Unit<'_>, draft: &PlanDraft<'_>) -> Result<(), PlanError> {
    let caps = draft.caps;
    for (cap, used, limit) in [
        ("source_bytes", draft.budget.source_bytes, caps.source_bytes),
        ("bindings", draft.budget.bindings, caps.bindings),
        ("call_sites", draft.budget.call_sites, caps.call_sites),
        (
            "host_calls",
            draft.budget.host_calls,
            caps.host_calls_absolute,
        ),
        ("ast_nodes", draft.budget.ast_nodes, caps.ast_nodes),
        ("plan_nodes", draft.budget.plan_nodes, caps.plan_nodes),
        ("instructions", draft.budget.instructions, caps.instructions),
        ("locals", draft.budget.locals, caps.locals),
        ("blocks", draft.budget.blocks, caps.blocks),
    ] {
        if used > limit {
            return Err(cap_error(unit, cap, used, limit, draft.chunk.span));
        }
    }
    // The absolute host-call cap is redundant for every profile that reaches
    // planning: the reachable total is bounded by owned statements and sites.
    let reachable = caps.host_call_reachable_max();
    if draft.budget.host_calls > reachable {
        return Err(cap_error(
            unit,
            "host_calls_reachable",
            draft.budget.host_calls,
            reachable,
            draft.chunk.span,
        ));
    }
    Ok(())
}

fn validate_imports(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: &PlanDraft<'_>,
) -> Result<(), PlanError> {
    validate_imports_with(unit, catalog, profile, draft, &[])
}

/// Validate import identities, including module-owned exact private catalogs.
/// An override is consulted before the profile, so a private operation never
/// needs a profile `CompilerOp` entry and old catalog fingerprints stay intact.
fn validate_imports_with(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: &PlanDraft<'_>,
    overrides: &[(&'static str, &HostApiCatalog, HostTargetSpec)],
) -> Result<(), PlanError> {
    let imports = project_imports(&draft.calls, &draft.positions)?;
    for import in &imports {
        if let Some((_, private_catalog, spec)) = overrides
            .iter()
            .find(|(name, ..)| *name == import.name.as_str())
        {
            if spec.name != import.name {
                return Err(error(
                    unit,
                    Phase::Validate,
                    draft.chunk.span,
                    PlanErrorKind::CatalogSchemaMismatch {
                        name: import.name.clone(),
                        expected: spec.name.to_string(),
                        actual: import.name.clone(),
                    },
                ));
            }
            let position = diagnostic_position(unit, draft.chunk.span);
            let target = match_target_spec(
                private_catalog,
                spec,
                spec.name,
                draft.chunk.span,
                position,
                Phase::Validate,
            )?;
            if target.schema != import.schema {
                return Err(error(
                    unit,
                    Phase::Validate,
                    draft.chunk.span,
                    PlanErrorKind::CatalogSchemaMismatch {
                        name: import.name.clone(),
                        expected: format!("{:?}", import.schema),
                        actual: format!("{:?}", target.schema),
                    },
                ));
            }
            continue;
        }
        let Some(spec) = profile.target_spec(&import.name) else {
            return Err(error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::MissingCatalogEntry {
                    name: import.name.clone(),
                },
            ));
        };
        if spec.name != import.name {
            return Err(error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::CatalogSchemaMismatch {
                    name: import.name.clone(),
                    expected: spec.name.to_string(),
                    actual: import.name.clone(),
                },
            ));
        }
        let private = match import.name.as_str() {
            super::host_owner::READ_NAMED_NUMBER => Some(super::host_owner::named_number_catalog()),
            super::host_owner::PACK_TABLE => Some(super::host_owner::pack_table_catalog()),
            super::host_owner::PACK_TABLE_TEXT => {
                Some(super::host_owner::pack_table_text_catalog())
            }
            super::host_owner::CONCAT_STRINGS => Some(super::host_owner::string_catalog()),
            super::host_owner::NEW_TABLE_AT_SAFEPOINT => {
                Some(super::host_owner::allocation_safepoint_catalog())
            }
            super::host_owner::GC_OPTION | super::host_owner::GC_OPTION_ABSENT => {
                Some(super::host_owner::scheduler_option_catalog())
            }
            super::host_owner::GC_STEP | super::host_owner::GC_STEP_ABSENT => {
                Some(super::host_owner::scheduler_step_catalog())
            }
            super::host_owner::FINALIZER_READ => Some(super::host_owner::finalizer_read_catalog()),
            super::host_owner::FINALIZER_FRESH_ALLOC
            | super::host_owner::FINALIZER_FRESH_CLEAR
            | super::host_owner::FINALIZER_FRESH_SELECT => {
                Some(super::host_owner::finalizer_fresh_catalog())
            }
            _ => None,
        }
        .transpose()
        .map_err(|_| {
            error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::MissingCatalogEntry {
                    name: import.name.clone(),
                },
            )
        })?;
        let catalog = private.as_deref().unwrap_or(catalog);
        let named = catalog.functions_named(&import.name);
        let function = match named.as_slice() {
            [] => {
                return Err(error(
                    unit,
                    Phase::Validate,
                    draft.chunk.span,
                    PlanErrorKind::MissingCatalogEntry {
                        name: import.name.clone(),
                    },
                ));
            }
            [single] => single,
            _ => {
                return Err(error(
                    unit,
                    Phase::Validate,
                    draft.chunk.span,
                    PlanErrorKind::DuplicateCatalogIdentity {
                        name: import.name.clone(),
                    },
                ));
            }
        };
        let actual = HostImportSchema::from_function(catalog, function);
        if actual != import.schema {
            return Err(error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::CatalogSchemaMismatch {
                    name: import.name.clone(),
                    expected: format!("{:?}", import.schema),
                    actual: format!("{actual:?}"),
                },
            ));
        }
    }
    Ok(())
}

/// Consume a draft, re-check every invariant and only then seal it. A failure
/// returns no plan and drops the draft; there is no value to emit.
fn seal_draft(
    unit: &Unit<'_>,
    catalog: &HostApiCatalog,
    profile: &Profile,
    draft: PlanDraft<'_>,
) -> Result<PlannedUnit, PlanError> {
    if !std::ptr::eq(draft.unit, unit) {
        return Err(error(
            unit,
            Phase::Validate,
            unit.chunk().body.span,
            PlanErrorKind::ForeignUnit,
        ));
    }
    if draft.profile_id != profile.id || draft.caps != profile.caps {
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::BudgetMismatch {
                counter: "profile",
                planned: draft.caps.source_bytes,
                actual: profile.caps.source_bytes,
            },
        ));
    }
    #[cfg(test)]
    if draft.target_overrides.len() > 1 {
        let (site, _) = &draft.target_overrides[1];
        return Err(error(
            unit,
            Phase::Validate,
            draft.chunk.span,
            PlanErrorKind::WrongSiteTarget { site: *site },
        ));
    }

    // Check slot definiteness independently, including in forged drafts with
    // statements the source planner would refuse in a while body.
    validate_ignored_slot_declaration(unit, &draft.chunk, Phase::Validate)?;
    let while_trips = prove_bounded_while(unit, &draft.chunk.stmts, Phase::Validate)?;
    validate_numeric_for_structure(&draft, Phase::Validate)?;
    validate_site_references(unit, &draft, &[])?;
    validate_bindings(unit, &draft, BindingCoverage::WholeChunk)?;
    validate_sites_and_calls(unit, catalog, profile, &draft, None)?;
    let numeric_for = number_read::prove(&draft, while_trips, Phase::Validate, true)?;
    validate_rawget_values(
        unit,
        &draft,
        while_trips.or(numeric_for.map(|proof| proof.trips)),
    )?;
    validate_branch_structure(unit, &unit.chunk().body.stmts, BranchPolicy::SealedChunk)?;

    let mut ast_shape = Vec::new();
    ast_block_shape(&unit.chunk().body, &mut ast_shape);
    let mut plan_shape = Vec::new();
    plan_block_shape(&draft.chunk, &draft, &mut plan_shape)?;
    validate_shape(unit, &ast_shape, &plan_shape)?;

    let actual = count_budget(
        unit,
        &draft,
        counted_nodes(&ast_shape),
        counted_nodes(&plan_shape),
    );
    for (counter, planned, recounted) in [
        (
            "source_bytes",
            draft.budget.source_bytes,
            actual.source_bytes,
        ),
        ("ast_nodes", draft.budget.ast_nodes, actual.ast_nodes),
        ("plan_nodes", draft.budget.plan_nodes, actual.plan_nodes),
        ("bindings", draft.budget.bindings, actual.bindings),
        ("call_sites", draft.budget.call_sites, actual.call_sites),
        ("host_calls", draft.budget.host_calls, actual.host_calls),
        (
            "instructions",
            draft.budget.instructions,
            actual.instructions,
        ),
        ("locals", draft.budget.locals, actual.locals),
        ("blocks", draft.budget.blocks, actual.blocks),
    ] {
        if planned != recounted {
            return Err(error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::BudgetMismatch {
                    counter,
                    planned,
                    actual: recounted,
                },
            ));
        }
    }
    check_caps(unit, &draft)?;
    let rooted_read = draft
        .calls
        .iter()
        .find(|call| call.origin == HostOrigin::RootedWeakLookupRead)
        .map(|call| call.span);
    let weak_read = match draft.chunk.stmts.last() {
        Some(PlanStmt::Return {
            value: ExprPlan::WeakValueEntryCheck(plan),
            ..
        }) => Some(plan.weak.call_span),
        _ => None,
    };
    if let Some(span) = rooted_read.or(weak_read) {
        let private_catalog = super::host_owner::pending_table_catalog().map_err(|_| {
            error(
                unit,
                Phase::Validate,
                span,
                PlanErrorKind::MissingCatalogEntry {
                    name: pending_table_argument::PENDING_READ_HOST.to_string(),
                },
            )
        })?;
        let private = [(
            pending_table_argument::PENDING_READ_HOST,
            private_catalog.as_ref(),
            pending_table_argument::read_spec(),
        )];
        validate_imports_with(unit, catalog, profile, &draft, &private)?;
    } else {
        validate_imports(unit, catalog, profile, &draft)?;
    }

    // A proven local bound is lowered to the resolved constant after the
    // shape ledger has matched the source name. The emitter's existing number
    // path then loads that constant, so the comparisons agree with the trip
    // count computed from the same value. Literal bounds are not rewritten.
    let mut draft = draft;
    lower_proven_numeric_for_bounds(unit, &mut draft.chunk);

    Ok(PlannedUnit {
        #[cfg(test)]
        profile_id: draft.profile_id,
        #[cfg(test)]
        caps: draft.caps,
        chunk: draft.chunk,
        #[cfg(test)]
        bindings: draft.bindings,
        sites: draft.sites,
        calls: draft.calls,
        budget: draft.budget,
        positions: draft.positions,
        callable: None,
        _seal: Seal,
    })
}

#[cfg(test)]
#[test]
fn emission_reports_missing_retained_metatable() {
    let catalog = crate::host_owner::catalog().expect("canonical Lua catalog");
    for (source, fresh, missing) in [
        (
            include_str!(
                "../../../tests/fixtures/luajit/strict-userdata/finalizer-metatable-read.lua"
            ),
            false,
            "sealed read requires retained metatable",
        ),
        (
            include_str!(
                "../../../tests/fixtures/luajit/strict-userdata/finalizer-settled-fresh-handoff.lua"
            ),
            true,
            "sealed fresh requires retained metatable",
        ),
    ] {
        let mut plan = seal_source(source, &catalog).expect("original source seals");
        let Some(CallablePlan::UserdataFinalizer(_, _, install)) = &mut plan.callable else {
            panic!("expected a finalizer plan");
        };
        assert!(install.retained_metatable.take().is_some());
        // Isolate the fresh path from the earlier read check.
        if fresh {
            assert!(install.fresh.is_some());
            install.read_metatable = None;
        } else {
            assert!(install.read_metatable.is_some());
        }
        assert_eq!(
            super::emit::emit(&plan).err(),
            Some(super::emit::EmitError::TargetShapeMismatch(missing))
        );
    }
}

// Test-only mutation API. These are the only escapes, they exist only in test
// builds, and none of them can produce a sealed plan: a corrupted draft is
// still a draft that `emit` cannot accept.
#[cfg(test)]
impl PlannedUnit {
    fn into_draft<'u>(self, unit: &'u Unit<'u>) -> PlanDraft<'u> {
        PlanDraft {
            profile_id: self.profile_id,
            caps: self.caps,
            chunk: self.chunk,
            bindings: self.bindings,
            sites: self.sites,
            calls: self.calls,
            budget: self.budget,
            positions: self.positions,
            unit,
            target_overrides: Vec::new(),
        }
    }

    /// The single authorized mutation: consume one valid plan, replace exactly
    /// one site target and re-run every validation invariant. A target whose
    /// operand or result schema differs from the site's planned decision is
    /// refused, so the replacement cannot drift the call ABI.
    pub fn replace_site_target(
        self,
        unit: &Unit<'_>,
        catalog: &HostApiCatalog,
        profile: &Profile,
        site: SiteId,
        target: HostTarget,
    ) -> Result<PlannedUnit, PlanError> {
        let mut draft = self.into_draft(unit);
        if site as usize >= draft.sites.len() {
            return Err(error(
                unit,
                Phase::Validate,
                draft.chunk.span,
                PlanErrorKind::OutOfRangeReference {
                    what: "site",
                    value: u64::from(site),
                    len: u32::try_from(draft.sites.len()).unwrap_or(u32::MAX),
                },
            ));
        }
        let planned = &draft.sites[site as usize];
        let call = &mut draft.calls[planned.call as usize];
        if !call.target.same_schema_shape(&target) {
            return Err(error(
                unit,
                Phase::Validate,
                planned.span,
                PlanErrorKind::WrongSiteTarget { site },
            ));
        }
        call.target = target.clone();
        draft.target_overrides.push((site, target));
        seal_draft(unit, catalog, profile, draft)
    }
}

/// Retarget only the length operand to a different, real resolver use at the
/// same span. The new unit must otherwise agree with the original draft.
#[cfg(test)]
pub(super) fn retarget_string_length_draft<'u>(
    draft: TestDraft<'u>,
    unit: &'u Unit<'u>,
) -> TestDraft<'u> {
    let TestDraft(mut draft) = draft;
    let Some(PlanStmt::Return {
        value: ExprPlan::StringLength { operand, .. },
        ..
    }) = draft.chunk.stmts.last_mut()
    else {
        panic!("fixture terminal string length");
    };
    let ExprPlan::Local { binding, span, .. } = operand.as_mut() else {
        panic!("fixture string-length local operand");
    };
    *binding = unit.use_at(*span).and_then(|site| site.binding).unwrap();
    draft.unit = unit;
    TestDraft(draft)
}

/// Retarget only the numeric key of the fixture's single indexed `nil` write,
/// keeping every span, node kind and budget counter. The changed source spells
/// the key at the same width, so the AST-shape ledger still reconciles and only
/// the re-derived border proof can refuse the draft.
#[cfg(test)]
pub(super) fn retarget_table_length_delete_draft<'u>(
    draft: TestDraft<'u>,
    unit: &'u Unit<'u>,
    key: f64,
) -> TestDraft<'u> {
    let TestDraft(mut draft) = draft;
    let target = draft
        .chunk
        .stmts
        .iter_mut()
        .find_map(|stmt| match stmt {
            PlanStmt::Assign {
                target: TargetPlan::Index { key, .. },
                ..
            } => Some(key),
            _ => None,
        })
        .expect("fixture indexed assignment");
    let ExprPlan::Number { value, .. } = target.as_mut() else {
        panic!("fixture literal delete key");
    };
    *value = key;
    draft.unit = unit;
    TestDraft(draft)
}

/// Point a terminal decimal draft at another unit whose source spells the
/// token at the same statement and value spans with a different numeric kind.
/// Node kinds, spans, calls and every budget counter stay as planned; only the
/// source token's suffix spelled at those bytes changes.
#[cfg(test)]
pub(super) fn retarget_terminal_decimal_draft<'u>(
    draft: TestDraft<'u>,
    unit: &'u Unit<'u>,
) -> TestDraft<'u> {
    let TestDraft(mut draft) = draft;
    draft.unit = unit;
    TestDraft(draft)
}

/// Keep a valid count initializer draft intact but check its ledger against
/// a source unit with a different literal mode at the same span.
#[cfg(test)]
pub(super) fn retarget_count_initializer_draft<'u>(
    draft: TestDraft<'u>,
    unit: &'u Unit<'u>,
) -> TestDraft<'u> {
    let TestDraft(mut draft) = draft;
    draft.unit = unit;
    TestDraft(draft)
}

/// Test-only draft corruption controls for the negative matrix. A corrupted
/// draft is not a plan and cannot be emitted; the caller can only feed it back
/// to [`validate_plan`] and observe the deterministic refusal.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftCorruption {
    DeleteSite(SiteId),
    DuplicateSite(SiteId),
    UnreferencedSite,
    OutOfRangeSiteReference,
    DuplicateSiteReference,
    WrongBinding,
    WrongObjectLookupBindings { owner: BindingId, key: BindingId },
    WrongObjectIndexBinding(BindingId),
    // Point an object-key write's value at another binding, with every span and
    // node kind left as planned: the same write carrying a value of a different
    // class, which source cannot spell once the value rule refuses it.
    ObjectKeyValueBinding(BindingId),
    WrongLocalSlot,
    ForeignRoot,
    FutureRoot,
    ExpiredRoot,
    OutOfRangeCall,
    // Point a userdata store's receiver at the userdata local its value
    // already names. Every span, binding and node kind stays as planned, so
    // only the receiver's provenance changes: a handle where a table was.
    UserdataWriteReceiver,
    // Move the `if` body's last statement to immediately after the `if`, with
    // every declaration left where it was. Node kinds, spans, call order and
    // every budget counter are unchanged; only the statement's position
    // relative to the branch end moves.
    MoveIfBodyTailAfterIf,
    AddEmptyElse,
    MoveIfDiscardToElse,
    // Move the first discard after the while into its body, leaving the
    // second discard on the fall-through path.
    MoveDiscardIntoWhile,
    // Give one live collection root the userdata class, with its span,
    // visibility and the site's root array left as planned: a handle where a
    // table was. The planner refuses this shape at source time, so only a
    // forged draft reaches the validator's own check.
    VisibleUserdataRoot,
    // Point a return's number-local value at another binding, with every span
    // and node kind left as planned. `Local` is still a name, so the AST-shape
    // ledger and the call order agree; the returned class is the only thing
    // that changed, and `ReturnScalar` would answer it.
    ReturnLocalClass(BindingId),
    NumericLtOperandBinding(BindingId),
    WhileIncrementZero,
    WhileNested,
    NumberReadMovesWriteToAnotherKey,
    NumberReadRebindsTable { fresh_table: bool },
    // Point a declaration's initializer at an earlier local, keeping the
    // literal's span and the node count. The declaration walk reaches the
    // initializer classifier with a shape no planner admission builds, so only
    // the seal's own `Option` arm refuses it.
    AliasInitializer,
    // Replace the terminal decimal return's planned payload with another
    // binary64, given by its bits, at the same token span and node kind. The
    // AST still spells the original token, so the shape ledger's number kind
    // changes with the payload; only the seal's decimal return reproof can
    // name the position.
    TerminalDecimalPayload(u64),
    GcDataString(&'static str),
}

#[cfg(test)]
pub(super) fn corrupt_draft(draft: TestDraft<'_>, corruption: DraftCorruption) -> TestDraft<'_> {
    let TestDraft(mut draft) = draft;
    fn first_call_expr_mut(block: &mut BlockPlan) -> Option<&mut ExprPlan> {
        for stmt in &mut block.stmts {
            match stmt {
                PlanStmt::Call {
                    call: expr @ ExprPlan::Call { .. },
                    ..
                } => return Some(expr),
                PlanStmt::Call { call, .. } => {
                    if let ExprPlan::Call { .. } = call {
                        return Some(call);
                    }
                }
                PlanStmt::Return {
                    value: expr @ ExprPlan::Call { .. },
                    ..
                } => return Some(expr),
                PlanStmt::Do { block, .. } => {
                    if let Some(found) = first_call_expr_mut(block) {
                        return Some(found);
                    }
                }
                PlanStmt::If {
                    body, else_body, ..
                } => {
                    if let Some(found) = std::iter::once(body)
                        .chain(else_body)
                        .find_map(first_call_expr_mut)
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    fn first_local_mut(block: &mut BlockPlan) -> Option<&mut BindingId> {
        for stmt in &mut block.stmts {
            match stmt {
                PlanStmt::Local { binding, .. } => return Some(binding),
                PlanStmt::Do { block, .. } => {
                    if let Some(found) = first_local_mut(block) {
                        return Some(found);
                    }
                }
                PlanStmt::If {
                    body, else_body, ..
                } => {
                    if let Some(found) = std::iter::once(body)
                        .chain(else_body)
                        .find_map(first_local_mut)
                    {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    match corruption {
        DraftCorruption::DeleteSite(site) => {
            if (site as usize) < draft.sites.len() {
                draft.sites.remove(site as usize);
            }
        }
        DraftCorruption::DuplicateSite(site) => {
            if let Some(clone) = draft.sites.get(site as usize).cloned() {
                draft.sites.push(clone);
            }
        }
        DraftCorruption::UnreferencedSite => {
            if let Some(clone) = draft.sites.first().cloned() {
                let id = u32::try_from(draft.sites.len()).unwrap_or(u32::MAX);
                draft.sites.push(SitePlan {
                    id,
                    span: clone.span,
                    callee_span: clone.callee_span,
                    line: clone.line,
                    column: clone.column,
                    origin: clone.origin,
                    call: clone.call,
                    callee: clone.callee,
                    args: clone.args,
                    decision: clone.decision,
                    roots: clone.roots,
                });
            }
        }
        DraftCorruption::OutOfRangeSiteReference => {
            if let Some(expr) = first_call_expr_mut(&mut draft.chunk) {
                *expr = ExprPlan::Call {
                    span: expr.span(),
                    site: 99,
                };
            }
        }
        DraftCorruption::DuplicateSiteReference => {
            let expr = first_call_expr_mut(&mut draft.chunk).expect("fixture call reference");
            let ExprPlan::Call { site, .. } = expr else {
                unreachable!()
            };
            assert_eq!(*site, 0);
            assert_eq!(draft.sites[1].id, 1);
            *site = 1;
        }
        DraftCorruption::WrongBinding => {
            let site = draft
                .sites
                .iter_mut()
                .find(|site| site.decision.op() == BuiltinOp::RawLen)
                .expect("fixture rawlen site");
            let [ExprPlan::Local { binding, .. }] = site.args.as_mut_slice() else {
                panic!("fixture rawlen local")
            };
            assert_eq!(*binding, 0);
            assert_eq!(draft.bindings[1].id, 1);
            *binding = 1;
        }
        DraftCorruption::WrongObjectLookupBindings { owner, key } => {
            let site = draft
                .sites
                .iter_mut()
                .find(|site| site.decision.op() == BuiltinOp::RawGetObject)
                .expect("fixture rawget site");
            let [
                ExprPlan::Local {
                    binding: owner_id, ..
                },
                ExprPlan::Local {
                    binding: key_id, ..
                },
            ] = site.args.as_mut_slice()
            else {
                panic!("fixture rawget locals");
            };
            *owner_id = owner;
            *key_id = key;
        }
        DraftCorruption::WrongObjectIndexBinding(new) => {
            let key = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::Assign {
                        target: TargetPlan::Index { key, .. },
                        ..
                    } => match key.as_mut() {
                        ExprPlan::Local { binding, .. } => Some(binding),
                        _ => None,
                    },
                    _ => None,
                })
                .expect("fixture index key local");
            *key = new;
        }
        DraftCorruption::ObjectKeyValueBinding(new) => {
            let value = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::Assign {
                        target: TargetPlan::Index { key, .. },
                        value,
                        ..
                    } => is_table_local(&draft.bindings, key).then_some(value),
                    _ => None,
                })
                .expect("fixture object-key write");
            let span = value.span();
            *value = ExprPlan::Local {
                span,
                binding: new,
                use_span: span,
            };
        }
        DraftCorruption::WrongLocalSlot => {
            if let Some(binding) = first_local_mut(&mut draft.chunk) {
                *binding = if *binding == 0 { 1 } else { 0 };
            }
        }
        DraftCorruption::ForeignRoot => {
            if let Some(site) = draft.sites.iter_mut().find(|site| {
                matches!(
                    site.decision,
                    SiteDecision::Admit(BuiltinOp::CollectGarbageCollect)
                )
            }) {
                assert!(!site.roots.contains(&999));
                site.roots.push(999);
            }
        }
        DraftCorruption::FutureRoot | DraftCorruption::ExpiredRoot => {
            if let Some(site) = draft.sites.iter_mut().find(|site| {
                matches!(
                    site.decision,
                    SiteDecision::Admit(BuiltinOp::CollectGarbageCollect)
                )
            }) {
                let late = draft
                    .bindings
                    .iter()
                    .rev()
                    .find(|binding| match corruption {
                        DraftCorruption::FutureRoot => binding.visible_from > site.span.start,
                        DraftCorruption::ExpiredRoot => binding.visible_to <= site.span.start,
                        _ => unreachable!(),
                    })
                    .map(|binding| binding.id);
                let late = late.expect("fixture has a non-live binding");
                assert!(!site.roots.contains(&late));
                site.roots.push(late);
            }
        }
        DraftCorruption::OutOfRangeCall => {
            if let Some(site) = draft.sites.first_mut() {
                let len = u32::try_from(draft.calls.len()).unwrap_or(u32::MAX);
                assert!(site.call < len);
                site.call = len;
            }
        }
        DraftCorruption::UserdataWriteReceiver => {
            let handle = draft
                .chunk
                .stmts
                .iter()
                .find_map(|stmt| match stmt {
                    PlanStmt::Assign {
                        value: ExprPlan::UserdataLocal { binding, .. },
                        ..
                    } => Some(*binding),
                    _ => None,
                })
                .expect("fixture userdata store");
            let target = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::Assign { target, .. } => Some(target),
                    _ => None,
                })
                .expect("fixture userdata store target");
            match target {
                TargetPlan::Field { table, .. } | TargetPlan::Index { table, .. } => {
                    // Keep the receiver's own span: this mutation changes the
                    // receiver's provenance, and the comment above promises
                    // every span stays as planned.
                    let receiver_span = table.span();
                    **table = ExprPlan::Local {
                        span: receiver_span,
                        binding: handle,
                        use_span: receiver_span,
                    };
                }
                TargetPlan::Name { .. } => {}
            }
        }
        DraftCorruption::VisibleUserdataRoot => {
            // Move the collection onto the statement after the handle
            // declaration. Its span and its call record move with it; the roots
            // array does not, so the collection now runs where a userdata local
            // is visible. The planner refuses that shape at source time, so only
            // a forged draft reaches the validator's own check.
            let site_index = draft
                .sites
                .iter()
                .position(|site| {
                    matches!(
                        site.decision,
                        SiteDecision::Admit(BuiltinOp::CollectGarbageCollect)
                    )
                })
                .expect("fixture collection site");
            let handle = draft
                .chunk
                .stmts
                .iter()
                .position(|stmt| {
                    matches!(
                        stmt,
                        PlanStmt::Local {
                            value: ExprPlan::AllocUserdataLocal { .. },
                            ..
                        }
                    )
                })
                .expect("fixture handle declaration");
            let span = draft.chunk.stmts[handle + 1].span();
            let position = draft
                .unit
                .position(span)
                .expect("the moved span is inside the source");
            let site_id = draft.sites[site_index].id;
            let call_id = draft.sites[site_index].call;
            let site = &mut draft.sites[site_index];
            site.span = span;
            site.line = position.line;
            site.column = position.column;
            let call = &mut draft.calls[call_id as usize];
            call.span = span;
            call.line = position.line;
            call.column = position.column;
            for stmt in &mut draft.chunk.stmts {
                if let PlanStmt::Call {
                    span: stmt_span,
                    call:
                        ExprPlan::Call {
                            span: call_span,
                            site,
                        },
                } = stmt
                    && *site == site_id
                {
                    *stmt_span = span;
                    *call_span = span;
                }
            }
        }
        DraftCorruption::ReturnLocalClass(new) => {
            let value = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::Return {
                        value: value @ ExprPlan::Local { .. },
                        ..
                    } => Some(value),
                    _ => None,
                })
                .expect("fixture number-local return");
            let span = value.span();
            // Keep the returned name's own span so the shape ledger still sees
            // an `ExprName` where the AST has one; only the class changes.
            *value = ExprPlan::Local {
                span,
                binding: new,
                use_span: span,
            };
        }
        DraftCorruption::GcDataString(text) => {
            let [site] = draft.sites.as_mut_slice() else {
                panic!("expected a single site for the GC data mutation");
            };
            let ExprPlan::String { value, .. } = &mut site.args[1] else {
                panic!("expected a string data argument");
            };
            *value = text.to_owned();
        }
        DraftCorruption::TerminalDecimalPayload(new) => {
            let planned = draft
                .chunk
                .stmts
                .last_mut()
                .and_then(|stmt| match stmt {
                    PlanStmt::Return {
                        value: value @ ExprPlan::Number { .. },
                        ..
                    } => Some(value),
                    _ => None,
                })
                .expect("fixture terminal decimal return");
            let ExprPlan::Number { value, .. } = planned else {
                unreachable!("the arm above matched a number");
            };
            *value = f64::from_bits(new);
        }
        DraftCorruption::NumericLtOperandBinding(new) => {
            let binding = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| {
                    let PlanStmt::If {
                        cond: ExprPlan::NumericLt { lhs, .. },
                        else_body: None,
                        ..
                    } = stmt
                    else {
                        return None;
                    };
                    let ExprPlan::Local { binding, .. } = lhs.as_mut() else {
                        return None;
                    };
                    Some(binding)
                })
                .expect("fixture numeric comparison with a local operand");
            *binding = new;
        }
        DraftCorruption::NumberReadMovesWriteToAnotherKey => {
            let key = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::Assign {
                        target: TargetPlan::Index { key, .. },
                        ..
                    } => Some(key),
                    _ => None,
                })
                .expect("fixture indexed assignment");
            let ExprPlan::Number { value, .. } = key.as_mut() else {
                panic!("literal key")
            };
            *value = 2.0;
        }
        DraftCorruption::NumberReadRebindsTable { fresh_table } => {
            let [
                PlanStmt::Local {
                    binding: table,
                    value: ExprPlan::Table { alloc, .. },
                    ..
                },
                _,
                _,
                PlanStmt::SetLocal {
                    target: TargetPlan::Name { binding, .. },
                    value,
                    ..
                },
                ..,
            ] = draft.chunk.stmts.as_mut_slice()
            else {
                panic!("fixture table declaration and local assignment")
            };
            *binding = *table;
            if fresh_table {
                *value = ExprPlan::Table {
                    span: value.span(),
                    alloc: *alloc,
                };
            }
        }
        DraftCorruption::WhileIncrementZero => {
            let body = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::While { body, .. } => Some(body),
                    _ => None,
                })
                .expect("fixture while");
            let [
                PlanStmt::SetLocal {
                    value: ExprPlan::BinaryAdd { rhs, .. },
                    ..
                },
            ] = body.stmts.as_mut_slice()
            else {
                panic!("fixture while increment");
            };
            let ExprPlan::Number { value, .. } = rhs.as_mut() else {
                panic!("fixture step literal");
            };
            *value = 0.0;
        }
        DraftCorruption::WhileNested => {
            let outer = draft
                .chunk
                .stmts
                .iter_mut()
                .find(|stmt| matches!(stmt, PlanStmt::While { .. }))
                .expect("fixture while");
            let mut inner = outer.clone();
            let PlanStmt::While { body, .. } = outer else {
                unreachable!();
            };
            let PlanStmt::While { span, .. } = &mut inner else {
                unreachable!();
            };
            *span = body.stmts[0].span();
            body.stmts.push(inner);
        }
        DraftCorruption::AliasInitializer => {
            // The first declaration's binding is the alias target; the second
            // declaration's literal becomes a `Local` at that literal's span,
            // so the statement still carries exactly two planned nodes.
            let mut declarations = draft.chunk.stmts.iter_mut().filter_map(|stmt| match stmt {
                PlanStmt::Local { binding, value, .. } => Some((*binding, value)),
                _ => None,
            });
            let target = declarations
                .next()
                .expect("fixture alias target declaration")
                .0;
            let value = declarations.next().expect("fixture aliased declaration").1;
            let span = value.span();
            *value = ExprPlan::Local {
                span,
                binding: target,
                use_span: span,
            };
        }
        DraftCorruption::MoveDiscardIntoWhile => {
            let stmts = &mut draft.chunk.stmts;
            let index = stmts
                .iter()
                .position(|stmt| matches!(stmt, PlanStmt::While { .. }))
                .expect("fixture while statement");
            let moved = stmts.remove(index + 1);
            assert!(matches!(moved, PlanStmt::Call { .. }));
            let PlanStmt::While { body, .. } = &mut stmts[index] else {
                unreachable!();
            };
            body.stmts.push(moved);
        }
        DraftCorruption::AddEmptyElse => {
            let (span, else_body) = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::If {
                        span, else_body, ..
                    } => Some((*span, else_body)),
                    _ => None,
                })
                .expect("fixture if statement");
            assert!(else_body.is_none());
            *else_body = Some(BlockPlan {
                span,
                stmts: Vec::new(),
            });
        }
        DraftCorruption::MoveIfDiscardToElse => {
            let (body, else_body) = draft
                .chunk
                .stmts
                .iter_mut()
                .find_map(|stmt| match stmt {
                    PlanStmt::If {
                        body, else_body, ..
                    } => Some((body, else_body)),
                    _ => None,
                })
                .expect("fixture if statement");
            assert!(else_body.is_none());
            let moved = body.stmts.pop().expect("fixture then discard");
            assert!(matches!(moved, PlanStmt::Call { .. }));
            *else_body = Some(BlockPlan {
                span: moved.span(),
                stmts: vec![moved],
            });
        }
        DraftCorruption::MoveIfBodyTailAfterIf => {
            let index = draft
                .chunk
                .stmts
                .iter()
                .position(|stmt| {
                    matches!(
                        stmt,
                        PlanStmt::If {
                            else_body: None,
                            ..
                        }
                    )
                })
                .expect("fixture if statement");
            let moved = match &mut draft.chunk.stmts[index] {
                PlanStmt::If {
                    body,
                    else_body: None,
                    ..
                } => body.stmts.pop().expect("fixture if body statement"),
                _ => unreachable!(),
            };
            assert!(
                matches!(moved, PlanStmt::Assign { .. }),
                "fixture moves an assignment out of the branch"
            );
            draft.chunk.stmts.insert(index + 1, moved);
        }
    }
    TestDraft(draft)
}
