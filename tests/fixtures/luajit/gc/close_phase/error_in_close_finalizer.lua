-- ADAPTED from frozen oracle close_phase.error_in_close_finalizer:
-- Uses scoped host userdata constructor __host_new_userdata(true) and close observer __host_record_close.
local u = __host_new_userdata(true)
getmetatable(u).__gc = function()
  __host_record_close("before_close_error")
  error("close_phase_boom")
end
_G.__chj11_err_close_ud = u

return "main_done"
