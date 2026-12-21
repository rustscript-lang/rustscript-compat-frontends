-- Verifies portable invariants of collectgarbage("count") without pinning exact allocator KB.
collectgarbage("collect")
local n1 = select("#", collectgarbage("count"))
local c1 = collectgarbage("count")
local c2 = collectgarbage("count")

local t1_ok = (type(c1) == "number" and c1 >= 0 and c1 == c1 and c1 < math.huge)
local t2_ok = (type(c2) == "number" and c2 >= 0 and c2 == c2 and c2 < math.huge)

-- Allocate a modest table batch and verify count remains valid before and after collect.
local holder = {}
for i = 1, 200 do
  holder[i] = { i, i + 1, i + 2 }
end
local c_alloc = collectgarbage("count")
local alloc_ok = (type(c_alloc) == "number" and c_alloc >= 0 and c_alloc == c_alloc and c_alloc < math.huge)
holder = nil
collectgarbage("collect")
local c_post = collectgarbage("count")
local post_ok = (type(c_post) == "number" and c_post >= 0 and c_post == c_post and c_post < math.huge)
local dropped_after_free = (c_post < c_alloc)

return n1, t1_ok, t2_ok, alloc_ok, post_ok, dropped_after_free
