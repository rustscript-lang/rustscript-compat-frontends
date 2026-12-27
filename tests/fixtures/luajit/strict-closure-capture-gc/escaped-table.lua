local keep = {}
keep[1] = 7
local observed = 0
do
  local f
  do
    local t = {}
    t[1] = 42
    local orphan = {}
    orphan.self = orphan
    f = function(k)
      collectgarbage("collect")
      return t
    end
  end
  collectgarbage("collect")
  local result = f(keep)
  observed = result[1]
end
collectgarbage("collect")
local control = keep[1]
return observed + control
