-- rawget and rawset bypass __index and __newindex; rawset returns the original table.

local idx_calls = 0
local newidx_calls = 0
local shadow = {}

local t = setmetatable({}, {
  __index = function(_, k)
    idx_calls = idx_calls + 1
    return "meta:" .. tostring(k)
  end,
  __newindex = function(_, k, v)
    newidx_calls = newidx_calls + 1
    shadow[k] = v
  end,
})

local before = rawget(t, "x")
local ret = rawset(t, "x", 10)
local after = rawget(t, "x")
local same_tbl = rawequal(ret, t)
local idx_after_raw = idx_calls
local newidx_after_raw = newidx_calls

local via_meta = t.missing
t.y = 20
local raw_y = rawget(t, "y")

return before, after, same_tbl, idx_after_raw, newidx_after_raw, via_meta, idx_calls, newidx_calls, raw_y, shadow.y
