-- tonumber and tostring conversions, bases, negative zero, invalid inputs, and __tostring metamethod.

local n1 = tonumber("42")
local n2 = tonumber("  -3.5  ")
local n3 = tonumber("0xff")
local n_negz = tonumber("-0")
local n_b16 = tonumber("ff", 16)
local n_b2 = tonumber("1011", 2)
local n_b36 = tonumber("z", 36)
local n_bad = tonumber("notnum")
local ok_b1 = pcall(tonumber, "12", 1)
local ok_b37 = pcall(tonumber, "12", 37)

local ts_nil = tostring(nil)
local ts_t = tostring(true)
local ts_f = tostring(false)
local ts_num = tostring(42)
local ts_obj = setmetatable({}, {
  __tostring = function()
    return "custom_str"
  end,
})
local ts_meta = tostring(ts_obj)

return n1, n2, n3, n_negz, n_b16, n_b2, n_b36, n_bad, ok_b1, ok_b37, ts_nil, ts_t, ts_f, ts_num, ts_meta
