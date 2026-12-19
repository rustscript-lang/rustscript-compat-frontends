local fallback = { n = 7 }
local obj = {}
local mt = {}
mt.__index = fallback
setmetatable(obj, mt)
return obj.n
