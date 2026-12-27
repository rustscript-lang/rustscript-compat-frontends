-- Default pairs(t) returns (next, t, nil) and iterates unordered set; __pairs metamethod overrides protocol.

local p = { x = 1, y = 2 }
local f, s, init = pairs(p)
local is_next = rawequal(f, next)
local is_same_tbl = rawequal(s, p)

local seen = {}
local pcount = 0
for k, v in pairs(p) do
  assert(seen[k] == nil)
  seen[k] = v
  pcount = pcount + 1
end
assert(pcount == 2 and seen.x == 1 and seen.y == 2)

local keys = { "k1", "k2", "k3" }
local vals = { k1 = 10, k2 = 20, k3 = 30 }
local mt_obj = setmetatable({}, {
  __pairs = function(self)
    local i = 0
    local function iter(_, _)
      i = i + 1
      local k = keys[i]
      if k == nil then
        return nil
      end
      return k, vals[k]
    end
    return iter, self, nil
  end,
})

local order = {}
local total = 0
for k, v in pairs(mt_obj) do
  order[#order + 1] = k
  total = total + v
end

return is_next, is_same_tbl, init, pcount, total, table.concat(order, ",")
