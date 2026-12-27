-- ADAPTED from frozen oracle finalizer.userdata_resurrection_and_drop:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local runs = 0
local saved = nil
local weak = setmetatable({}, { __mode = "v" })

do
  local u = __host_new_userdata(true)
  weak[1] = u
  getmetatable(u).__gc = function(self)
    runs = runs + 1
    if runs == 1 then
      saved = self
    end
  end
end

collectgarbage("collect")
local runs_after_resurrect = runs
local saved_is_ud = (type(saved) == "userdata")
local weak_alive_after_resurrect = rawequal(rawget(weak, 1), saved)

saved = nil
collectgarbage("collect")
collectgarbage("collect")

local runs_after_final_drop = runs
local weak_cleared_after_drop = (rawget(weak, 1) == nil)

return runs_after_resurrect,
       saved_is_ud,
       weak_alive_after_resurrect,
       runs_after_final_drop,
       weak_cleared_after_drop
