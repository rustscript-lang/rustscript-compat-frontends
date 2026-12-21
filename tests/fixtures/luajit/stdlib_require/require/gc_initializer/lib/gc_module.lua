local state = { tag = "gc_child", n = 0 }
local child = { tag = "child", inner = state }
collectgarbage("collect")
local function make()
  state.n = state.n + 1
  local snapshot = { n = state.n, child = child, tag = child.tag }
  collectgarbage("collect")
  return snapshot
end
collectgarbage("collect")
local module = { make = make, state = state, child = child }
collectgarbage("collect")
return module
