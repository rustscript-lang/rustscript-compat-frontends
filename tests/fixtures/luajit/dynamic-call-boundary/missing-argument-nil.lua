-- Lua call boundary: the callee reads two parameters, the call supplies one.
-- The missing second parameter must read as nil inside the callee.
local function probe(first, second)
  if second == nil then
    return first
  end
  return 0
end
return probe(7)
