_G.counter_init_runs = (_G.counter_init_runs or 0) + 1
local state = { n = 1 }
local function bump(delta)
  state.n = state.n + delta
  return state.n
end
return {
  state = state,
  bump = bump,
}
