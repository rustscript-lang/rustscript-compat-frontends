-- table.pack preserves exact argument count in .n including leading, middle, and trailing nils.

local p0 = table.pack()
local p5 = table.pack(nil, 10, nil, false, nil)

assert(p0.n == 0)
assert(p5.n == 5)
assert(p5[1] == nil and p5[2] == 10 and p5[3] == nil and p5[4] == false and p5[5] == nil)

return p0.n, p5.n, p5[1], p5[2], p5[3], p5[4], p5[5]
