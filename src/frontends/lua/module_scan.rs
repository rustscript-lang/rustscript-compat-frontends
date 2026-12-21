use std::path::{Path, PathBuf};

/// Limits of the supported closed module catalog. Every limit is applied during
/// the walk, so the scan never collects an unbounded directory vector first.
/// A directory with more than [`MODULE_SCAN_MAX_DIR_ENTRIES`] entries is not
/// part of the supported root and contributes no modules; the remaining
/// directories keep the deterministic sorted depth-first order.
pub(crate) const MODULE_SCAN_MAX_DIR_ENTRIES: usize = 128;
pub(crate) const MODULE_SCAN_MAX_DIRS: usize = 64;
pub(crate) const MODULE_SCAN_MAX_FILES: usize = 64;
pub(crate) const MODULE_SCAN_MAX_DEPTH: usize = 8;
pub(crate) const MODULE_SCAN_MAX_FILE_BYTES: u64 = 65_536;
/// Threshold after which over-depth subdirectories collapse into one
/// `SubdirsOverDepth` descriptor per visited directory; total exclusions remain
/// bounded by `MODULE_SCAN_MAX_DIRS` and per-directory frontier summaries.
pub(crate) const MODULE_SCAN_MAX_EXCLUSIONS: usize = 128;

/// One path found by the bounded entry-root scan.
pub(crate) struct ModuleFile {
    pub(crate) rel: String,
    pub(crate) state: ModuleFileState,
}

