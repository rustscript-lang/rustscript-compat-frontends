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
    let mut machine = machine(source);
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
fn json_parse_preserves_exact_object_and_call_boundaries() {
    assert_guest(
        r#"
        var object='{"a":'+7+'}';
        var a=JSON.parse(object), b=JSON.parse(object), text='"true"';
        if(a===b||a.a!==7||b.a!==7)throw 'exact object';
        if(JSON.parse(text)!=='true')throw 'string';
        if(JSON.parse('1e00')!==1)throw 'zero exponent';
        if(JSON.parse('1e-10')!==0.0000000001)throw 'negative exponent';
        var other={parse:JSON.parse}, hits=0;
        var inputs=['-.5','-.5e2','1e309',
            '2.147483648e9','-2.147483649e9','21474836470e-1','0.1234567890e1',
            '2147483648','-2147483649','2147483647.000000000000000001','-2147483648.000000000000000001',
            '[1]', ' {"a":7}'];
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
