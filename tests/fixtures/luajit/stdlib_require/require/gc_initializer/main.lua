-- The module initializer forces a full GC while it owns its local state, and the
-- returned module keeps a closure over a table/child pair. Repeated require and
-- post-GC calls must observe one identity and the original data.
local m = require("lib.gc_module")
collectgarbage("collect")
local same_module = rawequal(m, require("lib.gc_module"))
local fn2 = require("lib.gc_module").make
local same_fn = rawequal(m.make, fn2)
local first = m.make()
collectgarbage("collect")
local second = fn2()
local same_child = rawequal(first.child, second.child)
local same_state = rawequal(first.child, m.state)

collectgarbage("collect")
return same_module,
  same_fn,
  first.n,
  second.n,
  first.tag,
  second.tag,
  same_child,
  same_state,
  m.state.tag
