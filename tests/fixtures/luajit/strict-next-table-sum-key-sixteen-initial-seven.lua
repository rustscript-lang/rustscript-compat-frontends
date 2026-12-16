local t = {}
t[16] = 3
local total = 7
for k, v in next, t do
    total = total + v
end
return total
