local n = 1
local f = function()
    return n
end
local a = f()
collectgarbage("collect")
local b = f()
f = nil
collectgarbage("collect")
return a + b
