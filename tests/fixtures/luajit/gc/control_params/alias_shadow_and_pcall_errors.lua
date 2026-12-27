-- Verifies local aliasing of collectgarbage across global shadowing and pcall error paths.
local cg = collectgarbage
local orig = _G.collectgarbage
_G.collectgarbage = function()
  return "shadowed"
end

local shadow_res = collectgarbage("isrunning")
local alias_run = cg("isrunning")
local alias_default = cg()
local ok_nil, res_nil = pcall(cg, nil)
local ok_bogus, err_bogus = pcall(cg, "bogus_opt")
local ok_num, err_num = pcall(cg, 123)
local ok_tbl, err_tbl = pcall(cg, {})
local ok_step_str, err_step_str = pcall(cg, "step", "abc")

_G.collectgarbage = orig

return shadow_res,
       alias_run,
       alias_default,
       ok_nil,
       res_nil,
       ok_bogus,
       type(err_bogus) == "string",
       ok_num,
       type(err_num) == "string",
       ok_tbl,
       type(err_tbl) == "string",
       ok_step_str,
       type(err_step_str) == "string"
