#![allow(clippy::duplicate_mod)]

#[allow(dead_code, unused_imports)]
use pd_vm_compat_frontends::{LUA_FLAVOR, LUA_FRONTEND_ID};

#[allow(dead_code)]
fn attach_lua_host_catalog_metadata(
    mut ir: vm::FrontendIr,
    context: &vm::SourceFrontendContext<'_>,
) -> Result<vm::FrontendIr, vm::ParseError> {
    let Some(catalog) = context.host_api_catalog else {
        return Ok(ir);
    };
    if let Some(metadata) = ir.host_api_metadata.as_ref()
        && metadata.fingerprint() != catalog.fingerprint()
    {
        return Err(vm::ParseError::new(
            "frontend IR host metadata belongs to a different caller catalog",
        ));
    }
    let mut indices: Vec<u16> = ir
        .functions
        .iter()
        .filter(|function| {
            !ir.function_impls.contains_key(&function.index)
                && !catalog.functions_named(&function.name).is_empty()
                && ir
                    .host_api_metadata
                    .as_ref()
                    .is_none_or(|metadata| metadata.candidates(function.index).is_none())
        })
        .map(|function| function.index)
        .collect();
    indices.sort_unstable();
    for index in indices {
        let Some(pos) = ir.functions.iter().position(|f| f.index == index) else {
            continue;
        };
        let original = ir.functions.remove(pos);
        let installed = context.install_host_function(&mut ir, &original.name, original.arity)?;
        if installed != original.index {
            return Err(vm::ParseError::new(format!(
                "host catalog metadata binding moved function '{}' from index {} to {installed}",
                original.name, original.index
            )));
        }
        if let Some(synth_pos) = ir.functions.iter().position(|f| f.index == installed) {
            ir.functions.remove(synth_pos);
        }
        ir.functions.insert(pos, original);
    }
    Ok(ir)
}

// A direct #[path] to src/frontends/lua/heap.rs would compile that file's
// cfg(test) observation harness into this binary. The link is deep enough
// that those relative paths land on empty stubs. handle, resource, and table
// still resolve to the real heap sources.
#[allow(dead_code, unused_imports)]
#[path = "compiler/heap_file_entry/link/pad1/pad2/heap.rs"]
mod heap;

#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/host_owner.rs"]
mod host_owner;

#[allow(dead_code, unused_imports)]
#[path = "../src/frontends/lua/module_scan.rs"]
mod module_scan;

#[path = "compiler/lua_ownership_guard.rs"]
mod lua_ownership_guard;

#[path = "compiler/compiler_javascript_tests.rs"]
mod compiler_javascript_tests;

#[path = "compiler/compiler_lua_cross_module_tests.rs"]
mod compiler_lua_cross_module_tests;

#[path = "compiler/compiler_lua_static_import_tests.rs"]
mod compiler_lua_static_import_tests;

#[path = "compiler/compiler_luajit_oracle_tests.rs"]
mod compiler_luajit_oracle_tests;

#[path = "compiler/compiler_lua_control_tests.rs"]
mod compiler_lua_control_tests;

#[path = "compiler/compiler_lua_expression_tests.rs"]
mod compiler_lua_expression_tests;

#[path = "compiler/compiler_lua_float_producer_tests.rs"]
mod compiler_lua_float_producer_tests;

#[path = "compiler/compiler_luajit_gc_tests.rs"]
mod compiler_luajit_gc_tests;

#[path = "compiler/compiler_lua_call_boundary_tests.rs"]
mod compiler_lua_call_boundary_tests;

#[path = "compiler/compiler_lua_completion_tests.rs"]
mod compiler_lua_completion_tests;

#[path = "compiler/compiler_lua_dynamic_call_tests.rs"]
mod compiler_lua_dynamic_call_tests;

#[path = "compiler/compiler_lua_method_call_tests.rs"]
mod compiler_lua_method_call_tests;

#[path = "compiler/compiler_lua_table_call_tests.rs"]
mod compiler_lua_table_call_tests;

#[path = "compiler/compiler_lua_index_meta_tests.rs"]
mod compiler_lua_index_meta_tests;

#[path = "compiler/compiler_lua_parallel_index_tests.rs"]
mod compiler_lua_parallel_index_tests;

#[path = "compiler/compiler_lua_numeric_for_step_tests.rs"]
mod compiler_lua_numeric_for_step_tests;

#[path = "compiler/compiler_lua_while_step_tests.rs"]
mod compiler_lua_while_step_tests;

#[path = "compiler/compiler_lua_while_descending_tests.rs"]
mod compiler_lua_while_descending_tests;

#[path = "compiler/lua_import_analysis_spike.rs"]
mod lua_import_analysis_spike;

