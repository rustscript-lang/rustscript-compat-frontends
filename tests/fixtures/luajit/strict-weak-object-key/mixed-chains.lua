local owner = {}
local mode = {}
mode.__mode = 'k'
setmetatable(owner, mode)

-- Each observer has one weak value and adds no strong path to the object.
local watch_mode = {}
watch_mode.__mode = 'v'
local chain = {}
local discarded = {}
local delayed = {}
setmetatable(chain, watch_mode)
setmetatable(discarded, watch_mode)
setmetatable(delayed, watch_mode)

local held = {}
owner[held] = 'held'
do
  local key = {}
  local value = {}
  local link = {}
  value.link = link
  link.key = key
  local other = {}
  local payload = {}
  owner[key] = value
  owner[other] = payload
  chain[1] = key
  discarded[1] = other
  delayed[1] = payload
end

collectgarbage('collect')
return next(discarded) == nil
