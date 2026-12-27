-- Observes explicit collect and step called while GC is stopped.
-- In pinned LuaJIT 2.1 (52compat), explicit collect/step still reclaims garbage and re-enables GC.
collectgarbage("stop")
local r_after_stop1 = collectgarbage("isrunning")

local w1 = setmetatable({}, { __mode = "v" })
do
  w1[1] = { tag = "dead1" }
end
local col_ret = collectgarbage("collect")
local w1_cleared = (rawget(w1, 1) == nil)
local r_after_collect = collectgarbage("isrunning")

collectgarbage("stop")
local r_after_stop2 = collectgarbage("isrunning")

local w2 = setmetatable({}, { __mode = "v" })
do
  w2[1] = { tag = "dead2" }
end
local step_done = false
for _ = 1, 200 do
  if collectgarbage("step", 100) then
    step_done = true
    break
  end
end
local w2_cleared = (rawget(w2, 1) == nil)
local r_after_step = collectgarbage("isrunning")

return r_after_stop1, col_ret, w1_cleared, r_after_collect, r_after_stop2, step_done, w2_cleared, r_after_step
