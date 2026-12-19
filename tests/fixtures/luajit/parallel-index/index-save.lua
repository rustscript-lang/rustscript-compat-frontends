local t = {7, 42}
local i = 1
t[i], i = 9, 2
return t[1] * 100 + t[2] * 10 + i
