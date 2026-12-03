//! `systemctl`, as far as it can work without a running manager.
//!
//! The verbs here only manage symlinks under `/etc/systemd/system`, exactly like
//! systemd's own offline mode, so they work at image build time (`RUN systemctl enable
//! nginx` in a Dockerfile) and take `--root=DIR` for building a tree from outside:
//!
//! - `enable` / `disable`: create / remove the links described by `[Install]`
//!   (`WantedBy=` → `<target>.wants/`, `RequiredBy=` → `<target>.requires/`, `Alias=`,
//!   and `Also=` recursively)
//! - `mask` / `unmask`: link the unit to `/dev/null` / remove that link
//! - `is-enabled`, `get-default`, `set-default`
//!
//! Verbs that need a running manager (`start`, `status`, `daemon-reload`, ...) are not
//! implemented yet and fail the way systemd's systemctl fails without systemd running.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use crate::units::{parse_file, split_list, SYSTEM_UNIT_PATH};

const CONFIG_DIR: &str = "/etc/systemd/system";
const RUNTIME_DIR: &str = "/run/systemd/system";
const UNIT_SUFFIXES: &[&str] = &[
    ".service", ".socket", ".target", ".timer", ".path", ".mount", ".automount", ".swap",
    ".slice", ".scope", ".device",
];

const USAGE: &str = "systemctl [OPTIONS...] COMMAND [UNIT...]

Unit file commands (work without a running manager):
  enable UNIT...       Create the links described by the units' [Install] sections
  disable UNIT...      Remove those links
  mask UNIT...         Link units to /dev/null so they can't be started
  unmask UNIT...       Remove that link
  is-enabled UNIT...   Print whether units are enabled
  get-default          Print the default target
  set-default TARGET   Set the default target

Options:
  --root=DIR           Operate on the tree under DIR
  -f --force           enable: replace conflicting links
  -q --quiet           Print less
  --now, --no-reload, --system, --no-pager, --no-ask-password
                       Accepted for compatibility; have no effect offline
  -h --help            Show this help
  --version            Show the version";

#[derive(Debug)]
struct Error(String);

impl<T: std::fmt::Display> From<T> for Error {
    fn from(e: T) -> Self {
        Error(e.to_string())
    }
}

/// Runs systemctl with `args` (without argv[0]) and returns the exit code.
pub fn run(args: impl IntoIterator<Item = String>) -> i32 {
    let mut ctx = Ctx {
        root: PathBuf::from("/"),
        quiet: false,
        force: false,
    };
    let mut words = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{}", USAGE);
                return 0;
            }
            "--version" => {
                println!("systemctl (systemd-lite {})", env!("CARGO_PKG_VERSION"));
                return 0;
            }
            "-q" | "--quiet" => ctx.quiet = true,
            "-f" | "--force" => ctx.force = true,
            "--root" => match args.next() {
                Some(dir) => ctx.root = PathBuf::from(dir),
                None => return fail("--root needs a directory"),
            },
            "--now" => warn("--now has no effect without a running manager; units were not started or stopped"),
            "--system" | "--no-reload" | "--no-pager" | "--no-ask-password" | "--no-block"
            | "--no-legend" | "--full" | "-l" => {}
            "--user" | "--global" => return fail("--user and --global are not supported"),
            _ if arg.starts_with("--root=") => ctx.root = PathBuf::from(&arg["--root=".len()..]),
            _ if arg.starts_with('-') => return fail(&format!("unknown option {}", arg)),
            _ => words.push(arg),
        }
    }
    let Some((verb, names)) = words.split_first() else {
        eprintln!("{}", USAGE);
        return 1;
    };
    let names: Vec<String> = names.iter().map(|n| unit_name(n)).collect();

    let result = match verb.as_str() {
        "enable" | "reenable" | "preset" => need_names(verb, &names).and_then(|_| {
            if verb == "reenable" {
                names.iter().try_for_each(|n| ctx.disable(n))?;
            }
            let mut seen = HashSet::new();
            names.iter().try_for_each(|n| ctx.enable(n, &mut seen))?;
            Ok(0)
        }),
        "disable" => need_names(verb, &names).and_then(|_| {
            names.iter().try_for_each(|n| ctx.disable(n))?;
            Ok(0)
        }),
        "mask" => need_names(verb, &names).and_then(|_| {
            names.iter().try_for_each(|n| ctx.mask(n))?;
            Ok(0)
        }),
        "unmask" => need_names(verb, &names).and_then(|_| {
            names.iter().try_for_each(|n| ctx.unmask(n))?;
            Ok(0)
        }),
        "is-enabled" => need_names(verb, &names).and_then(|_| ctx.is_enabled(&names)),
        "get-default" => ctx.get_default(),
        "set-default" => match names.as_slice() {
            [target] => ctx.set_default(target).map(|_| 0),
            _ => Err(Error("set-default needs exactly one target".into())),
        },
        "is-system-running" => {
            if manager_running() {
                Err(Error(
                    "is-system-running: querying the running systemd-lite is not implemented yet"
                        .into(),
                ))
            } else {
                println!("offline");
                Ok(1)
            }
        }
        _ if ctx.root != Path::new("/") => Err(Error(format!(
            "Verb '{}' cannot be used with --root= or --image=.",
            verb
        ))),
        _ => Err(Error(if manager_running() {
            format!(
                "{}: talking to the running systemd-lite is not implemented yet",
                verb
            )
        } else {
            "System has not been booted with systemd-lite as init system (PID 1). Can't operate."
                .into()
        })),
    };
    match result {
        Ok(code) => code,
        Err(Error(msg)) => fail(&msg),
    }
}

