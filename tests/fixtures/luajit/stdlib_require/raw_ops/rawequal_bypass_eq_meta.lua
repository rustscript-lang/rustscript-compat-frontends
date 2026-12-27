-- rawequal bypasses __eq and checks primitive/object identity directly.

local eq_calls = 0
local mt_true = {
  __eq = function()
    eq_calls = eq_calls + 1
    return true
  end,
}
local mt_false = {
  __eq = function()
    eq_calls = eq_calls + 1
    return false
  end,
}

local a = setmetatable({}, mt_true)
local b = setmetatable({}, mt_true)
local c = setmetatable({}, mt_false)
local d = setmetatable({}, mt_false)

local re_ab = rawequal(a, b)
local re_aa = rawequal(a, a)
local calls_after_raw = eq_calls

local eq_ab = (a == b)
local eq_cd = (c == d)

local re_zero = rawequal(0, -0.0)
local nan = 0 / 0
local re_nan = rawequal(nan, nan)
local re_num_str = rawequal(1, "1")
local re_nil_nil = rawequal(nil, nil)
local re_false_nil = rawequal(false, nil)

return re_ab, re_aa, calls_after_raw, eq_ab, eq_cd, eq_calls, re_zero, re_nan, re_num_str, re_nil_nil, re_false_nil
