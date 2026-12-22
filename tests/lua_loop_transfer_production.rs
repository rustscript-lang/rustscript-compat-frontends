//! Production Lua loop transfer semantics and root-retirement regressions.
//!
//! Executes real `.lua` files through `strict_lua_compile_options`, Core
//! compilation, and the single product `Vm` + `ExecutionScope`-owned `LuaHeap`.
//! Compares observable side effects, loop advancement, and multi-value return
//! widths directly against the pinned LuaJIT oracle (`-joff`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts, strict_lua_compile_options};
use vm::{HostFunctionRegistry, Value, Vm, VmStatus, compile_source_file_with_options};

const PINNED_ORACLE: &str =
    "/mnt/TEMP/workspace/rustscript-lua/cache/oracle-luajit-96f7b29/LuaJIT/src/luajit";

fn lease_tmp() -> PathBuf {
    std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

fn oracle_path() -> PathBuf {
    if let Ok(raw) = std::env::var("LUAJIT_ORACLE") {
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
    }
    let pinned = PathBuf::from(PINNED_ORACLE);
    assert!(
        pinned.is_file(),
        "pinned LuaJIT oracle not found at {} and LUAJIT_ORACLE is unset",
        pinned.display()
    );
    pinned
}

#[derive(Clone, Debug, PartialEq)]
enum Scalar {
    Nil,
    Bool(bool),
    Number(u64),
    Bytes(Vec<u8>),
}

fn write_case(dir: &Path, label: &str, source: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("create matrix dir");
    let path = dir.join(format!("{label}.lua"));
    fs::write(&path, source).unwrap_or_else(|err| panic!("{label}: write: {err}"));
    path
}

fn run_oracle(dir: &Path, source_path: &Path) -> Vec<Scalar> {
    let wrapper = dir.join("oracle_multi_wrap.lua");
    fs::write(
        &wrapper,
        r##"
local src = arg[1]
local chunk, err = loadfile(src)
if not chunk then
  io.stderr:write(tostring(err), "\n")
  os.exit(2)
end
local function pack(...)
  return { n = select("#", ...), ... }
end
local res = pack(pcall(chunk))
if not res[1] then
  io.stderr:write(tostring(res[2]), "\n")
  os.exit(3)
end
local count = res.n - 1
io.write("COUNT\t", tostring(count), "\n")
for i = 2, res.n do
  local v = res[i]
  local t = type(v)
  if t == "nil" then
    io.write("nil\n")
  elseif t == "boolean" then
    io.write(v and "bool\ttrue\n" or "bool\tfalse\n")
  elseif t == "number" then
    if v ~= v then
      io.write("nan\n")
    elseif v == 0 and 1 / v < 0 then
      io.write("negzero\n")
    else
      io.write("number\t", string.format("%a", v), "\n")
    end
  elseif t == "string" then
    io.write("string\t", tostring(#v), "\t")
    for j = 1, #v do
      io.write(string.format("%02x", string.byte(v, j)))
    end
    io.write("\n")
  else
    io.stderr:write("unsupported oracle return type: ", t, "\n")
    os.exit(4)
  end
end
"##,
    )
    .expect("write oracle wrapper");
    let output = Command::new(oracle_path())
        .arg("-joff")
        .arg(&wrapper)
        .arg(source_path)
        .env("LUA_PATH", "")
        .env("LUA_CPATH", "")
        .output()
        .expect("invoke pinned luajit oracle");
    assert!(
        output.status.success(),
        "oracle failed on {}: status={:?} stderr={}",
        source_path.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let header = lines.next().expect("oracle count header");
    let expected_len: usize = header
        .strip_prefix("COUNT\t")
        .expect("COUNT prefix")
        .parse()
        .expect("parse count");
    let mut out = Vec::with_capacity(expected_len);
    for line in lines {
        if line == "nil" {
            out.push(Scalar::Nil);
        } else if let Some(rest) = line.strip_prefix("bool\t") {
            out.push(Scalar::Bool(rest == "true"));
        } else if line == "nan" {
            out.push(Scalar::Number(f64::NAN.to_bits()));
        } else if line == "negzero" {
            out.push(Scalar::Number((-0.0f64).to_bits()));
        } else if let Some(rest) = line.strip_prefix("number\t") {
            out.push(Scalar::Number(parse_lua_hex_float(rest).to_bits()));
        } else if let Some(rest) = line.strip_prefix("string\t") {
            let (len_s, hex) = rest.split_once('\t').expect("string fields");
            let len: usize = len_s.parse().expect("string len");
            let mut bytes = Vec::with_capacity(len);
            let raw = hex.as_bytes();
            let mut idx = 0;
            while idx + 1 < raw.len() {
                let pair = std::str::from_utf8(&raw[idx..idx + 2]).expect("hex utf8");
                bytes.push(u8::from_str_radix(pair, 16).expect("hex byte"));
                idx += 2;
            }
            assert_eq!(bytes.len(), len);
            out.push(Scalar::Bytes(bytes));
        } else {
            panic!("unexpected oracle line: {line:?}");
        }
    }
    assert_eq!(out.len(), expected_len, "oracle result width mismatch");
    out
}

fn parse_lua_hex_float(text: &str) -> f64 {
    let negative = text.starts_with('-');
    let body = text.trim_start_matches(['+', '-']);
    if let Some(rest) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        let (coeff, exp) = rest.split_once('p').unwrap_or((rest, "0"));
        let (whole, frac) = coeff.split_once('.').unwrap_or((coeff, ""));
        let mut magnitude = if whole.is_empty() {
            0.0
        } else {
            u64::from_str_radix(whole, 16).unwrap_or(0) as f64
        };
        let mut place = 1.0 / 16.0;
        for ch in frac.chars() {
            magnitude += ch.to_digit(16).unwrap_or(0) as f64 * place;
            place /= 16.0;
        }
        let power: i32 = exp.parse().unwrap_or(0);
        let value = magnitude * 2f64.powi(power);
        if negative { -value } else { value }
    } else {
        body.parse::<f64>().unwrap_or(f64::NAN)
    }
}

fn run_production_file(path: &Path) -> Vec<Scalar> {
    let compiled = compile_source_file_with_options(
        path,
        strict_lua_compile_options().expect("strict options"),
    )
    .unwrap_or_else(|error| {
        panic!(
            "{} failed to compile through SourcePlugin: {error}",
            path.display()
        )
    });
    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register lua hosts");
    let mut vm = Vm::new(compiled.program);
    let imports = vm.program().imports.clone();
    let schemas = vm.program().host_import_schemas().to_vec();
    let plan = registry
        .prepare_shared_plan_with_schemas(&imports, &schemas)
        .unwrap_or_else(|error| panic!("{} exact bind plan: {error}", path.display()));
    registry
        .bind_vm_with_plan(&mut vm, &plan)
        .unwrap_or_else(|error| panic!("{} exact bind: {error}", path.display()));
    let status = LuaCollection::run_vm(&mut vm, None)
        .unwrap_or_else(|error| panic!("{} vm error: {error}", path.display()));
    assert_eq!(status, VmStatus::Halted, "{} must halt", path.display());
    let values = LuaCollection::product_values(&mut vm)
        .unwrap_or_else(|error| panic!("{} product values: {error}", path.display()));
    LuaCollection::close_vm(&mut vm).expect("close_vm");
    values
        .into_iter()
        .map(|value| match value {
            Value::Null => Scalar::Nil,
            Value::Bool(b) => Scalar::Bool(b),
            Value::Int(i) => Scalar::Number((i as f64).to_bits()),
            Value::Float(f) => Scalar::Number(f.to_bits()),
            Value::Bytes(b) => Scalar::Bytes(b.to_vec()),
            other => panic!("{} returned unexpected scalar {other:?}", path.display()),
        })
        .collect()
}

fn loop_transfer_matrix() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "while_conditional_continue_original",
            "local i = 0
local n = 0
while i < 4 do
  i = i + 1
  if i == 2 then
    continue
  end
  n = n + i
end
return n",
        ),
        (
            "while_unconditional_continue",
            "local i = 0
local trace = \"\"
while i < 4 do
  i = i + 1
  trace = trace .. tostring(i)
  do
    continue
  end
  trace = trace .. \"X\"
end
local j = 0
while j < 3 do
  j = j + 1
  continue
end
return i, j, trace",
        ),
        (
            "while_nested_if_do_continue",
            "local i = 0
local sum = 0
local trace = \"\"
while i < 6 do
  i = i + 1
  do
    if i % 2 == 0 then
      do
        trace = trace .. \"s\" .. tostring(i)
        continue
      end
      trace = trace .. \"BAD1\"
    end
    trace = trace .. \"k\" .. tostring(i)
  end
  sum = sum + i
end
return sum, trace",
        ),
        (
            "while_label_dispatch_continue_break_goto",
            "local i = 0
local sum = 0
local trace = \"\"
while i < 6 do
  i = i + 1
  if i == 2 then
    trace = trace .. \"c2\"
    continue
  end
  if i == 3 then
    trace = trace .. \"g3\"
    goto tail
  end
  if i == 5 then
    trace = trace .. \"b5\"
    break
  end
  sum = sum + i * 10
  ::tail::
  sum = sum + i
  trace = trace .. \"t\" .. tostring(i)
end
return i, sum, trace",
        ),
        (
            "nested_loops_inner_continue_and_break",
            "local out = \"\"
local outer = 0
while outer < 3 do
  outer = outer + 1
  local inner = 0
  while inner < 4 do
    inner = inner + 1
    if inner == 2 then
      continue
    end
    if inner == 4 then
      break
    end
    out = out .. tostring(outer) .. \":\" .. tostring(inner) .. \",\"
  end
  if outer == 2 then
    continue
  end
  out = out .. \"E\" .. tostring(outer) .. \";\"
end
return out, outer",
        ),
        (
            "numeric_for_continue_and_break_steps",
            "local pos = 0
local neg = 0
local trace = \"\"
for i = 1, 6 do
  if i == 2 or i == 4 then
    continue
  end
  if i == 6 then
    break
  end
  pos = pos + i
  trace = trace .. tostring(i)
end
for j = 7, 1, -2 do
  if j == 5 then
    continue
  end
  neg = neg + j
  trace = trace .. \"/\" .. tostring(j)
end
return pos, neg, trace",
        ),
        (
            "generic_for_continue_and_break",
            "local arr = {10, 20, 30, 40, 50}
local sum = 0
local trace = \"\"
for idx, val in ipairs(arr) do
  if idx == 2 then
    continue
  end
  if idx == 5 then
    break
  end
  sum = sum + val
  trace = trace .. tostring(idx) .. \"=\" .. tostring(val) .. \",\"
end
local function custom_iter(limit, prev)
  local next_v = prev + 1
  if next_v > limit then return nil end
  return next_v, next_v * 3
end
local csum = 0
for k, v in custom_iter, 5, 0 do
  if k == 3 then
    continue
  end
  csum = csum + v
end
return sum, csum, trace",
        ),
        (
            "repeat_continue_runs_until_and_break_skips_until",
            "local i = 0
local sum = 0
local checks = 0
local function check(cond)
  checks = checks + 1
  return cond
end
repeat
  i = i + 1
  local done = (i >= 4)
  if i == 2 then
    continue
  end
  sum = sum + i
until check(done)
local j = 0
local bchecks = 0
repeat
  j = j + 1
  if j == 2 then
    break
  end
until (function() bchecks = bchecks + 1 return false end)()
return i, sum, checks, j, bchecks",
        ),
        (
            "loop_early_return_multi_value_width",
            "local function f()
  local acc = 0
  for i = 1, 5 do
    if i == 2 then
      continue
    end
    acc = acc + i
    if i == 4 then
      do
        return acc, nil, \"hit\", true
      end
    end
  end
  return 0
end
return f()",
        ),
    ]
}

