-- Multi-file require resolving lib/*.lua, nested/init.lua, and transitive nested/leaf.lua.

local mh = require("lib.math_helper")
local pkg = require("nested")

return mh.add(10, 20), pkg.kind, pkg.leaf_tag, pkg.leaf_val
