-- ADAPTED from frozen oracle close_phase.multiple_live_finalizers_on_close:
-- Uses scoped host userdata constructor __host_new_userdata(true) and close observer __host_record_close.
local early_runs = 0

do
  local early = __host_new_userdata(true)
  getmetatable(early).__gc = function()
    early_runs = early_runs + 1
  end
end
collectgarbage("collect")

local u1 = __host_new_userdata(true)
getmetatable(u1).__gc = function()
  __host_record_close("u1")
end
local u2 = __host_new_userdata(true)
getmetatable(u2).__gc = function()
  __host_record_close("u2")
end
_G.__chj11_close_pair = { u1, u2 }

return early_runs, #_G.__chj11_close_pair
