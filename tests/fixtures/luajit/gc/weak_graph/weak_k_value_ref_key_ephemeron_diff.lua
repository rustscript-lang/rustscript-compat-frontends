-- Empirically documents pinned LuaJIT 2.1 non-ephemeron behavior on weak-key tables.
-- When a weak-key table's value references its own key, LuaJIT 2.1 keeps the entry alive (unlike PUC Lua 5.2 ephemerons).
local w_backref = setmetatable({}, { __mode = "k" })
local w_self = setmetatable({}, { __mode = "k" })
local w_plain = setmetatable({}, { __mode = "k" })

do
  local k1 = { name = "k1" }
  w_backref[k1] = { back = k1 }

  local k2 = { name = "k2" }
  w_self[k2] = k2

  local k3 = { name = "k3" }
  w_plain[k3] = 123
end

collectgarbage("collect")
collectgarbage("collect")

return next(w_backref) ~= nil, next(w_self) ~= nil, next(w_plain) ~= nil
