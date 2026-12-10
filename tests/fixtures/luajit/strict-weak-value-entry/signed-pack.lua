local weak = {}
local mode = {}
local strong = table.pack(nil, -7, nil, -1.25e1, -0, 0, nil)
mode.__mode = "v"
setmetatable(weak, mode)
do
    local orphan = {}
    orphan.self = orphan
    weak[1] = orphan
end
collectgarbage("collect")
return rawlen(weak)
