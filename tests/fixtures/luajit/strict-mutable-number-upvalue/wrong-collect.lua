local n = 1
local f = function()
    n = n + 1
    return n
end
local a = f()
collectgarbage("count")
local b = f()
f = nil
collectgarbage("collect")
return a + b
