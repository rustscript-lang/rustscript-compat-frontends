-- nil is falsy, so the right-hand call runs once and the field becomes 1.
local observed = {}
observed[1] = 0
local function bump()
  observed[1] = observed[1] + 1
end
local kept = nil or bump()
return observed[1]
