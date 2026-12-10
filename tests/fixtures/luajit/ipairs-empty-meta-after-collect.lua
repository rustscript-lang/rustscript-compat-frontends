local t = {2, 5, 11}
t[2] = nil
t[5] = 19
local mt = {}
setmetatable(t, mt)
local sum = 0
collectgarbage("collect")
for k, v in ipairs(t) do
    sum = sum + v
end
return sum
