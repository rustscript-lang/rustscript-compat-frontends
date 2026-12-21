-- Verifies __mode="kv" across all 4 strong/weak key x value combinations using distinct objects.
local weak = setmetatable({}, { __mode = "kv" })

local sk1 = { k = 1 }
local sv1 = { v = 1 }
local sk2 = { k = 2 }
local sv3 = { v = 3 }

weak[sk1] = sv1
weak[10] = sv3
weak[sk2] = 20

do
  local dv_for_sk = { v = "dead" }
  local dk_for_sv = { k = "dead" }
  local dk_both = { k = "dead_both" }
  local dv_both = { v = "dead_both" }
  local sk_only = { k = "sk_only" }
  local sv_only = { v = "sv_only" }
  -- Keep sk_only and sv_only alive in outer locals? No, use dedicated outer locals below.
  weak[dk_for_sv] = sv1
  weak[dk_both] = dv_both
  weak[99] = dv_for_sk
  weak[sk_only] = 777
  weak[88] = sv_only
end

local sk_live = { k = "live_k" }
local sv_live = { v = "live_v" }
do
  local dv_drop = { v = "drop_v" }
  local dk_drop = { k = "drop_k" }
  weak[sk_live] = dv_drop
  weak[dk_drop] = sv_live
end

collectgarbage("collect")
collectgarbage("collect")

local count = 0
for _ in next, weak do
  count = count + 1
end

return rawequal(rawget(weak, sk1), sv1),
       rawequal(rawget(weak, 10), sv3),
       rawget(weak, sk2) == 20,
       rawget(weak, sk_live) == nil,
       rawget(weak, 99) == nil,
       rawget(weak, 88) == nil,
       count
