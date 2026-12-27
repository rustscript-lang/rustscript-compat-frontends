local root = {}
do
  local child = {}
  child[1] = 41.0
  root.child = child
end
local weak = {}
local mode = {}
mode.__mode = 'v'
setmetatable(weak, mode)
do
  local orphan = {}
  orphan.self = orphan
  weak[1] = orphan
end
local fresh = {7.0}
return 9.0
