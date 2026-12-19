#![allow(clippy::duplicate_mod)]

// A direct #[path] to src/frontends/lua/heap.rs would compile that file's
// cfg(test) observation harness into this binary. The link is deep enough
// that those relative paths land on empty stubs. handle, resource, and table
// still resolve to the real heap sources.
#[allow(dead_code, unused_imports)]
#[path = "compiler/heap_file_entry/link/pad1/pad2/heap.rs"]
mod heap;

#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/host_owner.rs"]
mod host_owner;

#[path = "compiler/lua_ownership_guard.rs"]
mod lua_ownership_guard;

#[path = "compiler/compiler_javascript_tests.rs"]
mod compiler_javascript_tests;

#[path = "compiler/compiler_lua_tests.rs"]
mod compiler_lua_tests;

#[path = "compiler/compiler_lua_fixed_module_tests.rs"]
mod compiler_lua_fixed_module_tests;

#[path = "compiler/compiler_lua_cross_module_tests.rs"]
mod compiler_lua_cross_module_tests;

#[path = "compiler/compiler_lua_static_import_tests.rs"]
mod compiler_lua_static_import_tests;

#[path = "compiler/compiler_luajit_oracle_tests.rs"]
mod compiler_luajit_oracle_tests;

#[path = "compiler/compiler_lua_control_tests.rs"]
mod compiler_lua_control_tests;

#[path = "compiler/compiler_lua_expression_tests.rs"]
mod compiler_lua_expression_tests;

#[path = "compiler/compiler_lua_float_producer_tests.rs"]
mod compiler_lua_float_producer_tests;

#[path = "compiler/compiler_luajit_gc_tests.rs"]
mod compiler_luajit_gc_tests;

#[path = "compiler/compiler_lua_call_boundary_tests.rs"]
mod compiler_lua_call_boundary_tests;

#[path = "compiler/compiler_lua_completion_tests.rs"]
mod compiler_lua_completion_tests;

#[path = "compiler/compiler_lua_dynamic_call_tests.rs"]
mod compiler_lua_dynamic_call_tests;

#[path = "compiler/compiler_lua_method_call_tests.rs"]
mod compiler_lua_method_call_tests;

#[path = "compiler/compiler_lua_table_call_tests.rs"]
mod compiler_lua_table_call_tests;

#[path = "compiler/compiler_lua_index_meta_tests.rs"]
mod compiler_lua_index_meta_tests;

#[path = "compiler/compiler_lua_parallel_index_tests.rs"]
mod compiler_lua_parallel_index_tests;

#[path = "compiler/compiler_lua_next_table_sum_tests.rs"]
mod compiler_lua_next_table_sum_tests;

#[path = "compiler/compiler_lua_recursive_sum_tests.rs"]
mod compiler_lua_recursive_sum_tests;

#[path = "compiler/compiler_lua_recursive_accumulator_tests.rs"]
mod compiler_lua_recursive_accumulator_tests;

#[path = "compiler/compiler_lua_two_param_sum_tests.rs"]
mod compiler_lua_two_param_sum_tests;

#[path = "compiler/compiler_lua_terminal_branch_tests.rs"]
mod compiler_lua_terminal_branch_tests;

#[path = "compiler/compiler_lua_terminal_equality_tests.rs"]
mod compiler_lua_terminal_equality_tests;

#[path = "compiler/compiler_lua_terminal_less_than_tests.rs"]
mod compiler_lua_terminal_less_than_tests;

#[path = "compiler/compiler_lua_terminal_not_equal_tests.rs"]
mod compiler_lua_terminal_not_equal_tests;

#[path = "compiler/compiler_lua_terminal_local_arms_tests.rs"]
mod compiler_lua_terminal_local_arms_tests;

#[path = "compiler/compiler_lua_terminal_local_literal_tests.rs"]
mod compiler_lua_terminal_local_literal_tests;

