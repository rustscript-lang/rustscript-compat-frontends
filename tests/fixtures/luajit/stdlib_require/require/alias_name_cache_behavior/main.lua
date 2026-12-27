-- Observe real LuaJIT cache behavior when two different request strings resolve to the same file.

local m_dot = require("lib.mod")
local m_slash = require("lib/mod")

local same_obj = rawequal(m_dot, m_slash)
local has_dot = package.loaded["lib.mod"] ~= nil
local has_slash = package.loaded["lib/mod"] ~= nil

return _G.mod_runs, m_dot.run, m_slash.run, same_obj, has_dot, has_slash