pub(crate) enum ModuleFileState {
    /// Text source accepted by the scan; parse/admission run afterwards.
    Text(String),
    /// The scan rejected the file before it could become a module. The reason
    /// is only surfaced as a guest load error when the name is requested.
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScanExclusionKind {
    /// The entire directory and its descendants were skipped (e.g., over the
    /// per-directory entry limit or unreadable).
    WholeDir,
    /// Direct files in the directory were scanned, but its subdirectories
    /// exceeded `MODULE_SCAN_MAX_DEPTH`.
    SubdirsOverDepth,
    /// Sorted traversal stopped at `from_entry`; `from_entry` and all
    /// lexicographically later entries in this directory were not scanned.
    FromEntry(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ScanExclusion {
    pub(crate) dir: String,
    pub(crate) kind: ScanExclusionKind,
    pub(crate) reason: String,
}

#[derive(Default)]
pub(crate) struct ModuleScan {
    pub(crate) files: Vec<ModuleFile>,
    pub(crate) exclusions: Vec<ScanExclusion>,
}

#[derive(Clone, Copy)]
pub(crate) struct ScanEntryMeta {
    pub(crate) is_symlink: bool,
    pub(crate) is_dir: bool,
    pub(crate) is_file: bool,
    pub(crate) len: u64,
}

pub(crate) fn encode_scan_exclusions(exclusions: &[ScanExclusion]) -> Vec<u8> {
    let mut out = Vec::new();
    for ex in exclusions {
        let (tag, from_bytes): (u8, &[u8]) = match &ex.kind {
            ScanExclusionKind::WholeDir => (b'W', b""),
            ScanExclusionKind::SubdirsOverDepth => (b'D', b""),
            ScanExclusionKind::FromEntry(from) => (b'F', from.as_bytes()),
        };
        out.push(tag);
        for field in [ex.dir.as_bytes(), from_bytes, ex.reason.as_bytes()] {
            let len = u32::try_from(field.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&field[..len as usize]);
        }
    }
    out
}

pub(crate) fn scan_lua_modules(root_dir: &Path, entry_path: &Path) -> ModuleScan {
    scan_lua_modules_with(
        root_dir,
        entry_path,
        &mut |dir| {
            Ok(std::fs::read_dir(dir)?.map(|entry| {
                entry.map(|entry| {
                    (
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                    )
                })
            }))
        },
        &mut |path| {
            let meta = std::fs::symlink_metadata(path)?;
            Ok(ScanEntryMeta {
                is_symlink: meta.file_type().is_symlink(),
                is_dir: meta.is_dir(),
                is_file: meta.is_file(),
                len: meta.len(),
            })
        },
        &mut |path| std::fs::read_to_string(path),
        &mut |path| std::fs::canonicalize(path).ok(),
    )
}

pub(crate) fn scan_lua_modules_with<RD, I, SM, RS, CN>(
    root_dir: &Path,
    entry_path: &Path,
    read_dir: &mut RD,
    symlink_metadata: &mut SM,
    read_to_string: &mut RS,
    canonicalize: &mut CN,
) -> ModuleScan
where
    RD: FnMut(&Path) -> std::io::Result<I>,
    I: Iterator<Item = std::io::Result<(String, PathBuf)>>,
    SM: FnMut(&Path) -> std::io::Result<ScanEntryMeta>,
    RS: FnMut(&Path) -> std::io::Result<String>,
    CN: FnMut(&Path) -> Option<PathBuf>,
{
    struct State<'a, RD, SM, RS, CN> {
        root: &'a Path,
        entry_path: &'a Path,
        entry_canon: Option<PathBuf>,
        scan: ModuleScan,
        dirs: usize,
        global_stop: Option<String>,
        read_dir: &'a mut RD,
        symlink_metadata: &'a mut SM,
        read_to_string: &'a mut RS,
        canonicalize: &'a mut CN,
    }
    fn is_entry_file<RD, SM, RS, CN>(state: &mut State<'_, RD, SM, RS, CN>, path: &Path) -> bool
    where
        CN: FnMut(&Path) -> Option<PathBuf>,
    {
        if path == state.entry_path {
            return true;
        }
        if path.file_name() != state.entry_path.file_name() {
            return false;
        }
        match (state.entry_canon.as_deref(), (state.canonicalize)(path)) {
            (Some(entry_canon), Some(path_canon)) => entry_canon == path_canon,
            _ => false,
        }
    }
    fn walk<RD, I, SM, RS, CN>(
        state: &mut State<'_, RD, SM, RS, CN>,
        dir: &Path,
        rel_dir: &str,
        depth: usize,
    ) where
        RD: FnMut(&Path) -> std::io::Result<I>,
        I: Iterator<Item = std::io::Result<(String, PathBuf)>>,
        SM: FnMut(&Path) -> std::io::Result<ScanEntryMeta>,
        RS: FnMut(&Path) -> std::io::Result<String>,
        CN: FnMut(&Path) -> Option<PathBuf>,
    {
        if state.global_stop.is_some() {
            return;
        }
        state.dirs += 1;
        let Ok(entries) = (state.read_dir)(dir) else {
            state.scan.exclusions.push(ScanExclusion {
                dir: rel_dir.to_string(),
                kind: ScanExclusionKind::WholeDir,
                reason: "module catalog directory could not be read".to_string(),
            });
            return;
        };
        let mut items: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries {
            if items.len() >= MODULE_SCAN_MAX_DIR_ENTRIES {
                // Too many entries for this directory: it is outside the
                // supported catalog and is skipped as a whole, deterministically.
                state.scan.exclusions.push(ScanExclusion {
                    dir: rel_dir.to_string(),
                    kind: ScanExclusionKind::WholeDir,
                    reason: format!(
                        "directory exceeds the {MODULE_SCAN_MAX_DIR_ENTRIES}-entry module catalog limit"
                    ),
                });
                return;
            }
            match entry {
                Ok(entry) => items.push(entry),
                Err(_) => {
                    state.scan.exclusions.push(ScanExclusion {
                        dir: rel_dir.to_string(),
                        kind: ScanExclusionKind::WholeDir,
                        reason: "module catalog directory entry could not be read".to_string(),
                    });
                    return;
                }
            }
        }
        items.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
        let mut depth_excluded = false;
        let mut metadata_excluded = false;
        for (idx, (name, path)) in items.iter().enumerate() {
            let Ok(meta) = (state.symlink_metadata)(path) else {
                if !metadata_excluded {
                    metadata_excluded = true;
                    state.scan.exclusions.push(ScanExclusion {
                        dir: rel_dir.to_string(),
                        kind: ScanExclusionKind::WholeDir,
                        reason: "module catalog entry metadata could not be read".to_string(),
                    });
                }
                continue;
            };
            if meta.is_symlink {
                continue;
            }
            if meta.is_dir {
                if name.starts_with('.') {
                    continue;
                }
                if depth >= MODULE_SCAN_MAX_DEPTH {
                    let reason = format!(
                        "module path exceeds the {MODULE_SCAN_MAX_DEPTH}-level module catalog depth limit"
                    );
                    if state.scan.exclusions.len() < MODULE_SCAN_MAX_EXCLUSIONS {
                        let child_rel = if rel_dir.is_empty() {
                            name.clone()
                        } else {
                            format!("{rel_dir}/{name}")
                        };
                        state.scan.exclusions.push(ScanExclusion {
                            dir: child_rel,
                            kind: ScanExclusionKind::WholeDir,
                            reason,
                        });
                    } else if !depth_excluded {
                        depth_excluded = true;
                        state.scan.exclusions.push(ScanExclusion {
                            dir: rel_dir.to_string(),
                            kind: ScanExclusionKind::SubdirsOverDepth,
                            reason,
                        });
                    }
                    continue;
                }
                if state.dirs >= MODULE_SCAN_MAX_DIRS {
                    let reason = format!(
                        "module catalog directory limit ({MODULE_SCAN_MAX_DIRS}) exceeded"
                    );
                    state.scan.exclusions.push(ScanExclusion {
                        dir: rel_dir.to_string(),
                        kind: ScanExclusionKind::FromEntry(name.clone()),
                        reason: reason.clone(),
                    });
                    state.global_stop = Some(reason);
                    return;
                }
                if state.scan.files.len() >= MODULE_SCAN_MAX_FILES {
                    let reason = format!(
                        "module catalog file limit ({MODULE_SCAN_MAX_FILES}) exceeded"
                    );
                    state.scan.exclusions.push(ScanExclusion {
                        dir: rel_dir.to_string(),
                        kind: ScanExclusionKind::FromEntry(name.clone()),
                        reason: reason.clone(),
                    });
                    state.global_stop = Some(reason);
                    return;
                }
                let child_rel = if rel_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{rel_dir}/{name}")
                };
                walk(state, path, &child_rel, depth + 1);
                if let Some(reason) = state.global_stop.clone() {
                    if let Some((next_name, _)) = items[idx + 1..]
                        .iter()
                        .find(|(_, next_path)| !is_entry_file(state, next_path))
                    {
                        state.scan.exclusions.push(ScanExclusion {
                            dir: rel_dir.to_string(),
                            kind: ScanExclusionKind::FromEntry(next_name.clone()),
                            reason,
                        });
                    }
                    return;
                }
            } else if meta.is_file {
                if path.extension().and_then(|e| e.to_str()) != Some("lua") {
                    continue;
                }
                if is_entry_file(state, path) {
                    continue;
                }
                if state.scan.files.len() >= MODULE_SCAN_MAX_FILES {
                    let reason = format!(
                        "module catalog file limit ({MODULE_SCAN_MAX_FILES}) exceeded"
                    );
                    state.scan.exclusions.push(ScanExclusion {
                        dir: rel_dir.to_string(),
                        kind: ScanExclusionKind::FromEntry(name.clone()),
                        reason: reason.clone(),
                    });
                    state.global_stop = Some(reason);
                    return;
                }
                let Some(rel) = module_rel_path(state.root, path) else {
                    continue;
                };
                if meta.len > MODULE_SCAN_MAX_FILE_BYTES {
                    state.scan.files.push(ModuleFile {
                        rel,
                        state: ModuleFileState::Rejected(format!(
                            "source file is {} bytes, over the {MODULE_SCAN_MAX_FILE_BYTES}-byte module limit",
                            meta.len
                        )),
                    });
                    continue;
                }
                match (state.read_to_string)(path) {
                    Ok(text)
                        if !text.as_bytes().contains(&0)
                            && !text.as_bytes().starts_with(b"\x1b") =>
                    {
                        state.scan.files.push(ModuleFile {
                            rel,
                            state: ModuleFileState::Text(text),
                        });
                    }
                    Ok(_) => state.scan.files.push(ModuleFile {
                        rel,
                        state: ModuleFileState::Rejected(
                            "file is not a text Lua source (NUL byte or bytecode header)"
                                .to_string(),
                        ),
                    }),
                    Err(_) => state.scan.files.push(ModuleFile {
                        rel,
                        state: ModuleFileState::Rejected(
                            "file could not be read as UTF-8 text".to_string(),
                        ),
                    }),
                }
            }
        }
    }
    let entry_canon = canonicalize(entry_path);
    let mut state = State {
        root: root_dir,
        entry_path,
        entry_canon,
        scan: ModuleScan::default(),
        dirs: 0,
        global_stop: None,
        read_dir,
        symlink_metadata,
        read_to_string,
        canonicalize,
    };
    walk(&mut state, root_dir, "", 0);
    state.scan
}

fn module_rel_path(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    Some(
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}
