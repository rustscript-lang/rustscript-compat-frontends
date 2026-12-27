-- Protected require for missing module and failing initializer; preserves error table identity and does not cache failed load.

local ok_miss, err_miss = pcall(require, "lib.does_not_exist")
local miss_is_str = type(err_miss) == "string"

local ok_b1, err_b1 = pcall(require, "lib.boom")
local same_b1 = rawequal(err_b1, _G.last_boom_sentinel)
local loaded_after_b1 = package.loaded["lib.boom"]

local ok_b2, err_b2 = pcall(require, "lib.boom")
local same_b2 = rawequal(err_b2, _G.last_boom_sentinel)
local loaded_after_b2 = package.loaded["lib.boom"]

return ok_miss, miss_is_str, ok_b1, same_b1, loaded_after_b1, ok_b2, same_b2, loaded_after_b2, _G.boom_runs
