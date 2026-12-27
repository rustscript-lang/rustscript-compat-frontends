-- ADAPTED from frozen oracle close_phase.os_exit_close_true_runs_gc:
-- Host invokes explicit LuaCollection::close_vm(vm) instead of os.exit(0, true).
local u = __host_new_userdata(true)
getmetatable(u).__gc = function()
  __host_record_close("os_exit_close_true")
end
_G.__chj11_exit_close_ud = u
