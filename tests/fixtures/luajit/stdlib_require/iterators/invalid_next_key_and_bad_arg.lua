-- Error handling for next/pairs/ipairs via pcall, including __pairs error object identity.

local ok_badkey = pcall(next, { a = 1 }, "nonexistent")
local ok_nontbl = pcall(next, 42)
local ok_pairs_noarg = pcall(pairs)
local ok_ipairs_noarg = pcall(ipairs)

local sentinel = { kind = "pairs_boom" }
local mt_obj = setmetatable({}, {
  __pairs = function()
    error(sentinel)
  end,
})
local ok_meta, err_meta = pcall(pairs, mt_obj)

return ok_badkey, ok_nontbl, ok_pairs_noarg, ok_ipairs_noarg, ok_meta, rawequal(err_meta, sentinel)