#[path = "compiler/compiler_lua_terminal_le_literal_tests.rs"]
mod compiler_lua_terminal_le_literal_tests;

#[path = "compiler/compiler_lua_terminal_mixed_arms_tests.rs"]
mod compiler_lua_terminal_mixed_arms_tests;

#[path = "compiler/compiler_lua_terminal_two_name_equality_tests.rs"]
mod compiler_lua_terminal_two_name_equality_tests;

#[path = "compiler/compiler_lua_terminal_two_name_inequality_tests.rs"]
mod compiler_lua_terminal_two_name_inequality_tests;

#[path = "compiler/compiler_lua_terminal_two_name_eq_arms_tests.rs"]
mod compiler_lua_terminal_two_name_eq_arms_tests;

#[path = "compiler/compiler_lua_terminal_eq_name_then_tests.rs"]
mod compiler_lua_terminal_eq_name_then_tests;

#[path = "compiler/compiler_lua_terminal_two_name_le_tests.rs"]
mod compiler_lua_terminal_two_name_le_tests;

#[path = "compiler/compiler_lua_terminal_not_equal_literal_tests.rs"]
mod compiler_lua_terminal_not_equal_literal_tests;

#[path = "compiler/compiler_lua_terminal_two_name_le_literal_tests.rs"]
mod compiler_lua_terminal_two_name_le_literal_tests;

#[path = "compiler/compiler_lua_terminal_two_name_lt_mixed_tests.rs"]
mod compiler_lua_terminal_two_name_lt_mixed_tests;

#[path = "compiler/compiler_lua_terminal_two_name_ne_mixed_tests.rs"]
mod compiler_lua_terminal_two_name_ne_mixed_tests;

#[path = "compiler/compiler_lua_terminal_two_name_eq_mixed_tests.rs"]
mod compiler_lua_terminal_two_name_eq_mixed_tests;

#[path = "compiler/compiler_lua_terminal_two_name_le_mixed_tests.rs"]
mod compiler_lua_terminal_two_name_le_mixed_tests;

#[path = "compiler/compiler_lua_terminal_le_name_then_tests.rs"]
mod compiler_lua_terminal_le_name_then_tests;

#[path = "compiler/compiler_lua_terminal_ne_name_then_tests.rs"]
mod compiler_lua_terminal_ne_name_then_tests;

#[path = "compiler/compiler_lua_terminal_guard_return_tests.rs"]
mod compiler_lua_terminal_guard_return_tests;

#[path = "compiler/compiler_lua_two_name_local_tests.rs"]
mod compiler_lua_two_name_local_tests;

#[path = "compiler/compiler_lua_local_swap_tests.rs"]
mod compiler_lua_local_swap_tests;

#[path = "compiler/compiler_lua_return_local_add_tests.rs"]
mod compiler_lua_return_local_add_tests;

#[path = "compiler/compiler_lua_return_local_sub_tests.rs"]
mod compiler_lua_return_local_sub_tests;

#[path = "compiler/compiler_lua_return_local_product_tests.rs"]
mod compiler_lua_return_local_product_tests;

#[path = "compiler/compiler_lua_return_two_local_sum_tests.rs"]
mod compiler_lua_return_two_local_sum_tests;

#[path = "compiler/compiler_lua_return_local_minus_literal_tests.rs"]
mod compiler_lua_return_local_minus_literal_tests;

#[path = "compiler/compiler_lua_terminal_local_mul_assign_tests.rs"]
mod compiler_lua_terminal_local_mul_assign_tests;

#[path = "compiler/compiler_lua_terminal_add_assign_tests.rs"]
mod compiler_lua_terminal_add_assign_tests;

#[path = "compiler/compiler_lua_return_local_times_literal_tests.rs"]
mod compiler_lua_return_local_times_literal_tests;

#[path = "compiler/compiler_lua_return_local_div_literal_tests.rs"]
mod compiler_lua_return_local_div_literal_tests;

