use std::sync::{Arc, Mutex};

use pd_vm_compat_frontends::compile_javascript_es5_source;
use vm::VmStatus;

const FUEL: u64 = 100_000_000;
const STACK: usize = 33_554_432;

fn printed(source: &'static str) -> String {
    eprintln!("print-case {source}");
    std::thread::Builder::new()
        .stack_size(STACK)
        .spawn(move || {
            let captured = Arc::new(Mutex::new(String::new()));
            let slot = Arc::clone(&captured);
            let mut machine = compile_javascript_es5_source(source)
                .unwrap_or_else(|error| panic!("compile {source:?}: {error}"));
            eprintln!("print-compiled {source}");
            machine.set_runtime_print_sink(move |rendered| {
                slot.lock().expect("print sink").push_str(&rendered);
            });
            machine.set_jit_config(vm::JitConfig {
                enabled: false,
                ..*machine.jit_config()
            });
            machine.set_fuel(FUEL);
            let status = machine.run().unwrap_or_else(|error| {
                panic!("run {source:?}: {error:?}; stack={:?}", machine.stack())
            });
            assert_eq!(status, VmStatus::Halted, "{source:?}");
            captured.lock().expect("print sink").clone()
        })
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn print_one_and_two() {
    assert_eq!(printed("print(1); print(1, 2);"), "1\n1 2\n");
}
