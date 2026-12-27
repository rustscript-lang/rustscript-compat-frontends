//! Production CLI matrix for general Lua expression and control execution.
//!
//! Sources are generated from operators, operand orders, parentheses, spacing,
//! locals, and types. Nothing here matches one source string to one witness.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn lease_tmp() -> PathBuf {
    std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
}

const PINNED_ORACLE: &str =
    "/mnt/TEMP/workspace/rustscript-lua/cache/oracle-luajit-96f7b29/LuaJIT/src/luajit";

fn oracle_path() -> PathBuf {
    if let Ok(raw) = std::env::var("LUAJIT_ORACLE") {
        if !raw.is_empty() {
            return PathBuf::from(raw);
        }
    }
    let pinned = PathBuf::from(PINNED_ORACLE);
    if pinned.is_file() {
        return pinned;
    }
    if std::env::var_os("LUAJIT_ORACLE_REQUIRED").is_some() {
        panic!("LUAJIT_ORACLE is required for the production expression matrix");
    }
    pinned
}

fn cli() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pd-vm-compat-run"))
}

fn write_source(label: &str, source: &str) -> PathBuf {
    let dir = lease_tmp().join("lua52-expression-matrix");
    fs::create_dir_all(&dir).expect("lease tmp");
    let path = dir.join(format!("{label}.lua"));
    fs::write(&path, source).unwrap_or_else(|error| panic!("{label}: write: {error}"));
    path
}

#[derive(Clone, Debug, PartialEq)]
enum Outcome {
    Number {
        bits: u64,
        negative_zero: bool,
        nan: bool,
    },
    Bool(bool),
    Nil,
    Bytes(Vec<u8>),
    Error,
}

