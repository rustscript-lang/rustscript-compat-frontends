-- `_ENV` reaches the same require/package objects. LuaJIT 5.1/52compat has no
-- `_ENV` global, so this 5.2-style environment case is verified on the product
-- side only.
local lib = _ENV.require("lib.env_leaf")
local pkg = _ENV.package

return lib.tag,
  rawequal(lib, pkg.loaded["lib.env_leaf"]),
  type(_ENV.require),
  type(_ENV.package)
