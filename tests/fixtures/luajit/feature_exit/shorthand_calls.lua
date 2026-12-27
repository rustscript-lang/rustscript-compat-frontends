-- Standard Lua 5.2 shorthand string and table constructor calls across
-- direct/dynamic callees, colon methods, callable tables (__call),
-- multi-value returns, closure capture, GC root preservation, and
-- runtime non-callable error controls.
local trace = {}
local counts = { callee = 0, recv = 0, field = 0, call_mm = 0 }

local function log(tag)
  trace[#trace + 1] = tag
end

-- 1. Direct callee + string shorthands (regular, binary with NUL/0xFF, long)
local function inspect_arg(...)
  local n = select("#", ...)
  local first = ...
  return n, first, nil, "tail"
end

local s_n, s_val, s_nil, s_tail = inspect_arg "hello"
local b_n, b_val = inspect_arg "\0\255a\nb"
local l_n, l_val = inspect_arg [=[line1\n[[keep]]]=]

-- 2. Dynamic callee + string/table shorthands + evaluation order & once-only
local function get_callee(tag)
  counts.callee = counts.callee + 1
  log("callee:" .. tag)
  return function(...)
    local n = select("#", ...)
    local arg = ...
    return n, arg
  end
end

local function field_val(tag, v)
  counts.field = counts.field + 1
  log("field:" .. tag)
  return v
end

local function multi_tail()
  log("multi")
  return 40, nil, 50
end

local ds_n, ds_val = (get_callee("str")) "dyn"
local dt_n, dt_tbl = (get_callee("tbl")) {
  field_val("p1", 10),
  k = field_val("k", 20),
  [field_val("ik", "z")] = field_val("iv", 30),
  multi_tail(),
}
local dt_check = dt_tbl[1] == 10 and dt_tbl.k == 20 and dt_tbl.z == 30
  and dt_tbl[2] == 40 and dt_tbl[3] == nil and dt_tbl[4] == 50

-- Closure capturing an upvalue inside a table-shorthand argument
local captured = 77
local function invoke_cb(box)
  return box.cb(3)
end
local cb_res = invoke_cb {
  cb = function(delta)
    return captured + delta
  end,
}

-- 3. Colon method + string and table shorthands (self prefix, receiver once)
local receiver_obj
receiver_obj = {
  name = "obj",
  take = function(...)
    local n = select("#", ...)
    local self, payload = ...
    return n, rawequal(self, receiver_obj), payload
  end,
}

local function get_receiver(tag)
  counts.recv = counts.recv + 1
  log("recv:" .. tag)
  return receiver_obj
end

local ms_n, ms_self, ms_val = get_receiver("ms"):take "m-str"
local mt_n, mt_self, mt_tbl = get_receiver("mt"):take {
  tag = field_val("mf", "ok"),
  99,
}
local mt_ok = mt_tbl.tag == "ok" and mt_tbl[1] == 99

-- 4. Callable table (__call) + string/table shorthands + dynamic __call timing
local callable_box
callable_box = setmetatable({ tag = "cbox" }, {
  __call = function(...)
    counts.call_mm = counts.call_mm + 1
    local n = select("#", ...)
    local self, payload = ...
    return n, rawequal(self, callable_box), payload
  end,
})

local cs_n, cs_self, cs_val = callable_box "c-str"
local ct_n, ct_self, ct_tbl = callable_box { x = 7, y = 8 }
local ct_sum = ct_tbl.x + ct_tbl.y

local late_mt = {
  __call = function(self, arg)
    return "old:" .. arg.v
  end,
}
local late_callable = setmetatable({}, late_mt)
local late_res = late_callable {
  v = (function()
    late_mt.__call = function(self, arg)
      return "new:" .. arg.v
    end
    return "swapped"
  end)(),
}

-- 5. GC root preservation across table-shorthand constructor
local weak = setmetatable({}, { __mode = "v" })
do
  local dead = { dead = true }
  weak.dead = dead
end

local function make_ephemeral_callee()
  local token = { alive = "callee-ok" }
  weak.callee_token = token
  return function(arg)
    return rawequal(token, weak.callee_token), token.alive, rawequal(arg[1], weak.elem), arg[1].tag, arg[2]
  end
end

local function make_ephemeral_elem()
  local elem = { tag = "elem-ok" }
  weak.elem = elem
  return elem
end

local function trigger_gc()
  collectgarbage("collect")
  return weak.dead == nil
end

local gc_callee_alive, gc_callee_tag, gc_elem_alive, gc_elem_tag, gc_dead_cleared =
  (make_ephemeral_callee()) { make_ephemeral_elem(), trigger_gc() }

collectgarbage("collect")
local gc_released_after = weak.callee_token == nil and weak.elem == nil

-- 6. Runtime non-callable error controls (must not be refused at compile time)
local not_callable = 123
local nc_str_ok, nc_str_err = pcall(function()
  return not_callable "nope"
end)
local nc_tbl_ok, nc_tbl_err = pcall(function()
  return not_callable { 1 }
end)

return s_n, s_val, s_nil, s_tail,
  b_n, #b_val, b_val,
  l_n, l_val,
  ds_n, ds_val,
  dt_n, dt_check,
  cb_res,
  ms_n, ms_self, ms_val,
  mt_n, mt_self, mt_ok,
  cs_n, cs_self, cs_val,
  ct_n, ct_self, ct_sum,
  late_res,
  gc_callee_alive, gc_callee_tag, gc_elem_alive, gc_elem_tag, gc_dead_cleared, gc_released_after,
  nc_str_ok, type(nc_str_err),
  nc_tbl_ok, type(nc_tbl_err),
  counts.callee, counts.recv, counts.field, counts.call_mm,
  table.concat(trace, ",")
