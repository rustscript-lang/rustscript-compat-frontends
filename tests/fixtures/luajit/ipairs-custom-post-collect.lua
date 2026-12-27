local t = {2, 5, 11}
t[2] = nil
t[5] = 19
do
    local function step(state, control)
        if control == 3 then return 4, state[1] end
        if control == 4 then return 5, state[3] end
        return nil, 1000
    end
    local function hook(self)
        return step, self, 3
    end
    local mt = {}
    mt.__ipairs = hook
    setmetatable(t, mt)
end
collectgarbage("collect")
local sum = 0
for k, v in ipairs(t) do
    sum = sum + v
end
return sum
