-- Observation 2: Function produces a fresh receiver with no other strong owner
-- before a later key function performs a real full collection. Exercises
-- function-valued __newindex and __index, backing storage, once-only side
-- effects, receiver identity, and independent dead weak controls.
local backing = {}
local weak_obs = setmetatable({}, { __mode = "v" })
local trace = {}
local recv_calls = 0
local key_calls = 0
local newindex_calls = 0
local index_calls = 0
local write_identity_ok = false
local read_identity_ok = false
local write_dead_cleared = false
local read_dead_cleared = false

local mt = {
  __newindex = function(self, k, v)
    newindex_calls = newindex_calls + 1
    trace[#trace + 1] = "newindex:" .. self.tag .. ":" .. k
    write_identity_ok = rawequal(self, weak_obs.live_recv) and self.tag == "w"
    backing[k] = { owner_tag = self.tag, val = v }
  end,
  __index = function(self, k)
    index_calls = index_calls + 1
    trace[#trace + 1] = "index:" .. self.tag .. ":" .. k
    read_identity_ok = rawequal(self, weak_obs.live_recv) and self.tag == "r"
    local entry = backing[k]
    if entry ~= nil then
      return entry.val
    end
    return nil
  end,
}

local function make_receiver(tag)
  recv_calls = recv_calls + 1
  trace[#trace + 1] = "recv:" .. tag
  local fresh = setmetatable({ tag = tag }, mt)
  weak_obs.live_recv = fresh
  return fresh
end

local function make_key(tag, name, dead_slot)
  key_calls = key_calls + 1
  trace[#trace + 1] = "key:" .. tag
  collectgarbage("collect")
  local cleared = weak_obs[dead_slot] == nil
  if tag == "w" then
    write_dead_cleared = cleared
  else
    read_dead_cleared = cleared
  end
  return name
end

do
  local dead_w = { dead = "w" }
  weak_obs.dead_w = dead_w
end

make_receiver("w")[make_key("w", "alpha", "dead_w")] = 42

do
  local dead_r = { dead = "r" }
  weak_obs.dead_r = dead_r
end

local got = make_receiver("r")[make_key("r", "alpha", "dead_r")]

collectgarbage("collect")
local recv_collected_after = weak_obs.live_recv == nil

return got,
  backing.alpha.owner_tag,
  write_identity_ok,
  read_identity_ok,
  write_dead_cleared,
  read_dead_cleared,
  recv_collected_after,
  recv_calls,
  key_calls,
  newindex_calls,
  index_calls,
  table.concat(trace, ",")
