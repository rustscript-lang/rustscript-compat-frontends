-- Isolates stop -> step -> restart transitions and weak reclamation.
collectgarbage("collect")
collectgarbage("stop")
local stopped_before = (collectgarbage("isrunning") == false)

local weak = setmetatable({}, { __mode = "v" })
do
  for i = 1, 16 do
    weak[i] = { v = i }
  end
end

local completed = false
for _ = 1, 200 do
  if collectgarbage("step", 50) then
    completed = true
    break
  end
end
local running_after_step = collectgarbage("isrunning")
local all_cleared = (next(weak) == nil)

collectgarbage("stop")
local stopped_again = (collectgarbage("isrunning") == false)
collectgarbage("restart")
local running_after_restart = (collectgarbage("isrunning") == true)

return stopped_before, completed, running_after_step, all_cleared, stopped_again, running_after_restart
