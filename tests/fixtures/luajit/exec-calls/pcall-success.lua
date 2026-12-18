-- pcall of a successful callee returns true plus the callee's values.
-- The chunk returns 7 + 9 only when that status is true.
local function callee()
  return 7, 9
end
local ok, a, b = pcall(callee)
if ok then
  return a + b
end
return 0
