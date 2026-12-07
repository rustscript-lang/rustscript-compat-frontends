use pd_vm_compat_frontends::compile_javascript_es5_source;
use std::fmt::Write;
use vm::{Value, VmStatus};

const FUEL: u64 = 100_000_000;
const ESCAPE: &str = "invalid escape sequence";
const UNCLOSED: &str = "unexpected end of string";
const TAIL: &str = "unexpected character";

fn machine(source: &str) -> vm::Vm {
    let mut machine = compile_javascript_es5_source(source)
        .unwrap_or_else(|err| panic!("compile {source:?}: {err:?}"));
    machine.set_jit_config(vm::JitConfig {
        enabled: false,
        ..*machine.jit_config()
    });
    machine.set_fuel(FUEL);
    machine
}

fn assert_guest(source: &str) {
    assert_guest_with_fuel(source, FUEL);
}

fn assert_guest_with_fuel(source: &str, fuel: u64) {
    let mut machine = machine(source);
    machine.set_fuel(fuel);
    assert_eq!(
        machine
            .run()
            .unwrap_or_else(|err| panic!("run {source:?}: {err:?}")),
        VmStatus::Halted
    );
    assert_eq!(
        (machine.jit_native_exec_count(), machine.aot_exec_count()),
        (0, 0)
    );
    let actual = machine.stack().last().expect("boxed completion");
    let Value::Map(fields) = actual else {
        panic!("expected boxed Boolean, got {actual:?}");
    };
    assert_eq!(fields.get(&Value::string("tag")), Some(&Value::Int(2)));
    assert_eq!(fields.get(&Value::string("flag")), Some(&Value::Bool(true)));
}

fn check_cases(cases: &[(&str, &[u16])]) -> String {
    let mut source = format!("{QUOTE}\nvar cases=[\n");
    for (input, units) in cases {
        write!(source, "{input},{},", units.len()).unwrap();
        for unit in *units {
            write!(source, "{unit},").unwrap();
        }
        source.push('\n');
    }
    source.push_str(
        r#"
        ];
        var i=0;
        while(i<cases.length){
            var s=JSON.parse(cases[i]), len=cases[i+1], j=0;
            if(typeof s!=='string')throw 'type';
            if(s.length!==len)throw 'length';
            while(j<len){
                if(s.charCodeAt(j)!==cases[i+2+j])throw 'unit';
                j=j+1;
            }
            i=i+2+len;
        }
        true;
    "#,
    );
    source
}

