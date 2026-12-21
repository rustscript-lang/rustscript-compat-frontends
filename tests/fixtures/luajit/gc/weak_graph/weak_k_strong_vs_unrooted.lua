-- Verifies __mode="k" retains strong-rooted and primitive keys while clearing unrooted table keys.
local weak = setmetatable({}, { __mode = "k" })
local strong_key = { id = "keep" }
weak[strong_key] = 101
weak[42] = 202
do
  local dead_key = { id = "drop" }
  weak[dead_key] = 303
end

collectgarbage("collect")
collectgarbage("collect")

local count = 0
local saw_strong = false
local saw_num = false
for k, v in next, weak do
  count = count + 1
  if rawequal(k, strong_key) and v == 101 then
    saw_strong = true
  elseif k == 42 and v == 202 then
    saw_num = true
  end
end

return count, saw_strong, saw_num, rawget(weak, strong_key), rawget(weak, 42)
