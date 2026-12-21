-- Verifies setpause and setstepmul return previous values, handle omitted arg, and restore cleanly.
local p_init = collectgarbage("setpause", 150)
local p_after_150 = collectgarbage("setpause", 300)
local p_after_300 = collectgarbage("setpause")
local p_after_omit = collectgarbage("setpause", p_init)

local m_init = collectgarbage("setstepmul", 250)
local m_after_250 = collectgarbage("setstepmul", 400)
local m_after_400 = collectgarbage("setstepmul")
local m_after_omit = collectgarbage("setstepmul", m_init)

return type(p_init) == "number", p_init, p_after_150, p_after_300, p_after_omit,
       type(m_init) == "number", m_init, m_after_250, m_after_400, m_after_omit
