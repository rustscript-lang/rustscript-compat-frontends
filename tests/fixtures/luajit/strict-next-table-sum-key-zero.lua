local t = {}
t[0] = 5
local total = 0
for k, v in next, t do
    total = total + v
end
return total
