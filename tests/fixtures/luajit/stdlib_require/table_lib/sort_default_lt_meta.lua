-- Default table.sort follows the ordinary `<` order, including applicable
-- __lt callbacks; the comparison operators use __lt/__le with the pinned
-- fallback direction.

local function rank_lt(a, b)
  return a.rank < b.rank
end
local function rank_le(a, b)
  return a.rank <= b.rank
end
local lt_mt = { __lt = rank_lt }
local le_mt = { __le = rank_le }

local function mk(name, rank, mt)
  local h = { name = name, rank = rank }
  return setmetatable(h, mt)
end

local items = { mk("c", 3, lt_mt), mk("a", 1, lt_mt), mk("b", 2, lt_mt), mk("d", 4, lt_mt) }
table.sort(items)
local names = items[1].name .. items[2].name .. items[3].name .. items[4].name

local x = mk("x", 1, lt_mt)
local y = mk("y", 2, lt_mt)
local p = mk("p", 1, le_mt)
local q = mk("q", 2, le_mt)

return names,
  x < y,
  y < x,
  x <= y,
  y >= x,
  p <= q,
  q <= p
