-- Lua call boundary: parentheses around a call force exactly one value even
-- when the callee returns two, so `first` binds 11 and `second` binds nil.
local observed = {}
local function pair()
  return 11, 22
end
local first, second = (pair())
return first
