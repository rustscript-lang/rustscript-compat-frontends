-- ADAPTED from frozen oracle finalizer.userdata_gc_error_pcall_and_unprotected:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local ran_pcall = 0
local ran_unprot = 0

do
  local u1 = __host_new_userdata(true)
  getmetatable(u1).__gc = function()
    ran_pcall = ran_pcall + 1
    error("gc_pcall_boom")
  end
end
local ok_pcall, res_pcall = pcall(collectgarbage, "collect")

do
  local u2 = __host_new_userdata(true)
  getmetatable(u2).__gc = function()
    ran_unprot = ran_unprot + 1
    error("gc_unprot_boom")
  end
end
local res_unprot = collectgarbage("collect")
local continued_after_unprot = true

return ran_pcall, ok_pcall, res_pcall, ran_unprot, res_unprot, continued_after_unprot
