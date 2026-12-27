local a = require('cross_module_cache')
a[1] = 19
local b = require('cross_module_cache')
return b[1]
