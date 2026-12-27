-- math.sqrt, math.pow, math.exp, math.log (1-arg and 2-arg 52compat), math.sin, math.cos at exact points.

local sq9 = math.sqrt(9)
local sq0 = math.sqrt(0)
local sq_nan = math.sqrt(-1)
local p = math.pow(2, 10)
local e0 = math.exp(0)
local l1 = math.log(1)
local l8_2 = math.log(8, 2)
local s0 = math.sin(0)
local c0 = math.cos(0)

return sq9, sq0, sq_nan, sq_nan ~= sq_nan, p, e0, l1, l8_2, s0, c0
