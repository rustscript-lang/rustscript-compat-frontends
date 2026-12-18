-- false is falsy, so the right-hand call must not run.
local observed = {}
observed[1] = 0
local function bump()
  observed[1] = observed[1] + 1
end
local kept = false and bump()
return observed[1]
