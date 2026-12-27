-- ADAPTED authorized private typed-host-adapter observation (separate from
-- unchanged LuaJIT-source differential execution): combines ordinary require
-- cached module closure, table.sort library callback, explicit host root pin,
-- pin release, and close-phase finalizer semantics on one production VM.
local mod_fn = require("lib.ud_mod")
local same_mod = rawequal(mod_fn, require("lib.ud_mod"))
local weak = setmetatable({}, { __mode = "v" })
local gc_runs = 0
local phase_a_ok = false

do
  local u = __host_new_userdata(true)
  getmetatable(u).__gc = function()
    gc_runs = gc_runs + 1
    __host_record_close("pin_target_gc")
  end
  weak.u = u
  __host_record_close("pin_last")
  weak.dead_a = { 1 }
  local ret_u, arg_gc_ok = mod_fn(u, collectgarbage("collect") == 0 and weak.dead_a == nil)
  local arr = { 2, 1 }
  local cb_ok = true
  table.sort(arr, function(a, b)
    collectgarbage("collect")
    if not rawequal(mod_fn(u, true), weak.u) then
      cb_ok = false
    end
    return a < b
  end)
  phase_a_ok = arg_gc_ok and rawequal(ret_u, weak.u) and cb_ok and arr[1] == 1
end

-- Phase B: no Lua strong reference remains; only the explicit host pin roots u.
weak.dead_b = { 2 }
collectgarbage("collect")
local phase_b_ok = weak.dead_b == nil and type(weak.u) == "userdata" and gc_runs == 0

-- Phase C: release explicit host pin; u has zero strong owners anywhere.
__host_record_close("unpin_last")
collectgarbage("collect")
local phase_c_ok = weak.u == nil and gc_runs == 1
collectgarbage("collect")

-- Phase D: second userdata stays live across Halt for explicit close_vm.
_G.live_close_u = __host_new_userdata(true)
getmetatable(_G.live_close_u).__gc = function()
  __host_record_close("live_pin_close")
end

return same_mod, phase_a_ok, phase_b_ok, phase_c_ok, gc_runs
