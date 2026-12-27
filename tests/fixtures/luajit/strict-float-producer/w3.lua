local function produce(state, phase)
    if phase < 3 then
        return state, state + 10, state + 20, 90
    else
        return state - phase, state - phase + 10, state - phase + 20, 99
    end
end
local phase = 0
local success = 0
while phase < 4 do
    phase = phase + 1
    local a, b, c = produce(10, phase)
    if phase < 3 and a == 10 and b == 20 and c == 30 then
        success = success + 1
    end
    if success == 2 and phase == 3 and a == 7 and b == 17 and c == 27 then
        success = phase
        break
    end
end
if success == 3 and phase == 3 then
    return "producer-float:w3"
else
    return "producer-float:failed"
end
