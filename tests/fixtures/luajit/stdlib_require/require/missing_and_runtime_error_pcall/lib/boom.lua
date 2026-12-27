_G.boom_runs = (_G.boom_runs or 0) + 1
_G.last_boom_sentinel = { tag = "mod_boom", run = _G.boom_runs }
error(_G.last_boom_sentinel)
