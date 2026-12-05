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
    /// Not on disk, but one of systemd-lite's built-in units (see [`BUILTIN_UNITS`]).
    Builtin { name: String },
    Masked,
    NotFound,
}

/// Standard targets, used when the image has no file for them. A container image usually
/// doesn't contain the systemd package, so `multi-user.target` and friends don't exist,
/// yet application packages still hook into them (`WantedBy=multi-user.target`,
/// `After=network-online.target`). These keep systemd's structure and ordering between
/// the targets but pull in nothing else: in a container, file systems are mounted and
/// the network is up before we start.
pub const BUILTIN_UNITS: &[(&str, &str)] = &[
    (
        "multi-user.target",
        "[Unit]\nDescription=Multi-User System\nRequires=basic.target\nAfter=basic.target\n",
    ),
    (
        "graphical.target",
        "[Unit]\nDescription=Graphical Interface\nRequires=multi-user.target\nAfter=multi-user.target\n",
    ),
    (
        "basic.target",
        "[Unit]\nDescription=Basic System\nRequires=sysinit.target\n\
         Wants=sockets.target timers.target paths.target slices.target\n\
         After=sysinit.target sockets.target paths.target slices.target timers.target\n",
    ),
    (
        "sysinit.target",
        "[Unit]\nDescription=System Initialization\nWants=local-fs.target swap.target\n\
         After=local-fs.target swap.target\n",
    ),
    ("sockets.target", "[Unit]\nDescription=Sockets\n"),
    ("timers.target", "[Unit]\nDescription=Timers\n"),
    ("paths.target", "[Unit]\nDescription=Path Units\n"),
    ("slices.target", "[Unit]\nDescription=Slice Units\n"),
    ("swap.target", "[Unit]\nDescription=Swaps\n"),
    ("local-fs-pre.target", "[Unit]\nDescription=Preparation for Local File Systems\n"),
    (
        "local-fs.target",
        "[Unit]\nDescription=Local File Systems\nAfter=local-fs-pre.target\n",
    ),
    ("remote-fs-pre.target", "[Unit]\nDescription=Preparation for Remote File Systems\n"),
    (
        "remote-fs.target",
        "[Unit]\nDescription=Remote File Systems\nAfter=remote-fs-pre.target\n",
    ),
    ("network-pre.target", "[Unit]\nDescription=Preparation for Network\n"),
    (
        "network.target",
        "[Unit]\nDescription=Network\nAfter=network-pre.target\n",
    ),
    (
        "network-online.target",
        "[Unit]\nDescription=Network is Online\nAfter=network.target\n",
    ),
    ("nss-lookup.target", "[Unit]\nDescription=Host and Network Name Lookups\n"),
    ("nss-user-lookup.target", "[Unit]\nDescription=User and Group Name Lookups\n"),
    ("time-set.target", "[Unit]\nDescription=System Time Set\n"),
    (
        "time-sync.target",
        "[Unit]\nDescription=System Time Synchronized\nAfter=time-set.target\n",
    ),
    ("getty.target", "[Unit]\nDescription=Login Prompts\n"),
    ("rpcbind.target", "[Unit]\nDescription=RPC Port Mapper\n"),
];

/// `default.target` falls back to `multi-user.target`, as on most systems.
const BUILTIN_DEFAULT_TARGET: &str = "multi-user.target";

pub fn builtin_unit(name: &str) -> Option<&'static str> {
    BUILTIN_UNITS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, content)| *content)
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
        let name = if name == "default.target" {
            BUILTIN_DEFAULT_TARGET
        } else {
            name
        };
        if builtin_unit(name).is_some() {
            return Lookup::Builtin {
                name: name.to_owned(),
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

/// The name a unit is loaded under: the real unit for an alias (`default.target` ->
/// `multi-user.target`), otherwise `name` itself.
pub fn canonical_unit_name(dirs: &[PathBuf], name: &str) -> String {
    match UnitSearchPath::new(dirs).lookup(name) {
        Lookup::Found { name, .. } | Lookup::Builtin { name } => name,
        Lookup::Masked | Lookup::NotFound => name.to_owned(),
    }
}

/// Read and parse one unit file. `name` is the unit's canonical name; it is also the file
/// name of `path` unless the file was linked in under another name.
pub fn parse_unit_file(path: &Path, name: &str) -> Result<Unit, String> {
    let content = std::fs::read_to_string(path).map_err(|e| {
        format!(
            "{}",
            ParsingError::new(ParsingErrorReason::from(Box::new(e)), path.to_path_buf())
        )
    })?;
    parse_unit_content(&content, path, name)
}

/// Load one of the [`BUILTIN_UNITS`].
pub fn parse_builtin_unit(name: &str) -> Result<Unit, String> {
    let content = builtin_unit(name).ok_or_else(|| format!("No built-in unit {}", name))?;
    parse_unit_content(content, &Path::new("/builtin").join(name), name)
}

/// `path` is only used for messages and, with `name`, to tell the parsers the unit name.
fn parse_unit_content(content: &str, path: &Path, name: &str) -> Result<Unit, String> {
    let fail = |e: ParsingErrorReason| format!("{}", ParsingError::new(e, path.to_path_buf()));
    let parsed = parse_file(content).map_err(fail)?;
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