fn fail(msg: &str) -> i32 {
    eprintln!("{}", msg);
    1
}

fn warn(msg: &str) {
    eprintln!("Warning: {}", msg);
}

fn need_names(verb: &str, names: &[String]) -> Result<(), Error> {
    if names.is_empty() {
        Err(Error(format!("Too few arguments: {} needs at least one unit", verb)))
    } else {
        Ok(())
    }
}

/// `nginx` means `nginx.service`, as in systemctl.
fn unit_name(name: &str) -> String {
    if UNIT_SUFFIXES.iter().any(|s| name.ends_with(s)) {
        name.to_owned()
    } else {
        format!("{}.service", name)
    }
}

/// True if PID 1 is this same binary, i.e. systemd-lite runs as init.
fn manager_running() -> bool {
    match (std::fs::read_link("/proc/1/exe"), std::env::current_exe()) {
        (Ok(init), Ok(me)) => init == me,
        _ => false,
    }
}

/// Remove `.` and `..` lexically. Paths here are inside the root and must not escape it.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

#[derive(Default)]
struct InstallInfo {
    wanted_by: Vec<String>,
    required_by: Vec<String>,
    alias: Vec<String>,
    also: Vec<String>,
}

impl InstallInfo {
    fn is_empty(&self) -> bool {
        self.wanted_by.is_empty()
            && self.required_by.is_empty()
            && self.alias.is_empty()
            && self.also.is_empty()
    }
}

enum Found {
    /// `real` is the unit file with symlinks resolved, as a path inside the root.
    File { real: PathBuf },
    /// Path of the mask (link to /dev/null or empty file), inside the root.
    Masked(PathBuf),
    NotFound,
}

struct Ctx {
    root: PathBuf,
    quiet: bool,
    force: bool,
}

impl Ctx {
    /// Where an absolute path inside the root is on this machine.
    fn host(&self, path: &Path) -> PathBuf {
        self.root.join(path.strip_prefix("/").unwrap_or(path))
    }

    fn info(&self, msg: String) {
        if !self.quiet {
            eprintln!("{}", msg);
        }
    }

    fn is_mask(&self, path: &Path) -> bool {
        let host = self.host(path);
        match std::fs::symlink_metadata(&host) {
            Ok(m) if m.file_type().is_symlink() => {
                std::fs::read_link(&host).map(|t| t == Path::new("/dev/null")).unwrap_or(false)
            }
            Ok(m) => m.is_file() && m.len() == 0,
            Err(_) => false,
        }
    }

    /// Follow symlinks inside the root (absolute link targets are relative to the root,
    /// not this machine). None if the chain is dangling or too long.
    fn resolve(&self, path: &Path) -> Option<PathBuf> {
        let mut cur = normalize(path);
        for _ in 0..32 {
            let host = self.host(&cur);
            let meta = std::fs::symlink_metadata(&host).ok()?;
            if !meta.file_type().is_symlink() {
                return Some(cur);
            }
            let target = std::fs::read_link(&host).ok()?;
            cur = if target.is_absolute() {
                normalize(&target)
            } else {
                normalize(&cur.parent().unwrap_or(Path::new("/")).join(target))
            };
        }
        None
    }

