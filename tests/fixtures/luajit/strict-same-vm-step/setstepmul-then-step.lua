local n1 = {}
local n2 = {}
local n3 = {}
local n4 = {}
local n5 = {}
local n6 = {}
local n7 = {}
local n8 = {}
n1.n = n2
n2.n = n3
n3.n = n4
n4.n = n5
n5.n = n6
n6.n = n7
n7.n = n8
collectgarbage('setstepmul', 1)
collectgarbage('step', 1)
return 9.0
