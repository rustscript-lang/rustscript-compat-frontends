-- table.insert and table.remove sequence shifts, empty remove, and aliasing across global table shadow.

local ti, tr, tc = table.insert, table.remove, table.concat
table = { shadow = true }

local seq = { "a", "c" }
ti(seq, "d")
ti(seq, 2, "b")
local after_ins = tc(seq, ",")

local popped = tr(seq)
local mid = tr(seq, 2)
local after_rem = tc(seq, ",")

local empty_rem_n = select("#", tr({}))
local empty_rem_v = tr({})

return after_ins, popped, mid, after_rem, #seq, empty_rem_n, empty_rem_v
