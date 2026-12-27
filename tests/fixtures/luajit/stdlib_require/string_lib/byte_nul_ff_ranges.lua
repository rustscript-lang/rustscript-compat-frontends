-- string.byte with NUL, 0xff, negative indices, out-of-bounds, inverted range, and clamped start.

local s = "\0A\127\128\255"
local b_def = string.byte(s)
local b1, b2, b3, b4, b5 = string.byte(s, 1, -1)
local n1, n2 = string.byte(s, -2, -1)
local oob_n = select("#", string.byte(s, 10, 12))
local inv_n = select("#", string.byte(s, 4, 2))
local c1, c2 = string.byte(s, -100, 2)

return b_def, b1, b2, b3, b4, b5, n1, n2, oob_n, inv_n, c1, c2