    fn find(&self, name: &str) -> Found {
        for dir in SYSTEM_UNIT_PATH {
            let path = Path::new(dir).join(name);
            if std::fs::symlink_metadata(self.host(&path)).is_err() {
                continue;
            }
            if self.is_mask(&path) {
                return Found::Masked(path);
            }
            if let Some(real) = self.resolve(&path) {
                if self.host(&real).is_file() {
                    return Found::File { real };
                }
            }
        }
        Found::NotFound
    }

    fn find_file(&self, name: &str) -> Result<PathBuf, Error> {
        if name.contains('@') {
            return Err(Error(format!(
                "{}: template units are not supported yet",
                name
            )));
        }
        match self.find(name) {
            Found::File { real } => Ok(real),
            Found::Masked(at) => Err(Error(format!(
                "Failed to enable unit, unit {} is masked.",
                at.display()
            ))),
            Found::NotFound => Err(Error(format!("Unit file {} does not exist.", name))),
        }
    }

    fn install_info(&self, real: &Path) -> Result<InstallInfo, Error> {
        let content = std::fs::read_to_string(self.host(real))
            .map_err(|e| Error(format!("{}: {}", real.display(), e)))?;
        let parsed = parse_file(&content).map_err(|e| Error(format!("{:?}", e)))?;
        let Some(section) = parsed.get("[Install]") else {
            return Ok(InstallInfo::default());
        };
        let list = |key: &str| split_list(section.get(key).cloned().unwrap_or_default());
        Ok(InstallInfo {
            wanted_by: list("WANTEDBY"),
            required_by: list("REQUIREDBY"),
            alias: list("ALIAS"),
            also: list("ALSO").iter().map(|n| unit_name(n)).collect(),
        })
    }

    /// Every link `enable` creates for this unit (they all point at the unit file).
    fn install_links(&self, name: &str, info: &InstallInfo) -> Vec<PathBuf> {
        let config = Path::new(CONFIG_DIR);
        let mut links: Vec<PathBuf> = info.alias.iter().map(|a| config.join(a)).collect();
        for t in &info.wanted_by {
            links.push(config.join(format!("{}.wants", t)).join(name));
        }
        for t in &info.required_by {
            links.push(config.join(format!("{}.requires", t)).join(name));
        }
        links
    }

    fn link(&self, at: &Path, target: &Path) -> Result<(), Error> {
        let host = self.host(at);
        if let Ok(meta) = std::fs::symlink_metadata(&host) {
            let same = meta.file_type().is_symlink()
                && std::fs::read_link(&host).map(|t| t == target).unwrap_or(false);
            if same {
                return Ok(());
            }
            if !self.force {
                return Err(Error(format!(
                    "Failed to enable unit: File {} already exists (use --force to replace it).",
                    at.display()
                )));
            }
            std::fs::remove_file(&host)?;
        }
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(target, &host)
            .map_err(|e| Error(format!("Creating {}: {}", at.display(), e)))?;
        self.info(format!(
            "Created symlink {} \u{2192} {}.",
            at.display(),
            target.display()
        ));
        Ok(())
    }

