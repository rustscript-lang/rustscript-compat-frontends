local obj = {}
local store = {}
local mt = {}
mt.__newindex = store
setmetatable(obj, mt)
obj.n = 9
return store.n
