-- Verifies __mode containing raw NUL (0x00) and 0xff bytes in pinned LuaJIT 2.1.
-- LuaJIT uses C strchr on __mode, so NUL truncates scanning while 0xff does not.
local m_nul_v = "\0v"
local m_v_nul_k = "v\0k"
local m_ff_v = "\255v"
local m_k_ff_v = "k\255v"

local w_nul_v = setmetatable({}, { __mode = m_nul_v })
local w_v_nul_k = setmetatable({}, { __mode = m_v_nul_k })
local w_ff_v = setmetatable({}, { __mode = m_ff_v })
local w_k_ff_v = setmetatable({}, { __mode = m_k_ff_v })

do
  w_nul_v[1] = {}
  w_v_nul_k[{}] = 1
  w_v_nul_k[2] = {}
  w_ff_v[1] = {}
  w_k_ff_v[{}] = 1
  w_k_ff_v[2] = {}
end

collectgarbage("collect")
collectgarbage("collect")

local v_nul_k_key_alive = false
for k, _ in next, w_v_nul_k do
  if type(k) == "table" then
    v_nul_k_key_alive = true
  end
end

return rawget(w_nul_v, 1) ~= nil,
       v_nul_k_key_alive,
       rawget(w_v_nul_k, 2) == nil,
       rawget(w_ff_v, 1) == nil,
       next(w_k_ff_v) == nil,
       m_nul_v,
       m_k_ff_v