fn oracle_outcome(source_path: &std::path::Path) -> Outcome {
    let oracle = oracle_path();
    let wrapper = lease_tmp()
        .join("lua52-expression-matrix")
        .join("oracle-wrap.lua");
    fs::write(
        &wrapper,
        r#"
local src = arg[1]
local chunk, err = loadfile(src)
if not chunk then
  io.write("error\n")
  return
end
local ok, value = pcall(chunk)
if not ok then
  io.write("error\n")
  return
end
local kind = type(value)
if kind == "number" then
  io.write("number\n")
  io.write(string.format("%a", value), "\n")
  if value == 0 and 1 / value < 0 then
    io.write("negzero\n")
  end
  return
end
if kind == "string" then
  io.write("string\n")
  io.write(tostring(#value), "\n")
  for i = 1, #value do
    io.write(string.format("%02x", string.byte(value, i)))
  end
  io.write("\n")
  return
end
if kind == "boolean" then
  io.write(value and "bool\ntrue\n" or "bool\nfalse\n")
  return
end
if kind == "nil" then
  io.write("nil\n")
  return
end
io.write("error\n")
"#,
    )
    .expect("oracle wrapper");
    let output = Command::new(&oracle)
        .arg("-joff")
        .arg(&wrapper)
        .arg(source_path)
        .env("LUA_PATH", "")
        .env("LUA_CPATH", "")
        .output()
        .unwrap_or_else(|error| panic!("luajit: {error}"));
    parse_oracle(&String::from_utf8_lossy(&output.stdout))
}

fn parse_oracle(text: &str) -> Outcome {
    let mut lines = text.lines();
    match lines.next().unwrap_or("") {
        "error" => Outcome::Error,
        "nil" => Outcome::Nil,
        "bool" => Outcome::Bool(lines.next() == Some("true")),
        "number" => {
            let hex = lines.next().unwrap_or("");
            let negzero = lines.next() == Some("negzero");
            parse_hex_number(hex, negzero)
        }
        "string" => {
            let len: usize = lines.next().unwrap_or("0").parse().unwrap_or(0);
            let hex = lines.next().unwrap_or("");
            let mut bytes = Vec::new();
            let chars: Vec<char> = hex.chars().collect();
            let mut index = 0;
            while index + 1 < chars.len() {
                let pair: String = chars[index..index + 2].iter().collect();
                bytes.push(u8::from_str_radix(&pair, 16).unwrap_or(0));
                index += 2;
            }
            assert_eq!(bytes.len(), len, "oracle string length");
            Outcome::Bytes(bytes)
        }
        other => panic!("oracle line {other:?} in {text:?}"),
    }
}

fn parse_hex_number(hex: &str, negzero: bool) -> Outcome {
    let lower = hex.to_ascii_lowercase();
    if lower.contains("nan") {
        return Outcome::Number {
            bits: f64::NAN.to_bits(),
            negative_zero: false,
            nan: true,
        };
    }
    if lower.contains("inf") {
        let value = if lower.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        return Outcome::Number {
            bits: value.to_bits(),
            negative_zero: false,
            nan: false,
        };
    }
    let value = parse_lua_hex_float(hex);
    Outcome::Number {
        bits: if negzero {
            (-0.0f64).to_bits()
        } else {
            value.to_bits()
        },
        negative_zero: negzero,
        nan: false,
    }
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
        for digit in frac.chars() {
            magnitude += digit.to_digit(16).unwrap_or(0) as f64 * place;
            place /= 16.0;
        }
        let power: i32 = exp.parse().unwrap_or(0);
        let value = magnitude * 2f64.powi(power);
        if negative { -value } else { value }
    } else {
        body.parse::<f64>().unwrap_or(f64::NAN)
    }
}

fn cli_outcome(label: &str, source: &str) -> Outcome {
    let safe: String = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let path = write_source(&safe, source);
    let output = Command::new(cli())
        .arg("--fuel")
        .arg("200000")
        .arg(path)
        .env("TMPDIR", lease_tmp())
        .env("TMP", lease_tmp())
        .env("TEMP", lease_tmp())
        .output()
        .unwrap_or_else(|error| panic!("{label}: cli: {error}"));
    if !output.status.success() {
        return Outcome::Error;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_cli_stack(label, &stdout)
}

fn parse_cli_stack(label: &str, stdout: &str) -> Outcome {
    let line = stdout
        .lines()
        .find(|line| line.starts_with("stack:"))
        .unwrap_or_else(|| panic!("{label}: no stack in {stdout}"));
    let body = line.trim_start_matches("stack:").trim();
    if body.contains("Null") {
        return Outcome::Nil;
    }
    if body.contains("Bool(true)") {
        return Outcome::Bool(true);
    }
    if body.contains("Bool(false)") {
        return Outcome::Bool(false);
    }
    if let Some(start) = body.find("Float(") {
        let rest = &body[start + 6..];
        let end = rest.find(')').unwrap_or(rest.len());
        let token = &rest[..end];
        if token.eq_ignore_ascii_case("NaN") {
            return Outcome::Number {
                bits: f64::NAN.to_bits(),
                negative_zero: false,
                nan: true,
            };
        }
        let value: f64 = token
            .parse()
            .unwrap_or_else(|_| panic!("{label}: float {token}"));
        let negative_zero = value == 0.0 && value.is_sign_negative();
        return Outcome::Number {
            bits: value.to_bits(),
            negative_zero,
            nan: false,
        };
    }
    if let Some(start) = body.find("Bytes(") {
        return Outcome::Bytes(parse_debug_bytes(&body[start..]));
    }
    if body.contains("String(") {
        panic!("{label}: text protocol leaked into the product stack: {line}");
    }
    panic!("{label}: unrecognized stack {line}");
}

fn parse_debug_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut number = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            number.push(ch);
        } else if !number.is_empty() {
            bytes.push(number.parse::<u8>().unwrap_or(0));
            number.clear();
        }
    }
    bytes
}

fn assert_same(label: &str, source: &str) {
    let safe: String = label
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let path = write_source(&safe, source);
    let expected = oracle_outcome(&path);
    let actual = cli_outcome(label, source);
    match (&expected, &actual) {
        (Outcome::Number { nan: true, .. }, Outcome::Number { nan: true, .. }) => {}
        _ => assert_eq!(actual, expected, "{label}\nsource:\n{source}"),
    }
}