#[path = "compiler/compiler_lua_return_local_mod_literal_tests.rs"]
mod compiler_lua_return_local_mod_literal_tests;

#[path = "compiler/compiler_lua_return_local_self_sum_tests.rs"]
mod compiler_lua_return_local_self_sum_tests;

#[path = "compiler/compiler_lua_return_local_self_diff_tests.rs"]
mod compiler_lua_return_local_self_diff_tests;

#[path = "compiler/compiler_lua_return_local_self_product_tests.rs"]
mod compiler_lua_return_local_self_product_tests;

#[path = "compiler/compiler_lua_return_local_self_quotient_tests.rs"]
mod compiler_lua_return_local_self_quotient_tests;

#[path = "compiler/compiler_lua_return_local_self_remainder_tests.rs"]
mod compiler_lua_return_local_self_remainder_tests;

#[path = "compiler/compiler_lua_terminal_local_self_mul_assign_tests.rs"]
mod compiler_lua_terminal_local_self_mul_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_self_div_assign_tests.rs"]
mod compiler_lua_terminal_local_self_div_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_self_rem_assign_tests.rs"]
mod compiler_lua_terminal_local_self_rem_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_mod_assign_tests.rs"]
mod compiler_lua_terminal_local_mod_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_div_assign_tests.rs"]
mod compiler_lua_terminal_local_div_assign_tests;

#[path = "compiler/compiler_lua_return_two_local_mod_tests.rs"]
mod compiler_lua_return_two_local_mod_tests;

#[path = "compiler/compiler_lua_terminal_two_local_mod_assign_tests.rs"]
mod compiler_lua_terminal_two_local_mod_assign_tests;

#[path = "compiler/compiler_lua_terminal_two_local_div_assign_tests.rs"]
mod compiler_lua_terminal_two_local_div_assign_tests;

#[path = "compiler/compiler_lua_terminal_two_local_mul_assign_tests.rs"]
mod compiler_lua_terminal_two_local_mul_assign_tests;

#[path = "compiler/compiler_lua_terminal_sub_assign_tests.rs"]
mod compiler_lua_terminal_sub_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_self_concat_assign_tests.rs"]
mod compiler_lua_terminal_local_self_concat_assign_tests;
#[path = "compiler/compiler_lua_terminal_two_local_cmp_assign_tests.rs"]
mod compiler_lua_terminal_two_local_cmp_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_concat_assign_tests.rs"]
mod compiler_lua_terminal_local_concat_assign_tests;
#[path = "compiler/compiler_lua_return_literal_concat_chain_tests.rs"]
mod compiler_lua_return_literal_concat_chain_tests;

#[path = "compiler/compiler_lua_terminal_two_local_concat_assign_tests.rs"]
mod compiler_lua_terminal_two_local_concat_assign_tests;

#[path = "compiler/compiler_lua_return_parenthesised_self_tests.rs"]
mod compiler_lua_return_parenthesised_self_tests;

#[path = "compiler/compiler_lua_return_negated_local_tests.rs"]
mod compiler_lua_return_negated_local_tests;

#[path = "compiler/compiler_lua_terminal_local_neg_assign_tests.rs"]
mod compiler_lua_terminal_local_neg_assign_tests;

#[path = "compiler/compiler_lua_terminal_local_paren_assign_tests.rs"]
mod compiler_lua_terminal_local_paren_assign_tests;

#[path = "compiler/compiler_lua_return_double_parenthesised_self_tests.rs"]
mod compiler_lua_return_double_parenthesised_self_tests;

#[path = "compiler/compiler_lua_return_negated_parenthesised_local_tests.rs"]
mod compiler_lua_return_negated_parenthesised_local_tests;

#[path = "compiler/compiler_lua_numeric_for_step_tests.rs"]
mod compiler_lua_numeric_for_step_tests;

#[path = "compiler/compiler_lua_while_step_tests.rs"]
mod compiler_lua_while_step_tests;

