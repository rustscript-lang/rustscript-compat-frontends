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
do
    local first = {}
    first.self = first
    weak[1] = first
end
collectgarbage("collect")
do
    local second = {}
    second.self = second
    weak[1] = second
end
return rawget(weak, 1) ~= nil and rawget(strong, 1) ~= nil and 3 || 1
