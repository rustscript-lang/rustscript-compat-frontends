local t = {}
t[32] = 4
local total = 0
for k, v in next, t do
    total = total + v
end
return total
