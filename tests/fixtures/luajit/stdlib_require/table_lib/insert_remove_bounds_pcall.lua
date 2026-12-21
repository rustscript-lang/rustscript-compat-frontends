-- table.insert and table.remove boundary positions observed via pcall in pinned LuaJIT 52compat.

local ok_ins_zero = pcall(table.insert, { 1, 2 }, 0, "x")
local ok_ins_oob = pcall(table.insert, { 1, 2 }, 5, "x")
local ok_rem_zero = pcall(table.remove, { 1, 2 }, 0)
local ok_rem_oob = pcall(table.remove, { 1, 2 }, 5)
local ok_ins_bad_tbl = pcall(table.insert, 123, "x")
local ok_rem_bad_tbl = pcall(table.remove, 123)

return ok_ins_zero, ok_ins_oob, ok_rem_zero, ok_rem_oob, ok_ins_bad_tbl, ok_rem_bad_tbl
