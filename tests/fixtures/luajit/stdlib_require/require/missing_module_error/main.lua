-- Unprotected require of a missing module raises a runtime error.

local present = require("lib.present")
assert(present.ok == true)
require("lib.no_such_module")
