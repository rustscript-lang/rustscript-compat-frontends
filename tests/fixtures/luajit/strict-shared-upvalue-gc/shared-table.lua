local keep = {}
keep[1] = 7
local observed = 0
do
  local get, set
  do
    local held = {}
    held[1] = 11
    held.self = held
    get = function(k)
      do
        local junk = {}
        junk.self = junk
      end
      collectgarbage("collect")  -- G3
      return held
    end
    set = function(replacement)
      held = replacement
    end
  end
  do
    local orphan = {}
    orphan.self = orphan
  end
  collectgarbage("collect")  -- G1
  do
    local next_table = {}
    next_table[1] = 35
    next_table.self = next_table
    set(next_table)
  end
  set = nil
  collectgarbage("collect")  -- G2
  local result = get(keep)
  observed = result[1]
end
collectgarbage("collect")  -- G4
local control = keep[1]
return observed + control