const QUOTE: &str = r#"function q(s){return '"'+s+'"';}"#;
const UNITS: &[(&str, &[u16])] = &[
    ("q('')", &[]),
    ("q('tr'+'ue')", &[116, 114, 117, 101]),
    (
        r#"q('\\"\\\\\\/\\b\\f\\n\\r\\t')"#,
        &[34, 92, 47, 8, 12, 10, 13, 9],
    ),
    (r"q('\\u0041')", &[65]),
    (r"q('\\u00e9')", &[233]),
    (r"q('\\ud83d\\ude00')", &[0xd83d, 0xde00]),
    (r"q('\\ud800')", &[0xd800]),
    (r"q('\\udc00')", &[0xdc00]),
    (r"q('\\ude00\\ud83d')", &[0xde00, 0xd83d]),
    (
        r"q('é\ud83d\ude00\ud800A\udc00\u2028\u2029')",
        &[233, 0xd83d, 0xde00, 0xd800, 65, 0xdc00, 0x2028, 0x2029],
    ),
];
const MICRO: &[(&str, &[u16])] = &[
    (r"q('\\x41')", &[65]),
    (r"q('\\x41\\q')", &[65, 113]),
    (r"q('\\q\\a\\1')", &[113, 97, 49]),
    (r"q('\\0')", &[0]),
    (r"q('\\0a')", &[0, 97]),
    (r#"q("\\v\\'")"#, &[11, 39]),
    (r"q('\\u{1F600}')", &[0xd83d, 0xde00]),
    (r"q('\\u{D800}')", &[0xd800]),
    (r"q('\\u{10ffff}')", &[0xdbff, 0xdfff]),
    (r"q('\\u{000000000041}')", &[65]),
    (r"q('a\\\nb')", &[97, 98]),
    (r"q('\x01\b\t\v\f\x1f')", &[1, 8, 9, 11, 12, 31]),
    (
        r"q('\\é\ud83d\ude00\ud800')",
        &[233, 0xd83d, 0xde00, 0xd800],
    ),
];
const ERRORS: &[(&str, &str)] = &[
    (r"q('\\01')", ESCAPE),
    (r"q('\\x4G')", ESCAPE),
    (r#"'"\\x4'"#, ESCAPE),
    (r"q('\\u00G1')", ESCAPE),
    (r"q('\\u041')", ESCAPE),
    (r"q('\\u{}')", ESCAPE),
    (r"q('\\u{110000}')", ESCAPE),
    (r"q('\\u{41')", ESCAPE),
    (r"q('\\xG')+' x'", ESCAPE),
    (r#"'"abc'"#, UNCLOSED),
    (r#"'"abc\\'"#, UNCLOSED),
    (r#"'"abc\\"'"#, UNCLOSED),
    (r#"'"abc\\\n'"#, UNCLOSED),
    (r"q('a\nb')", UNCLOSED),
    (r"q('a\rb')", UNCLOSED),
    (r"q('a\x00b')", UNCLOSED),
    (r"q('a\\\x00b')", UNCLOSED),
    (r"q('a\\\r\nb')", UNCLOSED),
];
const TAILS: &[(&str, &str)] = &[
    (r#"'"a" x'"#, TAIL),
    (r#"'"a" "b"'"#, TAIL),
    (r#"'"a"\x00'"#, TAIL),
    (r#"'"a"\u00a0'"#, TAIL),
    (r#"'\u00a0"a"'"#, TAIL),
    (r#""'a'""#, TAIL),
    (r"'\t\n\v\f\r '", TAIL),
];
const OUTER_WS: &[(&str, &[u16])] = &[(r#"'\t\n\v\f\r " a "\t\n\v\f\r '"#, &[32, 97, 32])];

fn check_errors(cases: &[(&str, &str)]) -> String {
    let mut source = format!("{QUOTE}\nvar cases=[\n");
    for (input, message) in cases {
        writeln!(source, "{input},'{message}',").unwrap();
    }
    source.push_str(
        r#"
        ];
        var i=0, hits=0;
        while(i<cases.length){
            try{JSON.parse(cases[i]);}catch(e){
                if(e.name!=='SyntaxError')throw 'name';
                if(e.message!==cases[i+1])throw 'message';
                hits=hits+1;
            }
            i=i+2;
        }
        hits*2===cases.length;
    "#,
    );
    source
}

#[test]
fn json_parse_top_level_string_units() {
    assert_guest(&check_cases(UNITS));
}

#[test]
fn json_parse_top_level_string_micro_escapes() {
    assert_guest(&check_cases(MICRO));
}

#[test]
fn json_parse_top_level_string_syntax_errors() {
    assert_guest(&check_errors(ERRORS));
}

#[test]
fn json_parse_top_level_string_whitespace_and_tail() {
    assert_guest(&check_cases(OUTER_WS));
    assert_guest(&check_errors(TAILS));
}

const REPEAT: &str = r#"
    function repeat(chunk,n){
        var s='';
        while(n>0){
            var bit=n%2;
            if(bit===1)s=s+chunk;
            n=(n-bit)/2;
            if(n>0)chunk=chunk+chunk;
        }
        return s;
    }
"#;

#[test]
fn json_parse_top_level_string_length_and_quota() {
    assert_guest(&format!(
        r#"
        {REPEAT}
        var s=JSON.parse('"'+repeat('za',10000)+'"');
        if(s.length!==20000)throw 'long length';
        if(s.charCodeAt(0)!==122)throw 'first';
        if(s.charCodeAt(10000)!==122)throw 'middle';
        if(s.charCodeAt(19999)!==97)throw 'last';
        s=JSON.parse('"'+repeat('\\u00e9',1024)+'"');
        if(s.length!==1024)throw 'compressed length';
        if(s.charCodeAt(0)!==233)throw 'first escape';
        if(s.charCodeAt(512)!==233)throw 'middle escape';
        s.charCodeAt(1023)===233;
    "#
    ));
}

#[test]
fn json_parse_top_level_string_survives_real_collection() {
    // Retain the input and the first output while parsing enough results
    // that the 65,536-cell arena cannot hold them without collection.
    assert_guest(&format!(
        r#"
        {REPEAT}
        var text='"'+repeat('z\ud800',4096)+'"';
        var saved=JSON.parse(text), i=0;
        while(i<16){{
            var s=JSON.parse(text);
            if(s.length!==8192)throw 'churn length';
            if(s.charCodeAt(8191)!==55296)throw 'churn surrogate';
            i=i+1;
        }}
        if(saved.length!==8192)throw 'retained length';
        if(saved.charCodeAt(0)!==122)throw 'retained first';
        saved.charCodeAt(8191)===55296;
    "#
    ));
}

#[test]
#[ignore = "requires MQJS pointing to the pinned MicroQuickJS executable"]
fn json_parse_top_level_string_matches_pinned_micro() {
    let mut good = UNITS.to_vec();
    good.extend_from_slice(MICRO);
    good.extend_from_slice(OUTER_WS);
    let mut bad = ERRORS.to_vec();
    bad.extend_from_slice(TAILS);
    let source = format!(
        "{}\n{}",
        check_cases(&good),
        check_errors(&bad).strip_prefix(QUOTE).unwrap()
    );
    let micro = std::env::var_os("MQJS").expect("set MQJS to the pinned reference executable");
    let js = format!(
        "print((0,eval)({}));",
        serde_json::to_string(&source).unwrap()
    );
    let result = std::process::Command::new("timeout")
        .arg("20s")
        .arg(micro)
        .args(["-e", &js])
        .output()
        .expect("run the pinned MicroQuickJS executable");
    assert!(result.status.success(), "Micro: {result:?}");
    assert!(result.stderr.is_empty(), "Micro: {result:?}");
    assert_eq!(result.stdout, b"true\n");
    assert_guest(&source);
}

#[test]
fn json_parse_dense_scalar_arrays() {
    assert_guest(
        r#"
        var empty = JSON.parse('\t\v[\f\r]\n');
        if (!Array.isArray(empty) || empty.length !== 0 || empty === JSON.parse('[]')) throw 'empty';
        var pair = JSON.parse('[1,2]');
        if (!Array.isArray(pair) || Object.getPrototypeOf(pair) !== Array.prototype) throw 'array prototype';
        if (pair.length !== 2 || pair[0] !== 1 || pair[1] !== 2) throw 'pair';
        var round = JSON.parse(JSON.stringify(pair));
        if (round === pair || round.length !== 2 || round[0] !== 1 || round[1] !== 2) throw 'round trip';
        var a = JSON.parse(' \v[\t01,\fnull,true,false,7,-2147483648,"x",-0,-0.0,-0e0,1.25e-2,"a,b]","\\x41\\u{1F600}\\uD800",2147483647.0,1.,"",0.123456789012345678901,1.2e1] \r');
        if (a.length !== 18 || a[0] !== 1 || a[1] !== null || a[2] !== true || a[3] !== false) throw 'scalar kinds';
        if (a[4] !== 7 || a[5] !== -2147483648 || a[6] !== 'x' || a[10] !== 0.0125) throw 'scalar values';
        if (1 / a[7] !== -Infinity || 1 / a[8] !== -Infinity || 1 / a[9] !== -Infinity) throw 'negative zero';
        if (a[11] !== 'a,b]' || a[12].length !== 4 || a[12].charCodeAt(0) !== 65) throw 'escapes';
        if (a[12].charCodeAt(1) !== 55357 || a[12].charCodeAt(2) !== 56832 ||
            a[12].charCodeAt(3) !== 55296) throw 'surrogates';
        if (a[13] !== 2147483647 || a[14] !== 1 || a[15] !== '' ||
            a[16] !== JSON.parse('0.123456789012345678901') || a[17] !== 12) throw 'decimal conversion';
        true;
    "#,
    );
}

#[test]
fn json_parse_array_flat_object_singleton() {
    assert_guest(
        r#"
        var a = JSON.parse('[{"a":1}]');
        a.length === 1 && a[0].a === 1;
    "#,
    );
}

#[test]
fn json_parse_array_flat_object_round_trip() {
    assert_guest(
        r#"
        var text = '[{"a":1},{"b":[1,2]}]';
        var a = JSON.parse(text);
        a.length === 2 && a[0].a === 1 && a[1].b.length === 2 &&
            a[1].b[0] === 1 && a[1].b[1] === 2 && JSON.stringify(a) === text &&
            Object.getPrototypeOf(a) === Array.prototype &&
            Object.getPrototypeOf(a[0]) === Object.prototype &&
            Object.getPrototypeOf(a[1].b) === Array.prototype;
    "#,
    );
}

#[test]
fn json_parse_array_flat_object_mixed_values() {
    assert_guest(
        r#"
        var a = JSON.parse('[1,{"2":null,"01":true,"1":false,"n":-0,"b":[],"__proto__":4},"x",null,true,{},{"b":["x"]},{"a":7}]');
        if (a.length !== 8 || a[0] !== 1 || a[2] !== 'x' || a[3] !== null || a[4] !== true ||
            Object.getPrototypeOf(a[5]) !== Object.prototype || Object.keys(a[5]).length !== 0 ||
            a[6].b[0] !== 'x' || a[7].a !== 7) throw 'positions';
        var obj = a[1], keys = Object.keys(obj), desc = Object.getOwnPropertyDescriptor(obj, '__proto__');
        if (keys.length !== 6 || keys[0] !== '2' || keys[1] !== '01' || keys[2] !== '1' ||
            keys[3] !== 'n' || keys[4] !== 'b' || keys[5] !== '__proto__') throw 'row order';
        if (obj['2'] !== null || obj['01'] !== true || obj['1'] !== false || 1 / obj.n !== -Infinity ||
            !Array.isArray(obj.b) || obj.b.length !== 0) throw 'member values';
        Object.getPrototypeOf(obj) === Object.prototype && desc.value === 4 &&
            desc.writable && desc.enumerable && desc.configurable;
    "#,
    );
}

#[test]
fn json_parse_array_flat_object_errors_recover() {
    assert_guest_with_fuel(
        r#"
        var syntax = [
            '[{]', 'unexpected character', '[{"a"}]', 'unexpected character',
            '[{"a":1,]', 'unexpected character', '[{"a":[1,]}]', 'unexpected character',
            '[{"a":1}x]', 'unexpected character', '[{"a":1}] x', 'unexpected character',
            '[{"a":1e+}]', 'invalid number literal', '[{"\\xG0":1}]', 'invalid escape sequence',
            '[{"a":"x', 'unexpected end of string'];
        var unsupported = [
            '[[1]]', '[[{"a":1}]]', '[{"a":{"b":1}}]', '[{"a":[[1]]}]',
            '[{"a":[{"b":1}]}]', '{"a":{"b":1}}', '{"a":[{"b":1}]}', '{"a":[[1]]}',
            '[{"a":2147483648}]', '[{"a":1,"a":2}]', '[{"a":1},{"a":1,"\\u0061":["x"]}]'];
        function check(text, name, message) {
            var recovered = '[{"ready":["ok",2]}]';
            var pass = 0;
            while (pass < 2) {
                var result, caught = false;
                try { result = JSON.parse(pass === 0 ? text : recovered); }
                catch (e) { caught = e.name === name && e.message === message; }
                if (pass === 0 && !caught) throw text;
                if (pass === 1 && (caught || result[0].ready[0] !== 'ok' || result[0].ready[1] !== 2)) throw 'recovery';
                pass = pass + 1;
            }
        }
        var i = 0;
        while (i < syntax.length) { check(syntax[i], 'SyntaxError', syntax[i+1]); i = i + 2; }
        i = 0;
        while (i < unsupported.length) { check(unsupported[i], 'TypeError', ''); i = i + 1; }
        // Build the same input without a succession of large temporary Strings.
        // The invalid 13,106th element must be reported before reserving the array.
        var oversized = '['.concat('0,'.repeat(13105), '{"a"}]');
        check(oversized, 'SyntaxError', 'unexpected character');
        true;
    "#,
        200_000_000,
    );
}

#[test]
fn json_parse_array_flat_object_row_limit() {
    let members = flat_object_members(256);
    // The two successful builds each check for duplicate keys across 256 rows.
    assert_guest_with_fuel(
        &format!(
            r#"
        var legal = '[{{{members}}},{{"k0":7}}]';
        var oversized = '[{{{members},"k256":256}}]';
        var i = 0;
        while (i < 3) {{
            var a, caught = false;
            try {{ a = JSON.parse(i === 1 ? oversized : legal); }}
            catch (e) {{ caught = e.name === 'TypeError' && e.message === ''; }}
            if (i === 1) {{ if (!caught) throw 'expected TypeError for 257 rows'; }}
            else if (caught || a.length !== 2 || Object.keys(a[0]).length !== 256 ||
                a[0].k0 !== 0 || a[0].k255 !== 255 || a[1].k0 !== 7) throw '256 rows';
            i = i + 1;
        }}
        true;
    "#
        ),
        1_000_000_000,
    );
}

#[test]
fn json_parse_dense_scalar_array_errors_recover() {
    assert_guest(
        r#"
        var syntax=[
            '[1,]','unexpected character', '[,1]','unexpected character',
            '[1,,2]','unexpected character', '[1 2]','unexpected character',
            '[','unexpected character', '[1] tail','unexpected character',
            '[truex]','unexpected character', '[0x1]','unexpected character',
            '[-]','invalid number literal', '[1e+]','invalid number literal',
            '["\\xG0"]','invalid escape sequence', '["a','unexpected end of string'];
        var unsupported=['[[1]]','[-.5]','[2147483648]','[2147483647.000000000000000001]','[1e309]'];
        function check(text, name, message) {
            var caught = false;
            try { JSON.parse(text); }
            catch (e) { caught = e.name === name && e.message === message; }
            if (!caught) throw text;
            var recovered = JSON.parse('["ok",2]');
            if (recovered.length !== 2 || recovered[0] !== 'ok' || recovered[1] !== 2) throw 'recovery';
        }
        var i = 0;
        while (i < syntax.length) { check(syntax[i], 'SyntaxError', syntax[i + 1]); i = i + 2; }
        i = 0;
        while (i < unsupported.length) { check(unsupported[i], 'TypeError', ''); i = i + 1; }
        true;
    "#,
    );
}

#[test]
fn json_parse_dense_scalar_array_survives_real_collection() {
    // The input and each output hold roughly 8K code units. Keeping the first
    // output while creating 16 more makes collection mandatory, including
    // during element allocation on a partially filled, published array.
    assert_guest(&format!(
        r#"
        {REPEAT}
        var text='["first","'+repeat('z\ud800',4096)+'","last"]';
        var saved=JSON.parse(text), i=0;
        function check(a){{
            if(a.length!==3||a[0]!=='first'||a[2]!=='last')throw 'array elements';
            if(a[1].length!==8192||a[1].charCodeAt(0)!==122||a[1].charCodeAt(8191)!==55296)throw 'string units';
        }}
        while(i<16){{check(JSON.parse(text));i=i+1;}}
        check(saved);
        true;
    "#
    ));
}

#[test]
fn json_parse_dense_scalar_array_physical_quota_is_fatal() {
    // The tagged extent alone is raw header + 6 + 5*n cells. The legal
    // control leaves room for the rooted input and the rest of the realm.
    let source = |n| {
        format!(
            r#"
            {REPEAT}
            var text='['+repeat('0,', {n}-1)+'0]';
            if(text.length!==2*{n}+1)throw 'quota input';
            var caught=false, a;
            try {{ a=JSON.parse(text); }} catch (e) {{ caught=true; }}
            !caught&&a.length==={n}&&a[0]===0&&a[{n}-1]===0;
        "#
        )
    };
    assert_guest(&source(6000));
    let mut vm = machine(&source(13_106));
    let result = vm.run();
    assert!(
        matches!(&result, Err(vm::VmError::HostError(s)) if s == "assertion failed"),
        "expected fatal quota assertion without guest catch, got {result:?}"
    );
    assert_eq!((vm.aot_exec_count(), vm.jit_native_exec_count()), (0, 0));
}

#[test]
fn json_parse_preserves_exact_object_and_call_boundaries() {
    assert_guest(
        r#"
        var object='{"a":'+7+'}';
        var a=JSON.parse(object), b=JSON.parse(object), text='"true"';
        if(a===b||a.a!==7||b.a!==7)throw 'exact object';
        if(JSON.parse(' {"a":7}').a!==7)throw 'padded object';
        if(JSON.parse(text)!=='true')throw 'string';
        if(JSON.parse('1e00')!==1)throw 'zero exponent';
        if(JSON.parse('1e-10')!==0.0000000001)throw 'negative exponent';
        var one = JSON.parse('[1]');
        if (!Array.isArray(one) || one.length !== 1 || one[0] !== 1) throw 'singleton array';
        var other={parse:JSON.parse}, hits=0;
        var inputs=['-.5','-.5e2','1e309',
            '2.147483648e9','-2.147483649e9','21474836470e-1','0.1234567890e1',
            '2147483648','-2147483649','2147483647.000000000000000001','-2147483648.000000000000000001'];
        var i=0;
        while(i<inputs.length){
            try{JSON.parse(inputs[i]);}catch(e){if(e.name==='TypeError'&&e.message==='')hits=hits+1;}
            i=i+1;
        }
        try{other.parse(text);}catch(e){if(e.name==='TypeError'&&e.message==='')hits=hits+1;}
        try{JSON.parse(text,null);}catch(e){if(e.name==='TypeError'&&e.message==='')hits=hits+1;}
        try{JSON.parse(true);}catch(e){if(e.name==='TypeError'&&e.message==='')hits=hits+1;}
        try{JSON.parse();}catch(e){if(e.name==='TypeError'&&e.message==='')hits=hits+1;}
        hits===inputs.length+4;
    "#,
    );
}
#[test]
fn json_parse_flat_objects() {
    assert_guest(
        r#"
        var empty = JSON.parse('{}');
        if (empty === JSON.parse('{}') || Object.keys(empty).length !== 0 ||
            Object.getPrototypeOf(empty) !== Object.prototype) throw 'empty object';
        if (JSON.parse('{"b":1}').b !== 1) throw 'single member';
        var obj = JSON.parse(' \v{\f"2":null, "01":true, "1":false, "a":[1,2], "b":[], "n":-0, "s":"x" }\r');
        var keys = Object.keys(obj);
        if (keys.length !== 7 || keys[0] !== '2' || keys[1] !== '01' || keys[2] !== '1' ||
            keys[3] !== 'a' || keys[4] !== 'b' || keys[5] !== 'n' || keys[6] !== 's') throw 'row order';
        if (obj['2'] !== null || obj['01'] !== true || obj['1'] !== false ||
            1 / obj.n !== -Infinity || obj.s !== 'x') throw 'scalars';
        if (!Array.isArray(obj.a) || Object.getPrototypeOf(obj.a) !== Array.prototype ||
            obj.a.length !== 2 || obj.a[0] !== 1 || obj.a[1] !== 2 ||
            !Array.isArray(obj.b) || obj.b.length !== 0) throw 'arrays';
        var escaped = JSON.parse('{"":0,"\\u0000":1,"\\uD800":2,"\\u{1F600}":3,"__proto__":4}');
        var desc = Object.getOwnPropertyDescriptor(escaped, '__proto__');
        if (escaped[''] !== 0 || escaped['\u0000'] !== 1 || escaped['\ud800'] !== 2 ||
            escaped['\ud83d\ude00'] !== 3 || Object.getPrototypeOf(escaped) !== Object.prototype ||
            desc.value !== 4 || !desc.writable || !desc.enumerable || !desc.configurable) throw 'own keys';
        var text = '{"a":1,"b":[1,2]}';
        if (JSON.stringify(JSON.parse(text)) !== text) throw 'round trip';
        true;
    "#,
    );
}

#[test]
fn json_parse_flat_object_errors_recover() {
    assert_guest(
        r#"
        var syntax = [
            '{', 'unexpected character', '{"a"}', 'unexpected character',
            '{a:1}', 'unexpected character', '{,tr}', 'unexpected character',
            '{"a":1,}', 'unexpected character', '{"a":1', 'unexpected character',
            '{"a":truex}', 'unexpected character', '{"a":[1,]}', 'unexpected character',
            '{"a":[]} tail', 'unexpected character', '{"a":1e+}', 'invalid number literal',
            '{"\\xG0":1}', 'invalid escape sequence', '{"a":"x', 'unexpected end of string'];
        var unsupported = ['{"a":1,"a":2}', '{"a":1,"\\u0061":["x"]}',
            '{"a":{"b":1}}', '{"a":[{"b":1}]}', '{"a":[[1]]}',
            '{"a":2147483648}'];
        function check(text, name, message) {
            var caught = false;
            try { JSON.parse(text); }
            catch (e) { caught = e.name === name && e.message === message; }
            if (!caught) throw text;
            var recovered = JSON.parse('{"ready":["ok",2]}');
            if (recovered.ready.length !== 2 || recovered.ready[0] !== 'ok' || recovered.ready[1] !== 2) throw 'recovery';
        }
        var i = 0;
        while (i < syntax.length) { check(syntax[i], 'SyntaxError', syntax[i+1]); i = i+2; }
        i = 0;
        while (i < unsupported.length) { check(unsupported[i], 'TypeError', ''); i = i+1; }
        true;
    "#,
    );
}

#[test]
fn json_parse_flat_object_survives_real_collection() {
    // Nine results of over 8K units each exceed the realm ceiling even
    // without counting the input. Check early rows and the array member key.
    assert_guest_with_fuel(&format!(
        r#"
        {REPEAT}
        var text = '{{"first":"live","\\u0061":["'+repeat('z\ud800',4096)+'","end"],"last":"done"}}';
        var saved = JSON.parse(text), i = 0;
        function check(obj) {{
            var keys = Object.keys(obj), a = obj.a;
            if (keys[0] !== 'first' || keys[1] !== 'a' || keys[2] !== 'last' ||
                obj.first !== 'live' || obj.last !== 'done') throw 'object rows';
            if (a.length !== 2 || a[1] !== 'end' || a[0].length !== 8192 ||
                a[0].charCodeAt(0) !== 122 || a[0].charCodeAt(8191) !== 55296) throw 'array strings';
        }}
        while (i < 8) {{ check(JSON.parse(text)); i = i + 1; }}
        check(saved);
        true;
    "#
    ), 200_000_000);
}

fn flat_object_members(n: usize) -> String {
    (0..n)
        .map(|index| format!(r#""k{index}":{index}"#))
        .collect::<Vec<_>>()
        .join(",")
}

fn assert_flat_object_type_error(members: &str) {
    assert_guest(&format!(
        r#"
        var caught = false;
        try {{ JSON.parse('{{{members}}}'); }}
        catch (e) {{ caught = e.name === 'TypeError' && e.message === ''; }}
        caught && JSON.parse('{{"ready":2}}').ready === 2;
    "#
    ));
}

#[test]
fn json_parse_flat_object_row_limit_is_type_error() {
    let text = flat_object_members(256);
    assert_guest(&format!(
        r#"
        var caught = false, obj;
        try {{ obj = JSON.parse('{{{text}}}'); }} catch (e) {{ caught = true; }}
        !caught && Object.keys(obj).length === 256 && obj.k0 === 0 && obj.k255 === 255;
    "#
    ));
    assert_flat_object_type_error(&flat_object_members(257));
}

#[test]
fn json_parse_flat_object_257_members_with_duplicate_is_type_error() {
    let members = flat_object_members(256);
    assert_flat_object_type_error(&format!(r#"{members},"k0":257"#));
}
