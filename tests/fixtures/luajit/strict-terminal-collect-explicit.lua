collectgarbage('stop')
do
  local weak = {}
  local mode = {}
  mode.__mode = 'v'
  setmetatable(weak, mode)
  local held = {}
  weak[1] = held
  do
    local orphan = {}
    orphan.self = orphan
    weak[2] = orphan
  end
end
return collectgarbage('collect')
