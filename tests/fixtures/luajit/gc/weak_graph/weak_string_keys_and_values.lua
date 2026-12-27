-- Verifies dynamically constructed strings in k/v/kv weak tables are retained in pinned LuaJIT 2.1,
-- while unrooted table controls in the same tables are reclaimed.
local wk = setmetatable({}, { __mode = "k" })
local wv = setmetatable({}, { __mode = "v" })
local wkv = setmetatable({}, { __mode = "kv" })

do
  local s1 = string.rep("a", 40) .. "_k"
  local s2 = string.rep("b", 40) .. "_v"
  local s3 = string.rep("c", 40) .. "_kv"
  wk[s1] = 1
  wv[1] = s2
  wkv[s3] = s3

  -- Unrooted table controls in the same weak tables.
  wk[{}] = 2
  wv[2] = {}
  wkv[{}] = {}
end

collectgarbage("collect")
collectgarbage("collect")

local wk_count, wv_count, wkv_count = 0, 0, 0
local wk_str_ok, wv_str_ok, wkv_str_ok = false, false, false
for k, v in next, wk do
  wk_count = wk_count + 1
  if type(k) == "string" and v == 1 then
    wk_str_ok = true
  end
end
for k, v in next, wv do
  wv_count = wv_count + 1
  if k == 1 and type(v) == "string" then
    wv_str_ok = true
  end
end
for k, v in next, wkv do
  wkv_count = wkv_count + 1
  if type(k) == "string" and type(v) == "string" and k == v then
    wkv_str_ok = true
  end
end

return wk_count, wk_str_ok, wv_count, wv_str_ok, wkv_count, wkv_str_ok
