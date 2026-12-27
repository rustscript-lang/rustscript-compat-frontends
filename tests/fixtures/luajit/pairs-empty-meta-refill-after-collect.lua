local data = {2, 5, 11}
local meta = {}
setmetatable(data, meta)
data[2] = nil
data[5] = 23
data[2] = 7
local total = 1
collectgarbage("collect")
for key, item in pairs(data) do
    total = total + item
end
return total
