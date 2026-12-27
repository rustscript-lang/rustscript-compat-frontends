local t = {7, 11}
local m = {}
setmetatable(t, m)
collectgarbage('collect')
local n = #t
t[3] = 13
collectgarbage('collect')
local result = n + 40
return result
