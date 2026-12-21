-- Verifies collectgarbage stop, restart, isrunning, and tuning while stopped.
local r0 = collectgarbage("isrunning")
local stop_ret = collectgarbage("stop")
local r1 = collectgarbage("isrunning")

-- Tuning parameters while stopped should not restart automatic GC.
local old_pause = collectgarbage("setpause", 180)
local r2 = collectgarbage("isrunning")
local old_mul = collectgarbage("setstepmul", 220)
local r3 = collectgarbage("isrunning")

-- Restore original tuning while still stopped.
local restored_pause_prev = collectgarbage("setpause", old_pause)
local restored_mul_prev = collectgarbage("setstepmul", old_mul)
local r4 = collectgarbage("isrunning")

local restart_ret = collectgarbage("restart")
local r5 = collectgarbage("isrunning")

return r0, stop_ret, r1, r2, r3, r4, restart_ret, r5, restored_pause_prev == 180, restored_mul_prev == 220
