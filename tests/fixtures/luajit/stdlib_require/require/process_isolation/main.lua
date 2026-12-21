-- Executed in two independent processes to prove per-process/per-VM package.loaded and global isolation.

local pre_marker = _G.process_marker
local m = require("lib.shared_state")
local initial_count = m.count
m.count = 99
_G.process_marker = "mutated"
local m2 = require("lib.shared_state")

return pre_marker, initial_count, m2.count, rawequal(m, m2), _G.state_init_runs, _G.process_marker
