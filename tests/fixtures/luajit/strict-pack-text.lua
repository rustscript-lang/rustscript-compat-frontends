local t = table.pack(nil, '', 7, '猫', 'a\0b', nil)
collectgarbage('collect')
local n = t.n
return n