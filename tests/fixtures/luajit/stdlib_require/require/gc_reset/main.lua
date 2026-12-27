-- Same VM reset fixture: returns the module table, its state table and one
-- snapshot so the product side can inspect typed resources and lifetime.
local m = require("lib.gc_module")
local snap = m.make()
return m, m.state, snap, snap.n, m.state.tag, snap.tag
