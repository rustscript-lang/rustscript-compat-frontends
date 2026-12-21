-- The standard global table reaches the same `require` and `package` objects,
-- including a dynamic key. No literal `require` or `package` name is loaded.
local holder = _G
local name = "req" .. "uire"
local fn = holder[name]
local lib = fn("lib.env_leaf")
local pkg = holder.package

return lib.tag,
  rawequal(lib, pkg.loaded["lib.env_leaf"]),
  type(fn),
  type(holder.package),
  rawequal(fn, holder.require)
