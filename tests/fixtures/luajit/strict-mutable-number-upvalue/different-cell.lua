local n = 1
local m = 1
local f = function()
    m = m + 1
    return m
end
local a = f()
collectgarbage("collect")
local b = f()
f = nil
collectgarbage("collect")
return a + b
