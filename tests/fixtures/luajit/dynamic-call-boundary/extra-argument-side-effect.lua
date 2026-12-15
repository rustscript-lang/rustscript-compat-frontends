-- Lua call boundary: the callee reads one parameter, the call supplies two.
-- Lua evaluates every argument expression before the call, so the second
-- argument must execute its table write even though the callee never reads it.
local observed = {}
local function callee(value)
  return value
end
local function side_effect()
  observed[1] = 77
  return 9
end
local kept = callee(1, side_effect())
return kept + observed[1]
