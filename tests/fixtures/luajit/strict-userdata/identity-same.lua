local t = {}
local original = newproxy(false)
local other = newproxy(false)
t[1] = original
return rawequal(t[1], original)
