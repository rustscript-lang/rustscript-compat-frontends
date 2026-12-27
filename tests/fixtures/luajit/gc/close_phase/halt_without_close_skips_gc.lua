-- ADAPTED from frozen oracle close_phase.os_exit_default_skips_gc:
-- Host halts without invoking LuaCollection::close_vm(vm) instead of os.exit(0).
local u = __host_new_userdata(true)
getmetatable(u).__gc = function()
  __host_record_close("should_not_appear")
end
_G.__chj11_exit_noclose_ud = u
