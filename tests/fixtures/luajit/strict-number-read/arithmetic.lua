local t = {}
local i = 0
local v = 9
while i < 3 do
  i = i + 1
  v = v + 2
  t[i] = v
end
local first = t[1]
local last = t[3]
local delta = last - first
return delta
