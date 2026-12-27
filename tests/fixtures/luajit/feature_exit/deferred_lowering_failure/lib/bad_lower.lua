-- Explicitly out-of-scope LuaJIT cdata integer literal: passes lexer,
-- parser, resolver, and admit_unit, then fails specifically in
-- Lowerer::probe_module_cost (`number literal is not a Lua number: 1LL`).
local value = 1LL
return { value = value }
