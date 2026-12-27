-- Observation 5: Default table.sort (no custom comparator) invokes __lt which
-- throws a table sentinel; pcall preserves exact table identity via rawequal.
local sentinel = { tag = "lt-sentinel", code = 909 }
local lt_calls = 0
local mt = {
  __lt = function(a, b)
    lt_calls = lt_calls + 1
    error(sentinel)
  end,
}

local t = {
  setmetatable({ v = 2 }, mt),
  setmetatable({ v = 1 }, mt),
}

local ok, err = pcall(table.sort, t)
return ok, type(err), rawequal(err, sentinel), err.tag, err.code, lt_calls
