-- Runs bounded incremental step loop until cycle completes and verifies weak values are cleared.
collectgarbage("collect")

local weak = setmetatable({}, { __mode = "v" })
local keep = { tag = "alive" }
weak.keep = keep
do
  for i = 1, 32 do
    weak[i] = { idx = i, payload = { i * 2 } }
  end
end

local cycles = 0
local steps = 0
local max_steps = 500
while steps < max_steps do
  steps = steps + 1
  if collectgarbage("step", 1) then
    cycles = cycles + 1
    if cycles >= 2 then
      break
    end
  end
end

local dead_remaining = 0
for i = 1, 32 do
  if rawget(weak, i) ~= nil then
    dead_remaining = dead_remaining + 1
  end
end
local keep_alive = rawequal(rawget(weak, "keep"), keep)

return cycles >= 2, steps <= max_steps, dead_remaining == 0, keep_alive
