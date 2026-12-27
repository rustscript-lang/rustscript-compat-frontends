-- Lua call boundary: the callee reads two parameters, the call supplies one.
-- The missing second parameter must bind to nil, so the callee returns nil
-- and the chunk result is nil.
local observed = {}
local function callee(value, second)
  return second
end
local kept = callee(11)
return kept
