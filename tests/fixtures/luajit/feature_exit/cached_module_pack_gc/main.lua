-- Observation 3: Two ordinary require requests share one module instance.
-- A module closure produces an earlier temporary table argument with no other
-- strong owner while a later argument triggers a full collection. The callee
-- checks original identity/content and returns a multi-value result with exact
-- nil/arity.
local m1 = require("lib.worker")
local m2 = require("lib.worker")
local same_mod = rawequal(m1, m2)
local same_fn = rawequal(m1.make_temp, m2.make_temp)

local weak_obs = setmetatable({}, { __mode = "v" })
local weak_ctrl = setmetatable({}, { __mode = "v" })
do
  local dead = { dead = true }
  weak_ctrl.item = dead
end

local function trigger_gc()
  collectgarbage("collect")
  return weak_ctrl.item == nil
end

local function inspect_and_pack(temp_arg, gc_proved, tail_tag)
  local same_id = rawequal(temp_arg, weak_obs.temp)
  return same_id, nil, temp_arg.tag, temp_arg.payload, temp_arg.seq, gc_proved, tail_tag, nil
end

local packed = table.pack(
  inspect_and_pack(m2.make_temp("ephemeral", weak_obs), trigger_gc(), "tail")
)

collectgarbage("collect")
local temp_reclaimed_after = weak_obs.temp == nil

return same_mod,
  same_fn,
  packed.n,
  packed[1],
  packed[2],
  packed[3],
  packed[4],
  packed[5],
  packed[6],
  packed[7],
  packed[8],
  temp_reclaimed_after