#[path = "lua_plan_ir_spike/mod.rs"]
mod lua_plan_ir_spike;

#[path = "compiler/compiler_lua_exec_values_tests.rs"]
mod compiler_lua_exec_values_tests;

#[path = "compiler/compiler_lua_exec_calls_tests.rs"]
mod compiler_lua_exec_calls_tests;

#[path = "compiler/compiler_lua_short_circuit_tests.rs"]
mod compiler_lua_short_circuit_tests;

#[path = "compiler/compiler_lua52_stdlib_tests.rs"]
mod compiler_lua52_stdlib_tests;

mod module_scan_io_tests {
    use super::host_owner::stdlib_runtime::match_scan_exclusion;
    use super::module_scan::{
        ModuleFileState, ScanEntryMeta, ScanExclusionKind, encode_scan_exclusions,
        scan_lua_modules_with,
    };
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    struct CountingDirIter {
        entries: std::vec::IntoIter<io::Result<(String, PathBuf)>>,
        attempts: Option<Rc<Cell<usize>>>,
    }

    impl Iterator for CountingDirIter {
        type Item = io::Result<(String, PathBuf)>;

        fn next(&mut self) -> Option<Self::Item> {
            let item = self.entries.next()?;
            if let Some(counter) = &self.attempts {
                counter.set(counter.get() + 1);
            }
            Some(item)
        }
    }

    fn dir_meta() -> ScanEntryMeta {
        ScanEntryMeta {
            is_symlink: false,
            is_dir: true,
            is_file: false,
            len: 0,
        }
    }

    fn file_meta(len: u64) -> ScanEntryMeta {
        ScanEntryMeta {
            is_symlink: false,
            is_dir: false,
            is_file: true,
            len,
        }
    }

