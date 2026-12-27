-- Protected require of cyclic modules observes real LuaJIT loop detection and post-failure package.loaded state.

local ok, err = pcall(require, "lib.cyc_a")
local err_is_str = type(err) == "string"
local loaded_a_type = type(package.loaded["lib.cyc_a"])
local loaded_b_type = type(package.loaded["lib.cyc_b"])

return ok, err_is_str, _G.cyc_a_runs, _G.cyc_b_runs, loaded_a_type, loaded_b_type
