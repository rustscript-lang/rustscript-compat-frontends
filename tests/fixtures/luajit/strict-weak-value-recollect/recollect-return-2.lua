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
    local fresh = {}
    fresh.self = fresh
    weak[1] = fresh
end
collectgarbage("collect")
return 2
