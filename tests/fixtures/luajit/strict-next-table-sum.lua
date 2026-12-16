local t = {}
t[1] = 7
local total = 0
for k, v in next, t do
    total = total + v
end
return total
