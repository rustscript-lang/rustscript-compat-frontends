local n = 1
local f = function()
    local old = n
    n = n + 1
    return old
end
local a = f()
collectgarbage("collect")
local b = f()
f = nil
collectgarbage("collect")
return a + b
