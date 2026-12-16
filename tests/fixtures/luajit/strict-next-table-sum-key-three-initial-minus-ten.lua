local t = {}
t[3] = 7
local total = -10
for k, v in next, t do
    total = total + v
end
return total
