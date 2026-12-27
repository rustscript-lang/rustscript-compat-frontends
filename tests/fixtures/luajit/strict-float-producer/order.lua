local weak = {}
local mode = {}
local held = {}
mode.__mode = 'v'
setmetatable(weak, mode)
weak[1] = held
do
    local orphan = {}
    weak[2] = orphan
end
local function produce(state, phase)
    return state - phase, 99
end
local observed = produce(rawlen(weak), collectgarbage("collect"))
local after = rawlen(weak)
if observed == 2 and after == 1 then
    return "producer-float:order"
else
    return "producer-float:failed"
end
