-- Two published userdata A and B share the table receiver's raw `__call`.
-- The first finalizer (target, for A) rewrites that raw edge to the real
-- `alternate` closure before it returns; the second finalizer (alternate, for
-- B) must be reached through the parent continuation's own second dynamic
-- call, not through any marker or the first call site.
--
-- The fixture itself does not name the private `produce`, `admit`, `commit`,
-- `retire`, `sweep`, `swap_inside` or `collect_b` imports: the plugin inserts
-- them into the real lowered IR. `parent` deliberately has two separate
-- dynamic CallValue(2) calls so each has its own instruction position and
-- return continuation in the same parent frame. There is no `if`.

local function target(recv, ud)
  mark("target-enter")
  return true
end

local function alternate(recv, ud)
  mark("alternate-enter")
  return true
end

local function other_resource(recv, ud)
  mark("other-enter")
  return true
end

local function first(recv)
  return true
end

local function single(recv)
  return true
end

local function parent(cb, first, second, single, other, recv, arg2, wrong, mode)
  mark("parent-enter")
  local ignored = note(mode, cb, first, second, single, other)
  cb(recv, arg2)
  mark("parent-after")
  cb(recv, wrong)
  mark("parent-after-b")
  return true
end

local mode = mark("chunk-mode")
local recv = tick("recv")
local ud = fault()
local selected = parent(target, first, alternate, single, other_resource, recv, ud, ud, mode)
mark("done")
return selected, recv
