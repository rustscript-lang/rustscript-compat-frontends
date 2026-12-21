-- Verifies return types of collectgarbage("step") with omitted, 0, small, and large arguments.
collectgarbage("collect")
local s_omit = collectgarbage("step")
local s_zero = collectgarbage("step", 0)
local s_small = collectgarbage("step", 1)
local s_large = collectgarbage("step", 1000)
local col_ret = collectgarbage()

return type(s_omit) == "boolean",
       type(s_zero) == "boolean",
       type(s_small) == "boolean",
       type(s_large) == "boolean",
       col_ret
