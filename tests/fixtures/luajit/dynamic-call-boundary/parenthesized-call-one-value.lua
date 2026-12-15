-- Lua call boundary: parentheses around a call force exactly one value even
-- when the callee returns two, so the second destination stays nil.
local function pair()
  return 11, 22
end
local first, second = (pair())
if second == nil then
  return first
end
return 0
