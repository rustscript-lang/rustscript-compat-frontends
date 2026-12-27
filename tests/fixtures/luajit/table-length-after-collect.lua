local t = {10, 20}
local m = {}
setmetatable(t, m)
collectgarbage('collect')
return #t
