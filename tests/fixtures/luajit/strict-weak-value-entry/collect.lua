local weak = {}
local mode = {}
local strong = {}
mode.__mode = "v"
setmetatable(weak, mode)
do
    local orphan = {}
    orphan.self = orphan
    weak[1] = orphan
    local held = {}
    held.self = held
    strong[1] = held
end
collectgarbage("collect")
return rawget(weak, 1) == nil and rawget(strong, 1) ~= nil and 1 or 0