fn matrix() -> Vec<(&'static str, String)> {
    let mut cases = Vec::new();
    let pairs = [(1.0, 2.0), (2.0, 1.0), (0.0, -1.0), (-3.5, 0.5), (8.0, 3.0)];
    for (left, right) in pairs {
        for op in ["+", "-", "*", "/", "%", "^"] {
            let plain = format!("return {left} {op} {right}");
            let spaced = format!("return ( {left} ) {op} ( {right} )");
            cases.push((format!("bin-{left}-{op}-{right}"), plain));
            cases.push((format!("paren-{left}-{op}-{right}"), spaced));
        }
        for op in ["==", "~=", "<", ">", "<=", ">="] {
            cases.push((
                format!("cmp-{left}-{op}-{right}"),
                format!("return {left} {op} {right}"),
            ));
        }
    }
    cases.push((
        "add-locals".into(),
        "local a = 1\nlocal b = 2\nreturn a + b".into(),
    ));
    cases.push((
        "add-swap-locals".into(),
        "local a = 2\nlocal b = 1\nreturn b + a".into(),
    ));
    cases.push(("nested".into(), "return ((1 + 2) * (4 - 1)) / 3".into()));
    cases.push(("paren-42".into(), "return (42)".into()));
    cases.push(("neg-42".into(), "return -42".into()));
    cases.push(("one-plus-one".into(), "return 1 + 1".into()));
    cases.push(("ws-add".into(), "return 1+1".into()));
    cases.push(("neg-zero".into(), "return -0".into()));
    cases.push(("div-zero".into(), "return 1 / 0".into()));
    cases.push(("neg-div-zero".into(), "return -1 / 0".into()));
    cases.push(("div-zero-zero".into(), "return 0 / 0".into()));
    cases.push(("mod-zero-zero".into(), "return 0 % 0".into()));
    cases.push(("mod-pos-zero".into(), "return 1 % 0".into()));
    cases.push(("mod-neg-zero".into(), "return -1 % 0".into()));
    for (tag, lhs, rhs) in [
        ("zero-zero", "0", "0"),
        ("pos-zero", "5", "0"),
        ("neg-zero", "-5", "0"),
    ] {
        for (op_tag, op) in [("div", "/"), ("mod", "%")] {
            cases.push((
                format!("dyn-{op_tag}-{tag}"),
                format!("local a, b = {lhs}, {rhs}\nreturn a {op} b"),
            ));
        }
    }
    cases.push((
        "dyn-zero-div-mod-side-effects".into(),
        "local trace = ''\nlocal function l(tag, v) trace = trace .. 'L:' .. tag .. ',' return v end\nlocal function r(tag, v) trace = trace .. 'R:' .. tag .. ',' return v end\nlocal d0 = l('d0', 0) / r('d0', 0)\nlocal dx = l('dx', 7) / r('dx', 0)\nlocal m0 = l('m0', 0) % r('m0', 0)\nlocal mx = l('mx', 7) % r('mx', 0)\nlocal ok = (d0 ~= d0) and (dx == 1 / 0) and (m0 ~= m0) and (mx ~= mx)\nreturn (ok and 'OK:' or 'BAD:') .. trace".into(),
    ));
    cases.push(("nan-le".into(), "local n = 0 / 0\nreturn n <= n".into()));
    cases.push((
        "nan-ge-one".into(),
        "local n = 0 / 0\nreturn n >= 1.0".into(),
    ));
    cases.push((
        "nan-le-one".into(),
        "local n = 0 / 0\nreturn n <= 1.0".into(),
    ));
    cases.push((
        "nan-lt-one".into(),
        "local n = 0 / 0\nreturn n < 1.0".into(),
    ));
    cases.push((
        "nan-gt-one".into(),
        "local n = 0 / 0\nreturn n > 1.0".into(),
    ));
    cases.push((
        "nan-eq-one".into(),
        "local n = 0 / 0\nreturn n == 1.0".into(),
    ));
    cases.push((
        "nan-ne-one".into(),
        "local n = 0 / 0\nreturn n ~= 1.0".into(),
    ));
    cases.push((
        "one-ge-nan".into(),
        "local n = 0 / 0\nreturn 1.0 >= n".into(),
    ));
    cases.push((
        "one-le-nan".into(),
        "local n = 0 / 0\nreturn 1.0 <= n".into(),
    ));
    cases.push(("nan-eq-nan".into(), "local n = 0 / 0\nreturn n == n".into()));
    cases.push(("nan-ne-nan".into(), "local n = 0 / 0\nreturn n ~= n".into()));
    cases.push(("nan-ge-nan".into(), "local n = 0 / 0\nreturn n >= n".into()));
    cases.push((
        "nan-not-gt".into(),
        "local n = 0 / 0\nreturn not (n > n)".into(),
    ));
    cases.push((
        "nan-cmp-side-effects".into(),
        "local trace = ''\nlocal function l(tag, v) trace = trace .. 'L:' .. tag .. ',' return v end\nlocal function r(tag, v) trace = trace .. 'R:' .. tag .. ',' return v end\nlocal n = 0 / 0\nlocal ge = l('ge', n) >= r('ge', 1.0)\nlocal le = l('le', n) <= r('le', 1.0)\nlocal lt = l('lt', n) < r('lt', 1.0)\nlocal gt = l('gt', n) > r('gt', 1.0)\nlocal eq = l('eq', n) == r('eq', n)\nlocal ne = l('ne', n) ~= r('ne', n)\nlocal ok = (not ge) and (not le) and (not lt) and (not gt) and (not eq) and ne\nreturn (ok and 'OK:' or 'BAD:') .. trace".into(),
    ));
    cases.push(("truth-zero".into(), "return 0 and true or false".into()));
    cases.push(("truth-empty".into(), "return \"\" or \"no\"".into()));
    cases.push(("truth-nil".into(), "return nil or \"yes\"".into()));
    cases.push(("truth-false".into(), "return false or \"yes\"".into()));
    cases.push(("and-skip".into(), "return false and (nil + 1)".into()));
    cases.push(("or-skip".into(), "return true or (nil + 1)".into()));
    cases.push(("and-take".into(), "return 1 and (nil + 1)".into()));
    cases.push(("zero-and".into(), "return 0 and (nil + 1)".into()));
    cases.push(("concat".into(), "return \"a\" .. \"b\"".into()));
    cases.push(("concat-num".into(), "return 1 .. 2".into()));
    cases.push((
        "num-string-add".into(),
        "local s = \"3\"\nreturn s + 4".into(),
    ));
    cases.push(("eq-types".into(), "return 1 == \"1\"".into()));
    cases.push(("cmp-swap".into(), "return 2 < 1".into()));
    cases.push(("not-nil".into(), "return not nil".into()));
    cases.push(("not-zero".into(), "return not 0".into()));
    cases.push(("len-bytes".into(), "return #\"ab\"".into()));
    cases.push((
        "scope".into(),
        "local x = 1\ndo\n  local x = 2\nend\nreturn x".into(),
    ));
    cases.push((
        "assign-swap".into(),
        "local a, b = 1, 2\na, b = b, a\nreturn a".into(),
    ));
    cases.push((
        "if-taken".into(),
        "local x = 0\nif 1 == 1 then\n  x = 7\nelse\n  x = 9\nend\nreturn x".into(),
    ));
    cases.push((
        "if-skip".into(),
        "local x = 0\nif false then\n  x = 7\nelse\n  x = 9\nend\nreturn x".into(),
    ));
    cases.push((
        "while-break".into(),
        "local i = 0\nwhile true do\n  i = i + 1\n  if i == 3 then\n    break\n  end\nend\nreturn i".into(),
    ));
    cases.push((
        "while-continue".into(),
        "local i = 0\nlocal n = 0\nwhile i < 4 do\n  i = i + 1\n  if i == 2 then\n    continue\n  end\n  n = n + i\nend\nreturn n".into(),
    ));
    cases.push((
        "repeat".into(),
        "local i = 0\nrepeat\n  i = i + 1\nuntil i == 3\nreturn i".into(),
    ));
    cases.push((
        "numeric-for".into(),
        "local s = 0\nfor i = 1, 3 do\n  s = s + i\nend\nreturn s".into(),
    ));
    cases.push((
        "numeric-for-step".into(),
        "local s = 0\nfor i = 3, 1, -1 do\n  s = s + i\nend\nreturn s".into(),
    ));
    cases.push((
        "early-return".into(),
        "while true do\n  return 5\nend\nreturn 9".into(),
    ));
    cases.push((
        "goto-skip".into(),
        "local x = 1\ngoto done\nx = 2\n::done::\nreturn x".into(),
    ));
    cases.push((
        "goto-loop".into(),
        "local x = 0\nwhile true do\n  x = x + 1\n  if x == 2 then\n    goto done\n  end\nend\n::done::\nreturn x".into(),
    ));
    cases.push(("do-return".into(), "do return 42 end".into()));
    cases.push(("block-goto".into(), "do goto a\n::a::\nreturn 1 end".into()));
    cases.push(("concat-tenths".into(), "return (0.1 + 0.2) .. \"\"".into()));
    cases.push(("string-z".into(), "return \"z\"".into()));
    cases.push(("hex-float".into(), "return 0x1.8p1".into()));
    let mut named = Vec::new();
    for (label, source) in cases {
        named.push((Box::leak(label.into_boxed_str()) as &str, source));
    }
    named
}

