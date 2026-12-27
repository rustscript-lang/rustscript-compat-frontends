collectgarbage('stop')
local t = {}
t[1] = 7
collectgarbage('setpause', 300)
collectgarbage('restart', -1)
return rawlen(t)
