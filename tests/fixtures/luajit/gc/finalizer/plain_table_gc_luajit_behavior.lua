-- ADAPTED from frozen oracle finalizer.plain_table_gc_luajit_behavior:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local table_gc_before = 0
local table_gc_after = 0
local ud_gc = 0

do
  local t1 = setmetatable({}, {
    __gc = function()
      table_gc_before = table_gc_before + 1
    end,
  })
  local mt2 = {}
  local t2 = setmetatable({}, mt2)
  mt2.__gc = function()
    table_gc_after = table_gc_after + 1
  end

  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function()
    ud_gc = ud_gc + 1
  end
end

collectgarbage("collect")
collectgarbage("collect")

return table_gc_before, table_gc_after, ud_gc
