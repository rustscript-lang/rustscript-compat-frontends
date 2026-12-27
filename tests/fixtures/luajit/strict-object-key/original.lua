local owner = {}
local original = {}
local other = {}
local absent = {}
owner[original] = "original-value"
owner[other] = "other-value"
return rawget(owner, original)
