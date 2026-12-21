-- Exercises write barrier by mutating live parent table and closure upvalues mid-incremental GC.
collectgarbage("collect")

local root = { children = {} }
local weak_dead = setmetatable({}, { __mode = "v" })
local weak_live = setmetatable({}, { __mode = "v" })

-- Advance incremental GC while attaching newly allocated children to already-existing root.
for i = 1, 24 do
  collectgarbage("step", 0)
  local child = { id = i, nested = { v = i * 10 } }
  root.children[i] = child
  weak_live[i] = child
  weak_dead[i] = { dead = i }
end

-- Complete two full cycles via bounded steps.
local cycles = 0
for _ = 1, 500 do
  if collectgarbage("step", 10) then
    cycles = cycles + 1
    if cycles >= 2 then
      break
    end
  end
end

local live_ok = true
for i = 1, 24 do
  local c = root.children[i]
  if not c or c.id ~= i or c.nested.v ~= i * 10 or not rawequal(rawget(weak_live, i), c) then
    live_ok = false
  end
end
local dead_cleared = (next(weak_dead) == nil)

return cycles >= 2, live_ok, dead_cleared
