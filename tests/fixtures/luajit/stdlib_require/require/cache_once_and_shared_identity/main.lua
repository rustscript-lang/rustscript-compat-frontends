-- Same-name require initializes once and shares original table/closure identity and mutations across modules.

local m1 = require("lib.counter")
local a = require("lib.consumer_a")
local b = require("lib.consumer_b")
local m2 = require("lib.counter")

local same_m1_m2 = rawequal(m1, m2)
local same_m1_a = rawequal(m1, a.ref)
local same_m1_b = rawequal(m1, b.ref)
local same_fn = rawequal(m1.bump, a.fn) and rawequal(m1.bump, b.fn)
local same_loaded = rawequal(m1, package.loaded["lib.counter"])

return _G.counter_init_runs, m1.state.n, same_m1_m2, same_m1_a, same_m1_b, same_fn, same_loaded
