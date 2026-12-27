-- Aliasing and shadowing raw* functions; __len error propagation preserves guest error object identity.

local rg, rs, re, rl = rawget, rawset, rawequal, rawlen
rawget = function() return "shadow_rg" end
rawset = function() return "shadow_rs" end
rawequal = function() return "shadow_re" end
rawlen = function() return "shadow_rl" end

local box = {}
rs(box, 1, "v1")
local got = rg(box, 1)
local len_box = rl(box)

local sentinel = { tag = "len_boom" }
local mt_err = setmetatable({ 1, 2, 3 }, {
  __len = function()
    error(sentinel)
  end,
})

local ok_len, err_len = pcall(function()
  return #mt_err
end)
local ok_rl_bad = pcall(rl, 123)
local ok_rg_bad = pcall(rg, 123, "k")

return got, len_box, ok_len, re(err_len, sentinel), ok_rl_bad, ok_rg_bad, rawlen("x")
