-- Distinguish #t (__len metamethod in 52compat) from rawlen(t) and rawlen(binary_string).

local len_calls = 0
local t1 = setmetatable({ 10, 20, 30 }, {
  __len = function(self)
    len_calls = len_calls + 1
    return 99
  end,
})
local t2 = setmetatable({ 1, 2 }, {
  __len = function()
    len_calls = len_calls + 1
    return "custom_len"
  end,
})

local m1 = #t1
local r1 = rawlen(t1)
local m2 = #t2
local r2 = rawlen(t2)
local rs = rawlen("a\0b\255")
local re = rawlen("")

return m1, r1, m2, r2, rs, re, len_calls
