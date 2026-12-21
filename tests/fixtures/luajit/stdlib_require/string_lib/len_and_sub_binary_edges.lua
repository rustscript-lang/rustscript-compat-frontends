-- string.len, string.sub, and basic binary-safe string helpers (upper/lower/reverse/rep) with NUL and 0xff.

local s = "\0abc\255\0"
local l1 = string.len(s)
local l0 = string.len("")
local sub_first = string.sub(s, 1, 1)
local sub_tail = string.sub(s, -2, -1)
local sub_inv = string.sub(s, 5, 2)
local sub_oob = string.sub(s, 100)
local sub_clamp = string.sub(s, -100, 2)
local sub_meth = s:sub(2, 4)
local up = string.upper("aB\0c")
local lo = string.lower("Ab\0C")
local rev = string.reverse("\0ab\255")
local rep = string.rep("ab\0", 2)

return l1, l0, sub_first, sub_tail, sub_inv, sub_oob, sub_clamp, sub_meth, up, lo, rev, rep
