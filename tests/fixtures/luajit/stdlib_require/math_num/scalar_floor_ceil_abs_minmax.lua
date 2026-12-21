-- math scalar functions and signed zero / inf boundaries.

local negz = -0.0
local abs_negz = math.abs(negz)
local fl_negz = math.floor(negz)
local cl_neg = math.ceil(-0.5)
local fl_pos = math.floor(3.75)
local fl_neg = math.floor(-3.25)
local cl_pos = math.ceil(3.25)
local mn = math.min(3, -1, 2)
local mx = math.max(3, -1, 2)
local fm1 = math.fmod(7, 3)
local fm2 = math.fmod(-7, 3)
local mi1, mf1 = math.modf(3.75)
local mi2, mf2 = math.modf(-3.75)

return negz, abs_negz, fl_negz, cl_neg, fl_pos, fl_neg, cl_pos, mn, mx, fm1, fm2, mi1, mf1, mi2, mf2, math.huge, -math.huge
