local t = table.pack(nil, 'a\0b', nil)
collectgarbage('collect')
local text = table.unpack(t, 2, 2)
return text
