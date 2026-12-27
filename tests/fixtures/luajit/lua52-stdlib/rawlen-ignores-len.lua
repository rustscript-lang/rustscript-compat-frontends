local function length(first, second)
    return first[1] + second[2] + 19
end
local t = {7, 11}
local m = {}
m.__len = length
setmetatable(t, m)
collectgarbage('collect')
return rawlen(t)
