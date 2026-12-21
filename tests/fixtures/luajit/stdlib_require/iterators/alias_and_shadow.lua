-- Aliasing pairs/ipairs/next preserves originals even when globals are shadowed.

local p, ip, nx = pairs, ipairs, next
pairs = function() return "shadow_pairs" end
ipairs = function() return "shadow_ipairs" end
next = function() return "shadow_next" end

local t = { 5, 7 }
local isum = 0
for _, v in ip(t) do
  isum = isum + v
end

local psum = 0
for _, v in p({ a = 3, b = 4 }) do
  psum = psum + v
end

local nk, nv = nx({ only = 9 })

return isum, psum, nk, nv, pairs(), ipairs(), next()
