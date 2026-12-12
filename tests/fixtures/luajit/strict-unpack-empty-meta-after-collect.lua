local t = {99, 21, 31, 41, 51, 61}
local mt = {}
setmetatable(t, mt)
t[5] = 71
collectgarbage('collect')
local a, b, c, d = table.unpack(t, 2, 5)
local n = a - b
n = n - c
n = n - c
n = n + d
n = n + d
n = n + d
return n
