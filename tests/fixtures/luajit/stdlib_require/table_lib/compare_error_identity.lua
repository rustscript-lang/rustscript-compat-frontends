-- Ordinary `<` on incomparable values keeps the pinned error message, and a
-- failing __lt callback keeps its original guest error object.

local function less(a, b)
  return a < b
end

local function message_tail(err, expected)
  local len = #expected
  return type(err) == "string" and string.sub(err, -len) == expected
end

local no_mt_ok, no_mt_err = pcall(less, {}, {})
local mixed_ok, mixed_err = pcall(less, {}, 1)

local boom_mt = {
  __lt = function()
    error("boom-lt", 0)
  end,
}
local boom = setmetatable({}, boom_mt)
local peer = setmetatable({}, { __lt = function() return true end })
local boom_ok, boom_err = pcall(less, boom, peer)

return no_mt_ok,
  message_tail(no_mt_err, "attempt to compare two table values"),
  mixed_ok,
  message_tail(mixed_err, "attempt to compare table with number"),
  boom_ok,
  tostring(boom_err)
