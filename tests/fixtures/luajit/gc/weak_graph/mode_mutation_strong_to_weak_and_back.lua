-- Verifies mutating mt.__mode dynamically transitions a table between strong and weak-value semantics.
local mt = { __mode = "" }
local tbl = setmetatable({}, mt)

do
  tbl[1] = { phase = 1 }
end
collectgarbage("collect")
local alive_when_strong = (rawget(tbl, 1) ~= nil)

mt.__mode = "v"
collectgarbage("collect")
local cleared_after_weak = (rawget(tbl, 1) == nil)

mt.__mode = ""
do
  tbl[2] = { phase = 2 }
end
collectgarbage("collect")
local alive_after_restored_strong = (rawget(tbl, 2) ~= nil)

return alive_when_strong, cleared_after_weak, alive_after_restored_strong
