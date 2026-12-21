-- ADAPTED from frozen oracle close_phase.normal_exit_runs_live_userdata_gc:
-- Uses scoped host userdata constructor __host_new_userdata(true) and close observer __host_record_close.
local ran_before_return = false

local u = __host_new_userdata(true)
getmetatable(u).__gc = function()
  ran_before_return = true
  __host_record_close("live_userdata_gc")
end
_G.__chj11_live_close_ud = u

collectgarbage("collect")
return ran_before_return, type(_G.__chj11_live_close_ud) == "userdata"
