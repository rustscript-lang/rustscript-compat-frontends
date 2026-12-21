-- table.maxn and table.move ordinary small cases observed in pinned LuaJIT 52compat.

local holes = { [1] = "a", [2] = "b", [4] = "d", [9] = "i" }
local src = { "a", "b", "c", "d" }
local forward = table.move(src, 1, 3, 2)
local self_src = { 10, 20, 30, 40, 50 }
local backward = table.move(self_src, 2, 4, 1)
local other = table.move({ 7, 8 }, 1, 2, 1, { 0, 0 })

return table.maxn(holes),
  forward[1], forward[2], forward[3], forward[4],
  backward[1], backward[2], backward[3], backward[4], backward[5],
  other[1], other[2],
  rawequal(forward, src), rawequal(backward, self_src)
