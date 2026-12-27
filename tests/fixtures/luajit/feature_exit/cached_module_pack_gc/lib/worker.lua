local made = 0

local function make_temp(tag, weak_obs)
  made = made + 1
  local t = { tag = tag, payload = 77, seq = made }
  weak_obs.temp = t
  return t
end

return {
  make_temp = make_temp,
}
