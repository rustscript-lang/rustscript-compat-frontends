local t = {99, 21, 31, 40, 51, 61}
local mt = {}
setmetatable(t, mt)
t[4] = 41
collectgarbage("collect")
local a, b, c, d = table.unpack(t, nil, 4)
local n = a - b
n = n - c
n = n - c
n = n + d
n = n + d
n = n + d
return n
