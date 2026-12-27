-- ADAPTED from frozen oracle finalizer.multiple_userdata_count_and_set:
-- Replaces LuaJIT host-only newproxy(true) with scoped typed host userdata constructor __host_new_userdata(true).
local total = 0
local seen = {}

do
  for i = 1, 3 do
    local u = __host_new_userdata(true)
    local id = i
    getmetatable(u).__gc = function()
      total = total + 1
      seen[id] = (seen[id] or 0) + 1
    end
  end
end

collectgarbage("collect")
collectgarbage("collect")

return total, seen[1] == 1, seen[2] == 1, seen[3] == 1
