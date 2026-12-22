-- Observation 1: Function and parameter operands for representative arithmetic
-- and comparison operators, proving left-to-right evaluation exactly once.
local trace = {}
local left_calls = 0
local right_calls = 0

local function lhs(tag, v)
  left_calls = left_calls + 1
  trace[#trace + 1] = "L:" .. tag
  return v
end

local function rhs(tag, v)
  right_calls = right_calls + 1
  trace[#trace + 1] = "R:" .. tag
  return v
end

local function compute(a, b, s1, s2)
  local r_add = lhs("add", a + 1) + rhs("add", b + 2)
  local r_sub = lhs("sub", a * 3) - rhs("sub", b + 1)
  local r_mul = lhs("mul", a - 2) * rhs("mul", b - 1)
  local r_div = lhs("div", a * 4) / rhs("div", b - 1)
  local r_mod = lhs("mod", a + 7) % rhs("mod", b)
  local r_pow = lhs("pow", b - 1) ^ rhs("pow", 3)
  local r_cat = lhs("cat", s1) .. rhs("cat", s2)
  local r_lt = lhs("lt", a) < rhs("lt", b + 20)
  local r_le = lhs("le", a) <= rhs("le", a)
  local r_eq = lhs("eq", b * 2) == rhs("eq", a - 2)
  local r_ne = lhs("ne", a) ~= rhs("ne", b)
  local r_gt = lhs("gt", a) > rhs("gt", b)
  local r_ge = lhs("ge", b) >= rhs("ge", a)
  return r_add, r_sub, r_mul, r_div, r_mod, r_pow, r_cat, r_lt, r_le, r_eq, r_ne, r_gt, r_ge
end

local function run_with_params(f, x, y)
  return f(x, y, "ab", "cd")
end

local r_add, r_sub, r_mul, r_div, r_mod, r_pow, r_cat, r_lt, r_le, r_eq, r_ne, r_gt, r_ge =
  run_with_params(compute, 10, 4)

return r_add,
  r_sub,
  r_mul,
  r_div,
  r_mod,
  r_pow,
  r_cat,
  r_lt,
  r_le,
  r_eq,
  r_ne,
  r_gt,
  r_ge,
  left_calls,
  right_calls,
  #trace,
  table.concat(trace, ",")
