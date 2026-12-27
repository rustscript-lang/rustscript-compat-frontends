-- pcall captures a guest error as false plus the message.
-- A true status would return "ok"; the chunk returns the guest message.
local function callee()
  error("guest")
end
local ok, message = pcall(callee)
if ok then
  return "ok"
end
return message