#[path = "compiler/compiler_lua_while_descending_tests.rs"]
mod compiler_lua_while_descending_tests;

#[path = "compiler/compiler_lua_numeric_for_bound_tests.rs"]
mod compiler_lua_numeric_for_bound_tests;

#[path = "compiler/compiler_lua_negated_integer_local_tests.rs"]
mod compiler_lua_negated_integer_local_tests;

#[path = "compiler/compiler_lua_numeric_product_tests.rs"]
mod compiler_lua_numeric_product_tests;

#[path = "compiler/lua_import_analysis_spike.rs"]
mod lua_import_analysis_spike;

#[path = "lua_plan_ir_spike/mod.rs"]
mod lua_plan_ir_spike;

#[path = "compiler/compiler_lua_exec_values_tests.rs"]
mod compiler_lua_exec_values_tests;

#[path = "compiler/compiler_lua_return_two_literal_power_tests.rs"]
mod compiler_lua_return_two_literal_power_tests;

#[path = "compiler/compiler_lua_missing_key_read_tests.rs"]
mod compiler_lua_missing_key_read_tests;

#[path = "compiler/compiler_lua_return_local_index_tests.rs"]
mod compiler_lua_return_local_index_tests;

#[path = "compiler/compiler_lua_exec_calls_tests.rs"]
mod compiler_lua_exec_calls_tests;

#[path = "compiler/compiler_lua_short_circuit_tests.rs"]
mod compiler_lua_short_circuit_tests;

#[path = "compiler/compiler_lua_return_nil_or_string_tests.rs"]
mod compiler_lua_return_nil_or_string_tests;

#[path = "compiler/compiler_lua_return_false_or_string_tests.rs"]
mod compiler_lua_return_false_or_string_tests;

#[path = "compiler/compiler_lua_return_true_or_string_tests.rs"]
mod compiler_lua_return_true_or_string_tests;

#[path = "compiler/compiler_lua_return_zero_or_string_tests.rs"]
mod compiler_lua_return_zero_or_string_tests;

#[path = "compiler/compiler_lua_return_true_and_string_tests.rs"]
mod compiler_lua_return_true_and_string_tests;

#[path = "compiler/compiler_lua_return_false_and_string_tests.rs"]
mod compiler_lua_return_false_and_string_tests;

#[path = "compiler/compiler_lua_return_not_false_tests.rs"]
mod compiler_lua_return_not_false_tests;

#[path = "compiler/compiler_lua_return_not_true_tests.rs"]
mod compiler_lua_return_not_true_tests;

#[path = "compiler/compiler_lua_return_one_lt_two_tests.rs"]
mod compiler_lua_return_one_lt_two_tests;

#[path = "compiler/compiler_lua_return_two_lt_one_tests.rs"]
mod compiler_lua_return_two_lt_one_tests;

#[path = "compiler/compiler_lua_return_one_gt_two_tests.rs"]
mod compiler_lua_return_one_gt_two_tests;

#[path = "compiler/compiler_lua_return_two_gt_one_tests.rs"]
mod compiler_lua_return_two_gt_one_tests;

#[path = "compiler/compiler_lua_return_one_ge_two_tests.rs"]
mod compiler_lua_return_one_ge_two_tests;

#[path = "compiler/compiler_lua_return_two_ge_one_tests.rs"]
mod compiler_lua_return_two_ge_one_tests;

#[path = "compiler/compiler_lua_return_one_le_two_tests.rs"]
mod compiler_lua_return_one_le_two_tests;

#[path = "compiler/compiler_lua_return_two_le_one_tests.rs"]
mod compiler_lua_return_two_le_one_tests;

#[path = "compiler/compiler_lua_return_one_eq_two_tests.rs"]
mod compiler_lua_return_one_eq_two_tests;

#[path = "compiler/compiler_lua52_stdlib_tests.rs"]
mod compiler_lua52_stdlib_tests;
