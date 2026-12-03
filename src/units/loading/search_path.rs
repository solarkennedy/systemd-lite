//! Finding unit files the way systemd does (systemd.unit(5), "Unit File Load Path"):
//! an ordered list of directories where the first file with a given name wins, masking
//! through `/dev/null` symlinks or empty files, aliases through symlinks to a file with a
//! different name, and `<unit>.wants/` / `<unit>.requires/` directories that add
//! dependencies (this is what `systemctl enable` creates from `[Install]`).

use log::warn;
use std::convert::TryInto;
use std::path::{Path, PathBuf};

use crate::units::*;

/// systemd's system-manager search path, highest precedence first. Generator directories
/// are left out: generators don't run in a container.
pub const SYSTEM_UNIT_PATH: &[&str] = &[
    "/etc/systemd/system.control",
    "/run/systemd/system.control",
    "/run/systemd/transient",
    "/etc/systemd/system",
    "/etc/systemd/system.attached",
    "/run/systemd/system",
    "/run/systemd/system.attached",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

pub fn default_unit_dirs() -> Vec<PathBuf> {
    SYSTEM_UNIT_PATH.iter().map(PathBuf::from).collect()
}

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    /// `path` is the real file (symlinks resolved), `name` the unit's canonical name: the
    /// file name of `path`, unless that isn't a unit name of the same type.
    Found { path: PathBuf, name: String },
    Masked,
    NotFound,
}

pub struct UnitSearchPath {
    dirs: Vec<PathBuf>,
}

impl UnitSearchPath {
    /// Directories that don't exist are skipped, and ones that resolve to a directory
    /// already in the list (such as `/lib` -> `/usr/lib` on merged-usr systems) are only
    /// searched once.
    pub fn new(dirs: &[PathBuf]) -> Self {
        let mut seen = Vec::new();
        let mut kept = Vec::new();
        for dir in dirs {
            let Ok(real) = std::fs::canonicalize(dir) else {
                continue;
            };
            if real.is_dir() && !seen.contains(&real) {
                seen.push(real);
                kept.push(dir.clone());
            }
        }
        UnitSearchPath { dirs: kept }
    }

    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    pub fn lookup(&self, name: &str) -> Lookup {
        for dir in &self.dirs {
            let candidate = dir.join(name);
            let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
                continue;
            };
            if is_mask(&candidate, &meta) {
                return Lookup::Masked;
            }
            let real = match std::fs::canonicalize(&candidate) {
                Ok(real) => real,
                Err(e) => {
                    warn!("Skipping {}: {}", candidate.display(), e);
                    continue;
                }
            };
            if !real.is_file() {
                continue;
            }
            let real_name = real
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let canonical = if same_unit_type(name, real_name) {
                real_name.to_owned()
            } else {
                name.to_owned()
            };
            return Lookup::Found {
                path: real,
                name: canonical,
            };
        }
        Lookup::NotFound
    }

    /// Unit names listed in `<name>.<kind>/` across all directories (`kind` is "wants" or
    /// "requires"), sorted, without duplicates. Entries masked with /dev/null are skipped.
    pub fn dependency_dir_entries(&self, name: &str, kind: &str) -> Vec<String> {
        let mut names = Vec::new();
        for dir in &self.dirs {
            let Ok(entries) = std::fs::read_dir(dir.join(format!("{}.{}", name, kind))) else {
                continue;
            };
            for entry in entries.flatten() {
                let Some(entry_name) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if let Ok(meta) = std::fs::symlink_metadata(entry.path()) {
                    if is_mask(&entry.path(), &meta) {
                        continue;
                    }
                }
                names.push(entry_name);
            }
        }
        names.sort();
        names.dedup();
        names
    }
}

fn is_mask(path: &Path, meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        if let Ok(target) = std::fs::read_link(path) {
            if target == Path::new("/dev/null") {
                return true;
            }
        }
        std::fs::canonicalize(path)
            .map(|p| p == Path::new("/dev/null"))
            .unwrap_or(false)
    } else {
        meta.is_file() && meta.len() == 0
    }
}

fn same_unit_type(a: &str, b: &str) -> bool {
    match (a.rsplit_once('.'), b.rsplit_once('.')) {
        (Some((_, sa)), Some((_, sb))) => sa == sb,
        _ => false,
    }
}

/// Read and parse one unit file. `name` is the unit's canonical name; it is also the file
/// name of `path` unless the file was linked in under another name.
pub fn parse_unit_file(path: &Path, name: &str) -> Result<Unit, String> {
    let fail = |e: ParsingErrorReason| format!("{}", ParsingError::new(e, path.to_path_buf()));
    let content = std::fs::read_to_string(path)
        .map_err(|e| fail(ParsingErrorReason::from(Box::new(e))))?;
    let parsed = parse_file(&content).map_err(fail)?;
    // The parsers take the unit name from the path's file name.
    let named_path = path.with_file_name(name);
    let unit: Unit = if name.ends_with(".service") {
        parse_service(parsed, &named_path).map_err(fail)?.try_into()?
    } else if name.ends_with(".socket") {
        parse_socket(parsed, &named_path).map_err(fail)?.try_into()?
    } else if name.ends_with(".target") {
        parse_target(parsed, &named_path).map_err(fail)?.try_into()?
    } else {
        return Err(format!("Unsupported unit type: {}", name));
    };
    Ok(unit)
}
