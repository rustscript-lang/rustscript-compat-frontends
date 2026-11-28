local owner = {}
local original = {}
local other = {}
local absent = {}
local alias = original
owner[alias] = "original-value"
owner[other] = "other-value"
return rawget(owner, original)
