local t = {}
t[1] = 5
local total = -5
for k, v in next, t do
    total = total + v
end
return total
