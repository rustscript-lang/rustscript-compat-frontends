local weak = {}
local mode = {}
local strong = {}
mode.__mode = "v"
setmetatable(weak, mode)
local orphan = {}
do
    orphan.self = orphan
    weak[1] = orphan
    local held = {}
    held.self = held
    strong[1] = held
end
collectgarbage("collect")
orphan.self = orphan
return rawget(weak, 1) == nil and rawget(strong, 1) ~= nil and 1 or 0
