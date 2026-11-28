fn main() -> Result<(), Box<dyn std::error::Error>> {
    vm::cli::main_file_runner(
        vm::cli::CliRuntime {
            binary_name: "pd-vm-compat-run",
            default_source: "",
            compile_options: strict_compile_options,
        },
        pd_vm_compat_frontends::register_lua_hosts,
    )
}

fn strict_compile_options() -> vm::CompileSourceFileOptions {
    match pd_vm_compat_frontends::strict_lua_compile_options() {
        Ok(options) => options,
        Err(error) => {
            eprintln!("pd-vm-compat-run: failed to initialize the strict Lua catalog: {error}");
            std::process::exit(1);
        }
    }
}
