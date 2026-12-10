do
  local a = require('pd_fixed_bundle_fixture')
  a[1] = -73.5
end
collectgarbage('collect')
local b = require('pd_fixed_bundle_fixture')
return b[1]