    #[test]
    fn read_dir_item_error_stops_bounded_and_marks_dir_unknown() {
        let root = Path::new("/virtual");
        let entry = root.join("main.lua");
        let broken_attempts = Rc::new(Cell::new(0usize));
        let broken_counter = Rc::clone(&broken_attempts);

        let scan = scan_lua_modules_with(
            root,
            &entry,
            &mut |dir| {
                if dir == root {
                    Ok(CountingDirIter {
                        entries: vec![
                            Ok(("broken".to_string(), root.join("broken"))),
                            Ok(("healthy".to_string(), root.join("healthy"))),
                            Ok(("main.lua".to_string(), root.join("main.lua"))),
                        ]
                        .into_iter(),
                        attempts: None,
                    })
                } else if dir == root.join("broken") {
                    let mut seq: Vec<io::Result<(String, PathBuf)>> = vec![
                        Ok(("a.lua".to_string(), dir.join("a.lua"))),
                        Ok(("b.lua".to_string(), dir.join("b.lua"))),
                        Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "injected read_dir item error",
                        )),
                    ];
                    for i in 0..200 {
                        seq.push(Err(io::Error::new(
                            io::ErrorKind::Other,
                            format!("trailing error {i}"),
                        )));
                    }
                    Ok(CountingDirIter {
                        entries: seq.into_iter(),
                        attempts: Some(Rc::clone(&broken_counter)),
                    })
                } else if dir == root.join("healthy") {
                    Ok(CountingDirIter {
                        entries: vec![Ok(("ok.lua".to_string(), dir.join("ok.lua")))].into_iter(),
                        attempts: None,
                    })
                } else {
                    Err(io::Error::new(io::ErrorKind::NotFound, "unexpected dir"))
                }
            },
            &mut |path| {
                if path == root.join("broken") || path == root.join("healthy") {
                    Ok(dir_meta())
                } else {
                    Ok(file_meta(16))
                }
            },
            &mut |_path| Ok("return 42\n".to_string()),
            &mut |path| Some(path.to_path_buf()),
        );

        assert_eq!(
            broken_attempts.get(),
            3,
            "read_dir item error must stop directory traversal immediately without unbounded attempts"
        );
        assert!(
            scan.files
                .iter()
                .any(|f| f.rel == "healthy/ok.lua" && matches!(f.state, ModuleFileState::Text(_))),
            "unaffected sibling directory must still be scanned"
        );
        assert!(
            !scan.files.iter().any(|f| f.rel.starts_with("broken/")),
            "errored directory must not contribute partial modules"
        );
        assert!(
            scan.exclusions
                .iter()
                .any(|ex| ex.dir == "broken" && ex.kind == ScanExclusionKind::WholeDir),
            "read_dir item error must record WholeDir unknown exclusion for containing directory"
        );

        let encoded = encode_scan_exclusions(&scan.exclusions);
        assert!(
            match_scan_exclusion(&encoded, "broken/a.lua").is_some(),
            "candidate inside read_dir-errored dir must classify as load/resource error, not missing"
        );
        assert!(
            match_scan_exclusion(&encoded, "broken/sub/deep.lua").is_some(),
            "descendant of read_dir-errored dir must classify as load/resource error"
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "broken2/missing.lua"),
            None,
            "whole-segment prefix safety must leave broken2 unaffected"
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "healthy/missing.lua"),
            None,
            "unaffected complete directory must still classify absent modules as missing"
        );
    }

    #[test]
    fn symlink_metadata_error_marks_bounded_unknown_preserving_ready_and_unaffected() {
        let root = Path::new("/virtual");
        let entry = root.join("main.lua");
        let mut stat_calls: HashMap<PathBuf, usize> = HashMap::new();

        let scan = scan_lua_modules_with(
            root,
            &entry,
            &mut |dir| {
                if dir == root {
                    Ok(CountingDirIter {
                        entries: vec![
                            Ok(("flaky".to_string(), root.join("flaky"))),
                            Ok(("healthy".to_string(), root.join("healthy"))),
                            Ok(("main.lua".to_string(), root.join("main.lua"))),
                            Ok(("root_ok.lua".to_string(), root.join("root_ok.lua"))),
                        ]
                        .into_iter(),
                        attempts: None,
                    })
                } else if dir == root.join("flaky") {
                    Ok(CountingDirIter {
                        entries: vec![
                            Ok(("a_ready.lua".to_string(), dir.join("a_ready.lua"))),
                            Ok(("b_stat_err.lua".to_string(), dir.join("b_stat_err.lua"))),
                            Ok(("c_stat_err.lua".to_string(), dir.join("c_stat_err.lua"))),
                            Ok(("d_ready.lua".to_string(), dir.join("d_ready.lua"))),
                        ]
                        .into_iter(),
                        attempts: None,
                    })
                } else if dir == root.join("healthy") {
                    Ok(CountingDirIter {
                        entries: vec![Ok(("ok.lua".to_string(), dir.join("ok.lua")))].into_iter(),
                        attempts: None,
                    })
                } else {
                    Err(io::Error::new(io::ErrorKind::NotFound, "unexpected dir"))
                }
            },
            &mut |path| {
                *stat_calls.entry(path.to_path_buf()).or_insert(0) += 1;
                if path == root.join("flaky/b_stat_err.lua")
                    || path == root.join("flaky/c_stat_err.lua")
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "injected symlink_metadata error",
                    ));
                }
                if path == root.join("flaky") || path == root.join("healthy") {
                    Ok(dir_meta())
                } else {
                    Ok(file_meta(16))
                }
            },
            &mut |_path| Ok("return 7\n".to_string()),
            &mut |path| Some(path.to_path_buf()),
        );

        assert_eq!(
            stat_calls.get(&root.join("flaky/b_stat_err.lua")).copied(),
            Some(1),
            "failed symlink_metadata must not be retried"
        );
        assert_eq!(
            stat_calls.get(&root.join("flaky/c_stat_err.lua")).copied(),
            Some(1),
            "failed symlink_metadata must not be retried"
        );
        for expected in [
            "flaky/a_ready.lua",
            "flaky/d_ready.lua",
            "healthy/ok.lua",
            "root_ok.lua",
        ] {
            assert!(
                scan.files
                    .iter()
                    .any(|f| f.rel == expected && matches!(f.state, ModuleFileState::Text(_))),
                "ready module {expected} must remain available"
            );
        }
        let flaky_exclusions = scan
            .exclusions
            .iter()
            .filter(|ex| ex.dir == "flaky" && ex.kind == ScanExclusionKind::WholeDir)
            .count();
        assert_eq!(
            flaky_exclusions, 1,
            "multiple symlink_metadata errors in one directory must record bounded single unknown exclusion"
        );

        let encoded = encode_scan_exclusions(&scan.exclusions);
        assert!(
            match_scan_exclusion(&encoded, "flaky/b_stat_err.lua").is_some(),
            "stat-errored candidate must classify as load/resource error, not missing"
        );
        assert!(
            match_scan_exclusion(&encoded, "flaky/c_stat_err.lua").is_some(),
            "second stat-errored candidate must also classify as load/resource error"
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "flaky2/missing.lua"),
            None,
            "whole-segment prefix safety must leave flaky2 unaffected"
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "healthy/missing.lua"),
            None,
            "unaffected complete directory must keep missing classification"
        );
        assert_eq!(
            match_scan_exclusion(&encoded, "root_missing.lua"),
            None,
            "unaffected root must keep missing classification"
        );
    }
}