#[test]
fn production_cli_matches_luajit_expression_and_control_matrix() {
    let _ = oracle_path();
    for (label, source) in matrix() {
        assert_same(label, &source);
    }
}

#[test]
fn production_disasm_keeps_add_and_branch() {
    use pd_vm_compat_frontends::{LuaCollection, register_lua_hosts};
    use vm::{HostFunctionRegistry, Value, Vm, VmStatus};

    let mut registry = HostFunctionRegistry::empty();
    register_lua_hosts(&mut registry).expect("register Lua hosts");
    for (label, flag, expected) in [("branch-then", true, 9.0), ("branch-else", false, -3.0)] {
        // The table read decides the value of n at runtime; only its numeric
        // type is proved. The sum then selects one of two different results.
        let source = format!(
            "local input = {{{flag}}}\nlocal n = 1\nif input[1] then n = 7 end\nlocal x = n + 2\nif x == 9 then return x else return -x end\n"
        );
        let text = emit_and_disasm(label, &source);
        let (_, starts, _, branches) = parse_disasm_calls_and_branches(&text);
        let opcodes = text
            .lines()
            .filter_map(|line| line.split('\t').nth(2))
            .filter_map(|instruction| instruction.split_whitespace().next());
        assert!(
            opcodes.clone().any(|op| op == "add"),
            "{label}: no scalar add\n{text}"
        );
        assert!(
            opcodes.clone().any(|op| op == "brfalse"),
            "{label}: no conditional branch\n{text}"
        );
        assert!(
            !branches.is_empty() && branches.iter().all(|target| starts.contains(target)),
            "{label}: branch target is not an instruction start\n{text}"
        );

        let artifact = lease_tmp()
            .join("lua52-expression-disasm")
            .join(format!("{label}.vmbc"));
        let bytes = fs::read(artifact).expect("read emitted VMBC");
        let program = vm::vmbc::decode_program(&bytes).expect("decode emitted VMBC");
        let plan = registry
            .prepare_shared_plan_with_schemas(&program.imports, program.host_import_schemas())
            .expect("prepare exact VMBC bind plan");
        let mut vm = Vm::new(program);
        registry
            .bind_vm_with_plan(&mut vm, &plan)
            .expect("bind decoded VMBC");
        assert_eq!(
            LuaCollection::run_vm(&mut vm, None).unwrap(),
            VmStatus::Halted,
            "{label}"
        );
        assert_eq!(
            LuaCollection::product_values(&mut vm).unwrap(),
            [Value::Float(expected)],
            "{label}"
        );
    }
}

