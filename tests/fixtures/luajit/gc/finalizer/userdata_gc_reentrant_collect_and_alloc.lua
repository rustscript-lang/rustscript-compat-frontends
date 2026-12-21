-- ADAPTED from frozen oracle finalizer.userdata_gc_reentrant_collect_and_alloc:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local ran = 0
local inner_collect_ok = false
local inner_count_ok = false
local inner_alloc_ok = false

do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function()
    ran = ran + 1
    local batch = {}
    for i = 1, 20 do
      batch[i] = { i, i * 3 }
    end
    inner_alloc_ok = (#batch == 20 and batch[20][2] == 60)
    local ok_col = pcall(collectgarbage, "collect")
    local ok_cnt, cnt = pcall(collectgarbage, "count")
    inner_collect_ok = ok_col
    inner_count_ok = (ok_cnt and type(cnt) == "number" and cnt >= 0)
  end
end

collectgarbage("collect")
return ran, inner_alloc_ok, inner_collect_ok, inner_count_ok
