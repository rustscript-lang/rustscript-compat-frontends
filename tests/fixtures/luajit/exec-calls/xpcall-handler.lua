-- xpcall calls the handler with the guest error and returns the handler's
-- result. The handler returns 41, so a chunk result of 41 proves it ran.
local function handler(message)
  return 41
end
local function callee()
  error("guest")
end
local ok, value = xpcall(callee, handler)
if ok then
  return 0
end
return value
