-- Lua call boundary: the callee reads one parameter, the call supplies two.
-- The extra argument's expression must still be evaluated, but the callee
-- reads only `value`, so the chunk returns 1 even though `side_effect()`
-- returned 9.
local observed = {}
local function callee(value)
  return value
end
local function side_effect()
  observed[1] = 77
  return 9
end
local kept = callee(1, side_effect())
return kept
