local obj = {}
local mt = {}
mt.__call = function(self, x) return x + 1 end
setmetatable(obj, mt)
return obj(41)
