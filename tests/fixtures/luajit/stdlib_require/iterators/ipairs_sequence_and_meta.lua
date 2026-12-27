-- Default ipairs stops at first nil hole; __ipairs metamethod overrides iteration.

local seq = { 10, 20, 30, nil, 50 }
local count = 0
local sum = 0
for i, v in ipairs(seq) do
  count = count + 1
  assert(i == count)
  sum = sum + v
end

local custom = setmetatable({}, {
  __ipairs = function(self)
    local data = { "one", "two" }
    local function iter(_, i)
      i = i + 1
      local v = data[i]
      if v ~= nil then
        return i, v
      end
    end
    return iter, self, 0
  end,
})

local mcount = 0
local mvals = {}
for i, v in ipairs(custom) do
  mcount = mcount + 1
  assert(i == mcount)
  mvals[mcount] = v
end

return count, sum, mcount, table.concat(mvals, ",")
