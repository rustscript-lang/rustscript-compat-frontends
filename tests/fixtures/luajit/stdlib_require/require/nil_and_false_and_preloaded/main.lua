-- Observe real LuaJIT package.loaded semantics for nil return, false return, preloaded table, and explicit reset.

local rn1 = require("lib.ret_nil")
local rn2 = require("lib.ret_nil")
local loaded_nil = package.loaded["lib.ret_nil"]

local rf1 = require("lib.ret_false")
local loaded_false_1 = package.loaded["lib.ret_false"]
local rf2 = require("lib.ret_false")
local loaded_false_2 = package.loaded["lib.ret_false"]

local pre = { tag = "preloaded" }
package.loaded["custom.pre"] = pre
local got_pre = require("custom.pre")
local same_pre = rawequal(got_pre, pre)

local s1 = require("lib.side_effect")
package.loaded["lib.side_effect"] = nil
local s2 = require("lib.side_effect")
local diff_after_reset = not rawequal(s1, s2)

return rn1, rn2, loaded_nil, _G.nil_runs, rf1, loaded_false_1, rf2, loaded_false_2, _G.false_runs, same_pre, s1.run, s2.run, diff_after_reset
