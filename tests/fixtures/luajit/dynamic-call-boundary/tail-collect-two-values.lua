-- Lua call boundary: a call in tail position forwards all of the callee's
-- results, so `tail()` yields both values of `pair()` and the two-name
-- assignment receives 11 and 22; the chunk returns 11 + 22 = 33.
local observed = {}
local function pair()
  return 11, 22
end
local function tail()
  return pair()
end
local first, second = tail()
return first + second
