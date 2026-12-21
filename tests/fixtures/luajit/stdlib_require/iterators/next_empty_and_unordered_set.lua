-- next() on empty table and unordered set-coverage iteration over mixed keys (no pinned key order).

local empty_n = select("#", next({}))
local empty_k, empty_v = next({})

local t = { a = 10, b = 20, c = 30, [1] = 100, [2] = 200 }
local seen = {}
local count = 0
local sum = 0
local k, v = next(t)
while k ~= nil do
  assert(seen[k] == nil, "duplicate key from next")
  seen[k] = v
  count = count + 1
  sum = sum + v
  k, v = next(t, k)
end

assert(count == 5)
assert(seen.a == 10 and seen.b == 20 and seen.c == 30)
assert(seen[1] == 100 and seen[2] == 200)
assert(sum == 360)

return empty_n, empty_k, empty_v, count, sum, true