fn emit_and_disasm(label: &str, source_text: &str) -> String {
    let dir = lease_tmp().join("lua52-expression-disasm");
    fs::create_dir_all(&dir).expect("disasm dir");
    let source = dir.join(format!("{label}.lua"));
    fs::write(&source, source_text).unwrap();
    let vmbc = dir.join(format!("{label}.vmbc"));
    let emitted = Command::new(cli())
        .arg("--emit-vmbc")
        .arg(&vmbc)
        .arg(&source)
        .output()
        .expect("emit vmbc");
    assert!(
        emitted.status.success(),
        "{label}: emit failed: {}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    let disasm = Command::new(cli())
        .arg("--disasm-vmbc")
        .arg(&vmbc)
        .output()
        .expect("disasm");
    assert!(
        disasm.status.success(),
        "{label}: disasm failed: {}",
        String::from_utf8_lossy(&disasm.stderr)
    );
    format!(
        "{}{}",
        String::from_utf8_lossy(&disasm.stdout),
        String::from_utf8_lossy(&disasm.stderr)
    )
}

fn parse_disasm_calls_and_branches(
    text: &str,
) -> (Vec<String>, Vec<usize>, Vec<usize>, Vec<usize>) {
    let mut imports = Vec::new();
    let mut starts = Vec::new();
    let mut calls = Vec::new();
    let mut branches = Vec::new();
    let mut in_imports = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("imports (") {
            in_imports = true;
            continue;
        }
        if trimmed.starts_with("code (") {
            in_imports = false;
        }
        if in_imports {
            if let Some(rest) = trimmed.strip_prefix('[') {
                if let Some((index, name)) = rest.split_once("] ") {
                    if index.chars().all(|ch| ch.is_ascii_digit()) {
                        let import = name.split('/').next().unwrap_or(name);
                        let slot: usize = index.parse().unwrap_or(usize::MAX);
                        if imports.len() <= slot {
                            imports.resize(slot + 1, String::new());
                        }
                        imports[slot] = import.to_string();
                    }
                }
            }
            continue;
        }
        let mut columns = line.split('\t');
        let Some(offset) = columns.next() else {
            continue;
        };
        if offset.len() < 4 || !offset.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let start: usize = offset.parse().expect("instruction offset");
        starts.push(start);
        let Some(instruction) = columns.nth(1) else {
            continue;
        };
        let opcode = instruction.split_whitespace().next().unwrap_or("");
        if opcode == "call" {
            let mut parts = instruction.split_whitespace();
            parts.next();
            let index: usize = parts.next().unwrap_or("0").parse().unwrap_or(usize::MAX);
            calls.push(index);
        }
        if opcode == "br" || opcode == "brfalse" {
            let mut parts = instruction.split_whitespace();
            parts.next();
            let target: usize = parts.next().unwrap_or("").parse().expect("branch target");
            branches.push(target);
        }
    }
    (imports, starts, calls, branches)
}

