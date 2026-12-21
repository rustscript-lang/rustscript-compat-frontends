-- table.unpack default range, empty range (0 values), and explicit range preserving nil holes.

local a, b, c = table.unpack({ 10, 20, 30 })
local empty_n = select("#", table.unpack({ 1, 2, 3 }, 3, 2))
local same_as_global = rawequal(table.unpack, unpack)

return a, b, c, empty_n, same_as_global, table.unpack({ 100, nil, 300, nil }, 1, 4)
