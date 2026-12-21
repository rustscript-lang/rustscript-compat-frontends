-- Unprotected require of cyclic modules raises LuaJIT's loop error.

require("lib.cyc_a")