#[test]
fn production_disasm_keeps_dynamic_product_and_next_table_reads() {
    // Non-folding arithmetic over locals: multiplication/division emit real
    // runtime host calls rather than folding to a bare literal constant.
    let product_src = "local x = 2\nlocal y = 3\nlocal z = 2 * x * y\nreturn z / 2\n";
    let product_disasm = emit_and_disasm("dynamic-product", product_src);
    let (prod_imports, _, prod_calls, _) = parse_disasm_calls_and_branches(&product_disasm);
    assert!(
        prod_calls.iter().any(|index| matches!(
            prod_imports.get(*index).map(String::as_str),
            Some("lua_value::mul" | "lua_call::guest_bin")
        )),
        "dynamic product must invoke runtime arithmetic, not constant-fold:\nimports: {prod_imports:?}\n{product_disasm}"
    );
    assert_same("dynamic-product-exec", product_src);

    // Generic-for over `next, t`: emits real table + call/stdlib runtime
    // imports rather than folding, and evaluates each entry dynamically once.
    let next_src = "local t = {}\nt[1] = 7\nlocal total = 0\nfor k, v in next, t do\n  total = total + v\nend\nreturn total\n";
    let next_disasm = emit_and_disasm("next-table-sum", next_src);
    let (next_imports, _, next_calls, _) = parse_disasm_calls_and_branches(&next_disasm);
    assert!(
        next_calls.iter().any(|index| {
            next_imports
                .get(*index)
                .is_some_and(|name| name.starts_with("lua_table::"))
        }),
        "next-table-sum must emit real table operations:\nimports: {next_imports:?}\n{next_disasm}"
    );
    assert!(
        next_calls.iter().any(|index| {
            next_imports.get(*index).is_some_and(|name| {
                name.starts_with("lua_call::") || name.starts_with("lua_stdlib::")
            })
        }),
        "next-table-sum must invoke runtime iterator/stdlib calls:\nimports: {next_imports:?}\n{next_disasm}"
    );
    assert_same(
        "next-table-single-read",
        "local t = { [1] = 7, [4] = 9 }\nlocal reads = 0\nlocal function spy_next(tbl, k)\n  reads = reads + 1\n  return next(tbl, k)\nend\nlocal total = 0\nfor k, v in spy_next, t do\n  total = total + v\nend\nreturn total * 100 + reads\n",
    );
}

#[test]
fn generic_for_non_callable_iterator_raises_guest_error() {
    let path = write_source(
        "generic-for",
        "local a, b, c = 1, 2, 3\nfor k, v in a, b, c do\n  return k\nend\n",
    );
    let output = Command::new(cli())
        .arg(&path)
        .output()
        .expect("generic for cli");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "non-callable generic-for iterator must fail at runtime:\n{stdout}{stderr}"
    );
    let joined = format!("{stdout}{stderr}");
    assert!(
        !joined.contains("vm halted"),
        "non-callable generic-for iterator must not halt normally:\n{joined}"
    );
    assert!(
        !joined.contains("uncomposed:"),
        "generic-for must no longer fail with old uncomposed compile refusal:\n{joined}"
    );
    assert!(
        joined.contains("runtime error") || joined.contains("attempt to call"),
        "expected runtime failure for non-callable iterator:\n{joined}"
    );
    let ok = cli_outcome(
        "generic-for-valid",
        "local t = { 10, 20 }\nlocal sum = 0\nfor k, v in ipairs(t) do sum = sum + v end\nreturn sum\n",
    );
    assert_eq!(
        ok,
        Outcome::Number {
            bits: 30.0f64.to_bits(),
            negative_zero: false,
            nan: false,
        }
    );
}