    fn remove_link(&self, at: &Path) -> Result<(), Error> {
        let host = self.host(at);
        match std::fs::symlink_metadata(&host) {
            Ok(m) if m.file_type().is_symlink() => {
                std::fs::remove_file(&host)?;
                self.info(format!("Removed \"{}\".", at.display()));
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn enable(&self, name: &str, seen: &mut HashSet<String>) -> Result<(), Error> {
        if !seen.insert(name.to_owned()) {
            return Ok(());
        }
        let real = self.find_file(name)?;
        let info = self.install_info(&real)?;
        if info.is_empty() {
            warn(&format!(
                "The unit file {} has no installation config (WantedBy=, RequiredBy=, Also=, \
                 Alias= in [Install]). It is not meant to be enabled or disabled with systemctl.",
                name
            ));
            return Ok(());
        }
        for at in self.install_links(name, &info) {
            self.link(&at, &real)?;
        }
        for other in &info.also {
            self.enable(other, seen)?;
        }
        Ok(())
    }

    /// Remove `name` from every `.wants/` and `.requires/` directory in the config dir, plus
    /// the unit's `Alias=` links, and disable its `Also=` units.
    fn disable(&self, name: &str) -> Result<(), Error> {
        let info = match self.find(name) {
            Found::File { real } => self.install_info(&real)?,
            Found::Masked(_) => InstallInfo::default(),
            Found::NotFound => {
                return Err(Error(format!("Unit file {} does not exist.", name)));
            }
        };
        let config = Path::new(CONFIG_DIR);
        if let Ok(entries) = std::fs::read_dir(self.host(config)) {
            let mut dirs: Vec<_> = entries
                .flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_owned))
                .filter(|n| n.ends_with(".wants") || n.ends_with(".requires"))
                .collect();
            dirs.sort();
            for dir in dirs {
                self.remove_link(&config.join(dir).join(name))?;
            }
        }
        for alias in &info.alias {
            if !self.is_mask(&config.join(alias)) {
                self.remove_link(&config.join(alias))?;
            }
        }
        for other in &info.also {
            if other != name {
                self.disable(other)?;
            }
        }
        Ok(())
    }

    fn mask(&self, name: &str) -> Result<(), Error> {
        let at = Path::new(CONFIG_DIR).join(name);
        if self.is_mask(&at) {
            return Ok(());
        }
        let host = self.host(&at);
        if let Ok(meta) = std::fs::symlink_metadata(&host) {
            if !meta.file_type().is_symlink() {
                return Err(Error(format!(
                    "Failed to mask unit: File {} already exists.",
                    at.display()
                )));
            }
            std::fs::remove_file(&host)?;
        }
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink("/dev/null", &host)?;
        self.info(format!("Created symlink {} \u{2192} /dev/null.", at.display()));
        Ok(())
    }

    fn unmask(&self, name: &str) -> Result<(), Error> {
        let at = Path::new(CONFIG_DIR).join(name);
        let host = self.host(&at);
        let is_null_link = std::fs::symlink_metadata(&host)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
            && self.is_mask(&at);
        if is_null_link {
            self.remove_link(&at)?;
        }
        Ok(())
    }

    /// Prints one state per unit. Like systemd, exits 0 if at least one of them is
    /// enabled (or static, or an alias), 1 otherwise.
    fn is_enabled(&self, names: &[String]) -> Result<i32, Error> {
        let mut code = 1;
        for name in names {
            let state = if self.is_mask(&Path::new(CONFIG_DIR).join(name)) {
                "masked"
            } else if self.is_mask(&Path::new(RUNTIME_DIR).join(name)) {
                "masked-runtime"
            } else {
                match self.find(name) {
                    Found::Masked(_) => "masked",
                    Found::NotFound => "not-found",
                    Found::File { real } if real.file_name() != Some(name.as_ref()) => "alias",
                    Found::File { real } => {
                        let info = self.install_info(&real)?;
                        let enabled = self
                            .install_links(name, &info)
                            .iter()
                            .any(|l| std::fs::symlink_metadata(self.host(l)).is_ok());
                        if enabled {
                            "enabled"
                        } else if info.is_empty() {
                            "static"
                        } else {
                            "disabled"
                        }
                    }
                }
            };
            if matches!(state, "enabled" | "static" | "alias") {
                code = 0;
            }
            if !self.quiet {
                println!("{}", state);
            }
        }
        Ok(code)
    }

    fn get_default(&self) -> Result<i32, Error> {
        match self.find("default.target") {
            Found::File { real } => {
                let name = real.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                println!("{}", name);
                Ok(0)
            }
            _ => Err(Error("No default target is set".into())),
        }
    }

    fn set_default(&self, target: &str) -> Result<(), Error> {
        if !target.ends_with(".target") {
            return Err(Error(format!("{} is not a target unit", target)));
        }
        let real = self.find_file(target)?;
        let at = Path::new(CONFIG_DIR).join("default.target");
        let host = self.host(&at);
        if let Ok(meta) = std::fs::symlink_metadata(&host) {
            if !meta.file_type().is_symlink() {
                return Err(Error(format!("{} exists and is not a symlink", at.display())));
            }
            std::fs::remove_file(&host)?;
            self.info(format!("Removed \"{}\".", at.display()));
        }
        if let Some(parent) = host.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(&real, &host)?;
        self.info(format!(
            "Created symlink {} \u{2192} {}.",
            at.display(),
            real.display()
        ));
        Ok(())
    }
}
