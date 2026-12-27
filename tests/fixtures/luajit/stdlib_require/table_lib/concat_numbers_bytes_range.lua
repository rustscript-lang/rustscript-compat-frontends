-- table.concat with strings, numbers, raw binary bytes (NUL and 0xff), sub-ranges, and empty range.

local s1 = table.concat({ "a", "b", "c" })
local s2 = table.concat({ 1, 2.5, "x" }, "-")
local bin = table.concat({ "\0", "\255", "a" }, "\0")
local sub = table.concat({ "a", "b", "c", "d" }, ",", 2, 3)
local empty = table.concat({ "a", "b" }, ",", 3, 2)

assert(#bin == 5)
return s1, s2, bin, sub, empty