#[test]
fn production_loop_transfer_matrix_matches_luajit_oracle() {
    let dir = lease_tmp().join("lua-loop-transfer-matrix");
    for (label, source) in loop_transfer_matrix() {
        let path = write_case(&dir, label, source);
        let expected = run_oracle(&dir, &path);
        let actual = run_production_file(&path);
        assert_eq!(actual, expected, "loop transfer mismatch for case {label}");
    }
}

#[test]
fn production_loop_transfer_retires_roots_and_upvalues_under_gc() {
    let dir = lease_tmp().join("lua-loop-transfer-gc");
    let source = r#"
local weak = setmetatable({}, { __mode = "v" })
local kept = { tag = "live" }
weak.kept = kept

-- 1. while loop with nested if/do continue allocates temporaries that must retire.
local i = 0
local closures = {}
while i < 6 do
  i = i + 1
  local iter_val = i * 10
  local temp_outer = { id = i }
  weak["w_outer_" .. tostring(i)] = temp_outer
  if i == 2 or i == 4 then
    do
      local temp_inner = { nested = i }
      weak["w_inner_" .. tostring(i)] = temp_inner
      closures[#closures + 1] = function() return iter_val end
      continue
    end
  end
  closures[#closures + 1] = function() return iter_val + 1 end
end

-- 2. repeat loop with continue must retire repeat-body locals on each iteration.
local r = 0
repeat
  r = r + 1
  local r_temp = { r = r }
  weak["r_" .. tostring(r)] = r_temp
  local r_done = (r >= 4)
  if r == 2 then
    continue
  end
until r_done

-- 3. generic for with continue and break must retire temporaries and iterator handles.
local items = { 1, 2, 3, 4 }
for idx, val in ipairs(items) do
  local g_temp = { idx = idx, val = val }
  weak["g_" .. tostring(idx)] = g_temp
  if idx == 2 then
    continue
  end
  if idx == 3 then
    break
  end
end

-- 4. temporary-object pressure across continued iterations under original quotas.
local p = 0
while p < 200 do
  p = p + 1
  local scratch = { a = p, b = p + 1 }
  if p == 150 then
    weak.pressure = scratch
  end
  if p % 2 == 0 then
    continue
  end
end

collectgarbage("collect")
collectgarbage("collect")

local leaked = 0
for k, _ in pairs(weak) do
  if k ~= "kept" then
    leaked = leaked + 1
  end
end

local csum = 0
for idx = 1, #closures do
  csum = csum + closures[idx]()
end

return leaked, weak.kept == kept, #closures, csum
"#;
    let path = write_case(&dir, "loop_transfer_gc_roots_upvalues", source);
    let expected = run_oracle(&dir, &path);
    let actual = run_production_file(&path);
    assert_eq!(
        actual, expected,
        "GC root/upvalue retirement mismatch vs pinned LuaJIT oracle"
    );
    assert_eq!(
        actual,
        vec![
            Scalar::Number(0.0f64.to_bits()),
            Scalar::Bool(true),
            Scalar::Number(6.0f64.to_bits()),
            Scalar::Number(214.0f64.to_bits()),
        ],
        "expected zero leaked roots and exact per-iteration upvalues"
    );
}
