local GROUPS = {"alpha", "beta", "gamma", "delta"}

local function make_records(n)
  local recs = {}
  for i = 1, n do
    local g = GROUPS[(i % 4) + 1]
    recs[i] = {
      group = string.upper(g),
      key = g .. "-" .. tostring(i),
      value = (i * 7919) % 1000,
      weight = (i % 17) + 1,
    }
  end
  return recs
end

local comparisons = 0
local function by_weight(a, b)
  comparisons = comparisons + 1
  if a.weight == b.weight then
    return a.value < b.value
  end
  return a.weight > b.weight
end

local function run(n)
  local recs = make_records(n)
  table.sort(recs, by_weight)
  local groups = {}
  local total = 0
  for i = 1, n do
    local r = recs[i]
    local g = groups[r.group]
    if g == nil then
      g = {count = 0, sum = 0, first = r.key}
      groups[r.group] = g
    end
    g.count = g.count + 1
    g.sum = g.sum + r.value * r.weight
    total = total + r.value
  end
  local top = recs[1]
  local out = top.key .. "|" .. tostring(groups["ALPHA"].count)
  return total + groups["BETA"].sum + #out
end

local result = run(200)
return comparisons
