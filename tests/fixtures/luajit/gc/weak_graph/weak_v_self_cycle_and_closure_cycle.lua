-- Verifies __mode="v" collects unrooted table self-cycles and closure self-cycles while keeping rooted control.
local weak = setmetatable({}, { __mode = "v" })
local keep = { tag = "rooted" }
weak.keep = keep

do
  local t = {}
  t.self = t
  weak.table_cycle = t

  local fn
  fn = function()
    return fn
  end
  weak.closure_cycle = fn
end

collectgarbage("collect")
collectgarbage("collect")

local entries = 0
for _ in next, weak do
  entries = entries + 1
end

return rawget(weak, "table_cycle") == nil,
       rawget(weak, "closure_cycle") == nil,
       rawequal(rawget(weak, "keep"), keep),
       entries
