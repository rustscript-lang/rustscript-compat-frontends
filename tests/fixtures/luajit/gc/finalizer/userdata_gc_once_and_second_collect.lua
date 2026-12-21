-- ADAPTED from frozen oracle finalizer.userdata_gc_once_and_second_collect:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local dead_runs = 0
local live_runs = 0

local live_u = __host_new_userdata(true)
getmetatable(live_u).__gc = function()
  live_runs = live_runs + 1
end

do
  local dead_u = __host_new_userdata(true)
  getmetatable(dead_u).__gc = function(self)
    if type(self) == "userdata" then
      dead_runs = dead_runs + 1
    end
  end
end

collectgarbage("collect")
local after_first = dead_runs
collectgarbage("collect")
local after_second = dead_runs

local live_type = type(live_u)
return after_first, after_second, live_runs, live_type
