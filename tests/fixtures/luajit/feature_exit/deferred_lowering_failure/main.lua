-- Observation 6: Entry compiles and runs even when lib.bad_lower fails in
-- Lowerer::probe_module_cost. Requesting it twice reports a deferred loading
-- error both times without poisoning package.loaded.
local good = require("lib.good")
local ok1, err1 = pcall(require, "lib.bad_lower")
local ok2, err2 = pcall(require, "lib.bad_lower")
local load1 = type(err1) == "string" and string.sub(err1, 1, 21) == "error loading module "
local load2 = type(err2) == "string" and string.sub(err2, 1, 21) == "error loading module "
local same_err = type(err1) == "string" and err1 == err2
return good.tag, good.n, ok1, load1, ok2, load2, same_err, err1
