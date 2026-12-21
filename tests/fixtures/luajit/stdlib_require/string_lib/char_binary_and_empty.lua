-- string.char with zero args, binary bytes (NUL..0xff), and out-of-range pcall checks.

local empty = string.char()
local bin = string.char(0, 65, 127, 128, 255)
local ok_neg = pcall(string.char, -1)
local ok_high = pcall(string.char, 256)

assert(#empty == 0)
assert(#bin == 5)
return empty, bin, ok_neg, ok_high
