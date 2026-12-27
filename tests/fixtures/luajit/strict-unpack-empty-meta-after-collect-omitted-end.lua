local t = {10, 20, 30, 40}
local mt = {}
setmetatable(t, mt)
t[1] = 17
t[2] = 29
t[3] = 43
t[4] = 61
collectgarbage()
local a, b, c, d = table.unpack(t, nil)
local n = a + b
n = n - c
n = n + d
n = n + d
n = n + 18
return n