-- Dynamic runtime request strings and aliased/higher-order require invocation.

local req = require
local function apply(fn, arg)
  return fn(arg)
end

local prefix = "lib."
local parts = { "alpha", "beta", "gamma" }
local names = {}
local sum = 0
for i = 1, #parts do
  local mod_name = prefix .. parts[i]
  local m = (i == 2) and apply(req, mod_name) or req(mod_name)
  names[i] = m.name
  sum = sum + m.code
end

return table.concat(names, ","), sum
