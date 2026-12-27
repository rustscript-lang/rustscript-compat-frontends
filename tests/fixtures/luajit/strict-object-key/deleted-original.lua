local owner = {}
local original = {}
local other = {}
local absent = {}
owner[original] = "original-value"
owner[other] = "other-value"
owner[original] = nil
return rawget(owner, original)
