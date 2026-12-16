local t = {}
t[0] = 5
local total = -10
for k, v in next, t do
    total = total + v
end
return total
