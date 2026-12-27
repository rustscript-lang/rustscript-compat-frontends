local t = {17, 29, 43, 61, 500}
local mt = {}
setmetatable(t, mt)
t[5] = nil
collectgarbage("collect")
local a, b, c, d = table.unpack(t, nil, nil)
local n = a + b
n = n - c
n = n + d
n = n + d
n = n + 18
return n