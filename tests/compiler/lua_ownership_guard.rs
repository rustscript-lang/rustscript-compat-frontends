//! Residual consumer guard; the owner module and Rust privacy are the primary barrier.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

const OWNER_FILES: &[&str] = &[
    "src/frontends/lua/heap.rs",
    "src/frontends/lua/heap/table.rs",
    "src/frontends/lua/host_owner.rs",
    "src/lib.rs",
];

// These are raw substrings, including in comments and strings. Borrowing the
// immutable catalog and its schemas in the planner requires no owner token.
const DENIED_TOKENS: &[&str] = &[
    "HeapOwnerCapability",
    "HostApiBuilder",
    "HostApiCatalog::",
    "HostFunctionDescriptor",
    "HostFunctionRegistry",
    "HostModuleDescriptor",
    "LuaHeap::new",
    "install_lua_runtime",
    "install_owned_heap",
    "pd_host_function",
    "register_catalog",
    "register_exact",
    "register_lua_hosts",
];

const MAX_ENTRIES: usize = 4_096;
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_TOKEN_CHECKS: usize = 32_768;

fn rust_sources(root: &Path) -> Vec<String> {
    let mut pending = vec![String::from("src")];
    let mut sources = Vec::new();
    let mut remaining_entries = MAX_ENTRIES;
    assert!(fs::symlink_metadata(root.join("src")).unwrap().is_dir());
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(root.join(&directory))
            .unwrap_or_else(|error| panic!("read {directory}: {error}"));
        for entry in entries {
            remaining_entries = remaining_entries
                .checked_sub(1)
                .expect("source entry limit");
            let entry = entry.unwrap_or_else(|error| panic!("read entry in {directory}: {error}"));
            let name = entry.file_name().into_string().expect("UTF-8 source path");
            let path = format!("{directory}/{name}");
            let kind = entry
                .file_type()
                .unwrap_or_else(|error| panic!("stat {path}: {error}"));
            if kind.is_dir() {
                pending.push(path);
            } else {
                assert!(!kind.is_symlink(), "unexpected symlink under src: {path}");
                if path.ends_with(".rs") {
                    assert!(kind.is_file(), "not a regular source file: {path}");
                    sources.push(path);
                }
            }
        }
    }
    sources.sort_unstable();
    sources
}

fn check_allowlist(sources: &[String]) -> Result<(), String> {
    let mut owners = OWNER_FILES.to_vec();
    owners.sort_unstable();
    for pair in owners.windows(2) {
        if pair[0] == pair[1] {
            return Err(format!("duplicate owner path: {}", pair[0]));
        }
    }
    for owner in owners {
        if sources
            .binary_search_by(|path| path.as_str().cmp(owner))
            .is_err()
        {
            return Err(format!("missing owner file: {owner}"));
        }
    }
    Ok(())
}

fn denied_token(path: &str, text: &str) -> Option<&'static str> {
    if OWNER_FILES.contains(&path) {
        return None;
    }
    DENIED_TOKENS
        .iter()
        .copied()
        .find(|token| text.contains(token))
}

#[test]
fn production_sources_are_consumer_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sources = rust_sources(root);
    assert!(!sources.is_empty(), "no Rust sources under src/");
    check_allowlist(&sources).unwrap_or_else(|error| panic!("{error}"));
    let checks = sources
        .len()
        .checked_mul(DENIED_TOKENS.len())
        .expect("token check overflow");
    assert!(checks <= MAX_TOKEN_CHECKS, "source token check limit");
    let mut remaining_bytes = MAX_BYTES;
    for path in sources {
        let mut text = String::new();
        let read = File::open(root.join(&path))
            .and_then(|file| {
                file.take(
                    remaining_bytes
                        .checked_add(1)
                        .expect("source byte limit overflow"),
                )
                .read_to_string(&mut text)
            })
            .unwrap_or_else(|error| panic!("read {path}: {error}"));
        remaining_bytes = remaining_bytes
            .checked_sub(u64::try_from(read).expect("source byte count overflow"))
            .unwrap_or_else(|| panic!("source byte limit at {path}"));
        if let Some(token) = denied_token(&path, &text) {
            panic!("{path} is a consumer frontend and must not use owner token {token}");
        }
    }
}

#[test]
fn runtime_owner_allowlist_is_exact_files() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    check_allowlist(&rust_sources(root)).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(
        OWNER_FILES,
        [
            "src/frontends/lua/heap.rs",
            "src/frontends/lua/heap/table.rs",
            "src/frontends/lua/host_owner.rs",
            "src/lib.rs",
        ]
    );
    for token in DENIED_TOKENS {
        let raw_comment = format!("// {token}");
        let raw_literal = format!("const NOTE: &str = \"{token}\";");
        for owner in OWNER_FILES {
            assert_eq!(denied_token(owner, &raw_comment), None, "{owner}");
            let extra = format!("{owner}.extra.rs");
            assert_eq!(denied_token(&extra, &raw_comment), Some(*token), "{extra}");
        }
        for consumer in [
            "src/frontends/lua/consumer.rs",
            "src/frontends/lua/heap/consumer.rs",
            "src/other/host_owner.rs",
            "src/bin/pd-vm-compat-run.rs",
        ] {
            assert_eq!(
                denied_token(consumer, &raw_literal),
                Some(*token),
                "{consumer}"
            );
        }
    }
}