#[test]
fn mixed_table_and_arithmetic_executes() {
    let outcome = cli_outcome("table-mix", "local t = {}\nreturn 1 + 1\n");
    assert_eq!(
        outcome,
        Outcome::Number {
            bits: 2.0f64.to_bits(),
            negative_zero: false,
            nan: false,
        }
    );
}

#[test]
fn nil_coal_returns_the_right_operand() {
    let coal = cli_outcome("coal-nil", "return nil ?? 1");
    assert_eq!(
        coal,
        Outcome::Number {
            bits: 1.0f64.to_bits(),
            negative_zero: false,
            nan: false,
        }
    );
    let kept = cli_outcome("coal-false", "return false ?? 1");
    assert_eq!(kept, Outcome::Bool(false));
    let zero = cli_outcome("coal-zero", "return 0 ?? 1");
    assert_eq!(
        zero,
        Outcome::Number {
            bits: 0.0f64.to_bits(),
            negative_zero: false,
            nan: false,
        }
    );
}

#[test]
fn migrated_retired_shape_semantics_matrix() {
    // Semantic assertions preserved from the retired per-literal/per-shape
    // strict ticket suites, executed through the production CLI pipeline.
    for (label, source, expected) in [
        ("double-paren-local", "local x = 5\nreturn ((x))\n", 5.0f64),
        ("negated-local", "local x = 5\nreturn -x\n", -5.0),
        (
            "self-add-assign",
            "local x = 5\nx = x + x\nreturn x\n",
            10.0,
        ),
        ("power-right-assoc", "return 2^3^2\n", 512.0),
        ("negated-power", "return -2^2\n", -4.0),
        (
            "local-swap",
            "local a, b = 1, 2\na, b = b, a\nreturn a * 10 + b\n",
            21.0,
        ),
        (
            "two-name-local",
            "local a, b = 1, 2\nlocal c = a + b\nreturn c\n",
            3.0,
        ),
        (
            "two-param-sum",
            "local function add(a, b) return a + b end\nreturn add(3, 4)\n",
            7.0,
        ),
        (
            "recursive-sum",
            "local function sum(n) if n <= 0 then return 0 else return n + sum(n - 1) end end\nreturn sum(5)\n",
            15.0,
        ),
        (
            "recursive-accum",
            "local function acc(n, s) if n <= 0 then return s else return acc(n - 1, s + n) end end\nreturn acc(5, 0)\n",
            15.0,
        ),
        (
            "numeric-for-local-bounds",
            "local first, last = 1, 5\nlocal s = 0\nfor i = first, last, 2 do s = s + i end\nreturn s\n",
            9.0,
        ),
        (
            "terminal-branch-names",
            "local a = 1\nlocal b = 2\nif a == b then return a else return b end\n",
            2.0,
        ),
        (
            "next-table-sum",
            "local t = { a = 3, b = 4 }\nlocal s = 0\nfor k, v in next, t do s = s + v end\nreturn s\n",
            7.0,
        ),
    ] {
        let outcome = cli_outcome(label, source);
        assert_eq!(
            outcome,
            Outcome::Number {
                bits: expected.to_bits(),
                negative_zero: expected.is_sign_negative() && expected == 0.0,
                nan: false,
            },
            "{label}"
        );
    }
    assert_eq!(
        cli_outcome("concat-chain", "return \"a\" .. \"b\" .. \"c\"\n"),
        Outcome::Bytes(b"abc".to_vec())
    );
    assert_eq!(
        cli_outcome("nil-or-yes", "return nil or \"yes\"\n"),
        Outcome::Bytes(b"yes".to_vec())
    );
    assert_eq!(
        cli_outcome("false-and-yes", "return false and \"yes\"\n"),
        Outcome::Bool(false)
    );
    assert_eq!(
        cli_outcome("missing-key-read", "local t = {}\nreturn t.k\n"),
        Outcome::Nil
    );
}
