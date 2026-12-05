//! Condition*= and Assert*= (systemd.unit(5)), checked right before a unit starts.
//!
//! A failed condition skips the unit: it is not started, but that is not an error and
//! units depending on it still start. A failed assertion fails the unit. Within each
//! group, all plain checks must hold, and if there are trigger checks (`|` prefix) at
//! least one of those must hold too. `!` negates a check.

use log::warn;
use std::path::Path;

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct Condition {
    /// The name after Condition/Assert, upper-cased: "PATHEXISTS", "VIRTUALIZATION", ...
    pub kind: String,
    pub value: String,
    pub trigger: bool,
    pub negate: bool,
    pub assert: bool,
}

/// systemd's spelling of the condition names, for messages (keys are upper-cased when parsed).
const NAMES: &[&str] = &[
    "PathExists", "PathExistsGlob", "PathIsDirectory", "PathIsSymbolicLink",
    "PathIsMountPoint", "PathIsReadWrite", "PathIsEncrypted", "DirectoryNotEmpty",
    "FileNotEmpty", "FileIsExecutable", "User", "Group", "Host", "KernelCommandLine",
    "KernelVersion", "Virtualization", "Architecture", "Environment", "Security",
    "Capability", "ACPower", "NeedsUpdate", "FirstBoot", "ControlGroupController",
    "Memory", "CPUs", "OSRelease", "MemoryPressure", "CPUPressure", "IOPressure",
    "Credential", "Firmware", "CPUFeature",
];

impl std::fmt::Display for Condition {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let name = NAMES
            .iter()
            .find(|n| n.eq_ignore_ascii_case(&self.kind))
            .copied()
            .unwrap_or(&self.kind);
        write!(
            f,
            "{}{}={}{}{}",
            if self.assert { "Assert" } else { "Condition" },
            name,
            if self.trigger { "|" } else { "" },
            if self.negate { "!" } else { "" },
            self.value
        )
    }
}

/// Parse one `ConditionFoo=` / `AssertFoo=` assignment. `key` is upper-cased.
pub fn parse_condition(key: &str, value: &str) -> Option<Condition> {
    let (assert, kind) = if let Some(k) = key.strip_prefix("CONDITION") {
        (false, k)
    } else if let Some(k) = key.strip_prefix("ASSERT") {
        (true, k)
    } else {
        return None;
    };
    let mut value = value.trim();
    let trigger = value.starts_with('|');
    if trigger {
        value = value[1..].trim_start();
    }
    let negate = value.starts_with('!');
    if negate {
        value = value[1..].trim_start();
    }
    Some(Condition {
        kind: kind.to_owned(),
        value: value.to_owned(),
        trigger,
        negate,
        assert,
    })
}

pub enum Outcome {
    Met,
    /// Skip the unit; the string describes what didn't hold.
    ConditionFailed(String),
    /// Fail the unit.
    AssertFailed(String),
}

pub fn evaluate(conditions: &[Condition]) -> Outcome {
    for assert in [true, false] {
        let group: Vec<&Condition> = conditions.iter().filter(|c| c.assert == assert).collect();
        let mut triggers_seen = false;
        let mut trigger_met = false;
        let mut failed_triggers = Vec::new();
        for c in &group {
            let held = holds(c);
            if c.trigger {
                triggers_seen = true;
                trigger_met |= held;
                if !held {
                    failed_triggers.push(c.to_string());
                }
            } else if !held {
                let msg = format!("{} not met", c);
                return if assert {
                    Outcome::AssertFailed(msg)
                } else {
                    Outcome::ConditionFailed(msg)
                };
            }
        }
        if triggers_seen && !trigger_met {
            let msg = format!("none of {} met", failed_triggers.join(", "));
            return if assert {
                Outcome::AssertFailed(msg)
            } else {
                Outcome::ConditionFailed(msg)
            };
        }
    }
    Outcome::Met
}

fn holds(c: &Condition) -> bool {
    let result = match check(&c.kind, &c.value) {
        Ok(b) => b,
        Err(e) => {
            warn!("{}: {}; treating it as met", c, e);
            return true;
        }
    };
    result != c.negate
}

fn check(kind: &str, v: &str) -> Result<bool, String> {
    let p = Path::new(v);
    Ok(match kind {
        "PATHEXISTS" => p.exists(),
        "PATHEXISTSGLOB" => glob_exists(v),
        "PATHISDIRECTORY" => p.is_dir(),
        "PATHISSYMBOLICLINK" => p.is_symlink(),
        "PATHISMOUNTPOINT" => is_mount_point(p),
        "PATHISREADWRITE" => nix::sys::statvfs::statvfs(p)
            .map(|s| !s.flags().contains(nix::sys::statvfs::FsFlags::ST_RDONLY))
            .unwrap_or(false),
        "PATHISENCRYPTED" => false,
        "DIRECTORYNOTEMPTY" => std::fs::read_dir(p)
            .map(|mut d| d.any(|e| e.map(|e| !e.file_name().to_string_lossy().starts_with('.')).unwrap_or(false)))
            .unwrap_or(false),
        "FILENOTEMPTY" => std::fs::metadata(p).map(|m| m.is_file() && m.len() > 0).unwrap_or(false),
        "FILEISEXECUTABLE" => {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p)
                .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                .unwrap_or(false)
        }
        "USER" => user_matches(v),
        "GROUP" => group_matches(v),
        "HOST" => host_matches(v),
        "KERNELCOMMANDLINE" => kernel_command_line_has(v),
        "KERNELVERSION" => kernel_version_matches(v),
        "VIRTUALIZATION" => virtualization_matches(v),
        "ARCHITECTURE" => architecture_matches(v),
        "ENVIRONMENT" => match v.split_once('=') {
            Some((k, val)) => std::env::var(k).map(|x| x == val).unwrap_or(false),
            None => std::env::var_os(v).is_some(),
        },
        "SECURITY" => security_enabled(v),
        "CAPABILITY" => has_capability(v)?,
        "ACPOWER" => ac_power() == parse_bool(v)?,
        "NEEDSUPDATE" => needs_update(v),
        "FIRSTBOOT" => first_boot() == parse_bool(v)?,
        "CONTROLGROUPCONTROLLER" => cgroup_controllers_present(v),
        "MEMORY" => compare_number(v, total_memory()?, true)?,
        "CPUS" => compare_number(v, num_cpus() as u64, false)?,
        "OSRELEASE" => os_release_matches(v)?,
        // no pressure information in a container: never block on it
        "MEMORYPRESSURE" | "CPUPRESSURE" | "IOPRESSURE" => true,
        "CREDENTIAL" => false,
        other => return Err(format!("unsupported condition type {}", other)),
    })
}

fn parse_bool(v: &str) -> Result<bool, String> {
    match v.to_ascii_lowercase().as_str() {
        "1" | "yes" | "true" | "on" => Ok(true),
        "0" | "no" | "false" | "off" => Ok(false),
        _ => Err(format!("not a boolean: {}", v)),
    }
}

/// Shell-style match of one name against a pattern with `*`, `?` and `[...]`.
pub fn fnmatch(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some('[') => {
                let Some(end) = p.iter().skip(1).position(|c| *c == ']').map(|i| i + 1) else {
                    return t.first() == Some(&'[') && go(&p[1..], &t[1..]);
                };
                let Some(c) = t.first() else { return false };
                let mut set = &p[1..end];
                let negated = matches!(set.first(), Some('!') | Some('^'));
                if negated {
                    set = &set[1..];
                }
                let mut i = 0;
                let mut found = false;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == '-' {
                        found |= set[i] <= *c && *c <= set[i + 2];
                        i += 3;
                    } else {
                        found |= set[i] == *c;
                        i += 1;
                    }
                }
                found != negated && go(&p[end + 1..], &t[1..])
            }
            Some(ch) => t.first() == Some(ch) && go(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    go(&p, &t)
}

fn glob_exists(pattern: &str) -> bool {
    let mut paths = vec![std::path::PathBuf::from("/")];
    for part in pattern.split('/').filter(|s| !s.is_empty()) {
        let mut next = Vec::new();
        for dir in &paths {
            if part.contains(['*', '?', '[']) {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for e in entries.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if (!name.starts_with('.') || part.starts_with('.')) && fnmatch(part, &name) {
                            next.push(dir.join(name));
                        }
                    }
                }
            } else {
                let candidate = dir.join(part);
                if std::fs::symlink_metadata(&candidate).is_ok() {
                    next.push(candidate);
                }
            }
        }
        if next.is_empty() {
            return false;
        }
        paths = next;
    }
    pattern.starts_with('/') && !paths.is_empty()
}

fn is_mount_point(p: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(p) else {
        return false;
    };
    let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return false;
    };
    // field 5 is the mount point, with spaces etc. escaped as \\040
    info.lines().any(|l| {
        l.split_whitespace()
            .nth(4)
            .map(|m| m.replace("\\040", " ") == real.to_string_lossy())
            .unwrap_or(false)
    })
}

fn user_matches(v: &str) -> bool {
    let uid = nix::unistd::getuid();
    if v == "@system" {
        // systemd's SYSTEM_UID_MAX
        return uid.as_raw() <= 999;
    }
    if let Ok(n) = v.parse::<u32>() {
        return uid.as_raw() == n;
    }
    matches!(nix::unistd::User::from_name(v), Ok(Some(u)) if u.uid == uid)
}

fn group_matches(v: &str) -> bool {
    let gid = match v.parse::<u32>() {
        Ok(n) => nix::unistd::Gid::from_raw(n),
        Err(_) => match nix::unistd::Group::from_name(v) {
            Ok(Some(g)) => g.gid,
            _ => return false,
        },
    };
    nix::unistd::getgid() == gid
        || nix::unistd::getegid() == gid
        || nix::unistd::getgroups().map(|g| g.contains(&gid)).unwrap_or(false)
}

fn host_matches(v: &str) -> bool {
    let hostname = nix::unistd::gethostname()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    let machine_id = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
    fnmatch(&v.to_ascii_lowercase(), &hostname.to_ascii_lowercase())
        || (!machine_id.trim().is_empty() && machine_id.trim().eq_ignore_ascii_case(v))
}

fn kernel_command_line_has(v: &str) -> bool {
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    cmdline.split_whitespace().any(|word| {
        if v.contains('=') {
            word == v
        } else {
            word == v || word.starts_with(&format!("{}=", v))
        }
    })
}

/// systemd-style version comparison: digit runs compare numerically, the rest by bytes.
pub fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    fn chunks(s: &str) -> Vec<(bool, String)> {
        let mut out: Vec<(bool, String)> = Vec::new();
        for c in s.chars() {
            let digit = c.is_ascii_digit();
            match out.last_mut() {
                Some((d, cur)) if *d == digit => cur.push(c),
                _ => out.push((digit, c.to_string())),
            }
        }
        out
    }
    let (ca, cb) = (chunks(a), chunks(b));
    for (x, y) in ca.iter().zip(cb.iter()) {
        let ord = if x.0 && y.0 {
            let (nx, ny) = (x.1.trim_start_matches('0'), y.1.trim_start_matches('0'));
            nx.len().cmp(&ny.len()).then(nx.cmp(ny))
        } else {
            x.1.cmp(&y.1)
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    ca.len().cmp(&cb.len())
}

/// Split "<=5.10" into ("<=", "5.10"); no operator means "=" (or a glob, for some kinds).
fn split_operator(v: &str) -> (Option<&'static str>, &str) {
    for op in ["!$=", "<=", ">=", "!=", "$=", "<", ">", "="] {
        if let Some(rest) = v.strip_prefix(op) {
            let op: &'static str = match op {
                "<=" => "<=",
                ">=" => ">=",
                "!=" => "!=",
                "$=" => "$=",
                "!$=" => "!$=",
                "<" => "<",
                ">" => ">",
                _ => "=",
            };
            return (Some(op), rest.trim());
        }
    }
    (None, v.trim())
}

fn ordering_holds(op: &str, ord: std::cmp::Ordering) -> bool {
    use std::cmp::Ordering::*;
    match op {
        "<" => ord == Less,
        "<=" => ord != Greater,
        ">" => ord == Greater,
        ">=" => ord != Less,
        "!=" => ord != Equal,
        _ => ord == Equal,
    }
}

fn kernel_version_matches(v: &str) -> bool {
    let release = nix::sys::utsname::uname()
        .map(|u| u.release().to_string_lossy().into_owned())
        .unwrap_or_default();
    // several space-separated expressions must all hold
    v.split_whitespace().all(|expr| match split_operator(expr) {
        (None, pattern) => fnmatch(pattern, &release),
        (Some(op), want) => ordering_holds(op, version_cmp(&release, want)),
    })
}

/// What kind of virtualization we run in, as systemd-detect-virt names it.
pub fn detect_container() -> Option<String> {
    if let Ok(c) = std::env::var("container") {
        if !c.is_empty() {
            return Some(c);
        }
    }
    if Path::new("/run/.containerenv").exists() {
        return Some("podman".into());
    }
    if Path::new("/.dockerenv").exists() {
        return Some("docker".into());
    }
    // We are PID 1 but not booted by a kernel as init: that's a container.
    if nix::unistd::getpid().as_raw() == 1 {
        return Some("container-other".into());
    }
    None
}

fn detect_vm() -> Option<String> {
    let vendor = std::fs::read_to_string("/sys/class/dmi/id/sys_vendor").unwrap_or_default();
    let product = std::fs::read_to_string("/sys/class/dmi/id/product_name").unwrap_or_default();
    let both = format!("{} {}", vendor, product).to_ascii_lowercase();
    for (needle, id) in [
        ("kvm", "kvm"),
        ("qemu", "qemu"),
        ("vmware", "vmware"),
        ("virtualbox", "oracle"),
        ("innotek", "oracle"),
        ("xen", "xen"),
        ("microsoft corporation virtual machine", "microsoft"),
        ("amazon ec2", "amazon"),
        ("google compute engine", "google"),
        ("bochs", "bochs"),
        ("parallels", "parallels"),
    ] {
        if both.contains(needle) {
            return Some(id.into());
        }
    }
    None
}

fn virtualization_matches(v: &str) -> bool {
    let container = detect_container();
    let vm = detect_vm();
    match v.to_ascii_lowercase().as_str() {
        "container" => container.is_some(),
        "vm" => vm.is_some(),
        "private-users" => std::fs::read_to_string("/proc/self/uid_map")
            .map(|m| m.split_whitespace().collect::<Vec<_>>() != ["0", "0", "4294967295"])
            .unwrap_or(false),
        other => match parse_bool(other) {
            Ok(b) => (container.is_some() || vm.is_some()) == b,
            Err(_) => container.as_deref() == Some(other) || vm.as_deref() == Some(other),
        },
    }
}

fn architecture_matches(v: &str) -> bool {
    let native = match std::env::consts::ARCH {
        "x86_64" => "x86-64",
        "aarch64" => "arm64",
        "powerpc64" if cfg!(target_endian = "little") => "ppc64-le",
        "powerpc64" => "ppc64",
        "riscv64" => "riscv64",
        "s390x" => "s390x",
        "loongarch64" => "loongarch64",
        "x86" => "x86",
        "arm" => "arm",
        other => other,
    };
    v == "native" || v == native
}

fn security_enabled(v: &str) -> bool {
    match v {
        "selinux" => Path::new("/sys/fs/selinux/enforce").exists(),
        "apparmor" => std::fs::read_to_string("/sys/module/apparmor/parameters/enabled")
            .map(|s| s.trim() == "Y")
            .unwrap_or(false),
        "smack" => Path::new("/sys/fs/smackfs").is_dir(),
        "ima" => Path::new("/sys/kernel/security/ima").is_dir(),
        "audit" => Path::new("/proc/self/loginuid").exists(),
        "tomoyo" => Path::new("/sys/kernel/security/tomoyo").is_dir(),
        "tpm2" => Path::new("/dev/tpmrm0").exists(),
        _ => false,
    }
}

const CAPABILITIES: &[&str] = &[
    "CAP_CHOWN", "CAP_DAC_OVERRIDE", "CAP_DAC_READ_SEARCH", "CAP_FOWNER", "CAP_FSETID",
    "CAP_KILL", "CAP_SETGID", "CAP_SETUID", "CAP_SETPCAP", "CAP_LINUX_IMMUTABLE",
    "CAP_NET_BIND_SERVICE", "CAP_NET_BROADCAST", "CAP_NET_ADMIN", "CAP_NET_RAW",
    "CAP_IPC_LOCK", "CAP_IPC_OWNER", "CAP_SYS_MODULE", "CAP_SYS_RAWIO", "CAP_SYS_CHROOT",
    "CAP_SYS_PTRACE", "CAP_SYS_PACCT", "CAP_SYS_ADMIN", "CAP_SYS_BOOT", "CAP_SYS_NICE",
    "CAP_SYS_RESOURCE", "CAP_SYS_TIME", "CAP_SYS_TTY_CONFIG", "CAP_MKNOD", "CAP_LEASE",
    "CAP_AUDIT_WRITE", "CAP_AUDIT_CONTROL", "CAP_SETFCAP", "CAP_MAC_OVERRIDE",
    "CAP_MAC_ADMIN", "CAP_SYSLOG", "CAP_WAKE_ALARM", "CAP_BLOCK_SUSPEND", "CAP_AUDIT_READ",
    "CAP_PERFMON", "CAP_BPF", "CAP_CHECKPOINT_RESTORE",
];

/// Whether the capability is in our bounding set, as systemd checks it.
fn has_capability(v: &str) -> Result<bool, String> {
    let name = v.to_ascii_uppercase();
    let bit = CAPABILITIES
        .iter()
        .position(|c| *c == name)
        .ok_or_else(|| format!("unknown capability {}", v))?;
    let status = std::fs::read_to_string("/proc/self/status").map_err(|e| e.to_string())?;
    let bnd = status
        .lines()
        .find_map(|l| l.strip_prefix("CapBnd:"))
        .and_then(|h| u64::from_str_radix(h.trim(), 16).ok())
        .ok_or("no CapBnd in /proc/self/status")?;
    Ok(bnd & (1 << bit) != 0)
}

/// True if any mains supply is online, or none is known (as in systemd).
fn ac_power() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") else {
        return true;
    };
    let mut mains_seen = false;
    for e in entries.flatten() {
        let ty = std::fs::read_to_string(e.path().join("type")).unwrap_or_default();
        if ty.trim() != "Mains" {
            continue;
        }
        mains_seen = true;
        if std::fs::read_to_string(e.path().join("online")).map(|s| s.trim() == "1").unwrap_or(false) {
            return true;
        }
    }
    !mains_seen
}

/// ConditionNeedsUpdate=/etc|/var: /usr was modified after <dir>/.updated.
fn needs_update(v: &str) -> bool {
    let usr = std::fs::metadata("/usr").and_then(|m| m.modified());
    let stamp = std::fs::metadata(Path::new(v).join(".updated")).and_then(|m| m.modified());
    match (usr, stamp) {
        (Ok(u), Ok(s)) => u > s,
        (Ok(_), Err(_)) => true,
        _ => false,
    }
}

/// /etc/machine-id missing, empty or "uninitialized" means first boot.
fn first_boot() -> bool {
    match std::fs::read_to_string("/etc/machine-id") {
        Ok(s) => {
            let s = s.trim();
            s.is_empty() || s == "uninitialized"
        }
        Err(_) => true,
    }
}

fn cgroup_controllers_present(v: &str) -> bool {
    let v2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
    let controllers = std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default();
    v.split_whitespace().all(|c| match c {
        "v2" => v2,
        "v1" => !v2,
        name => controllers.split_whitespace().any(|x| x == name),
    })
}

fn total_memory() -> Result<u64, String> {
    let info = std::fs::read_to_string("/proc/meminfo").map_err(|e| e.to_string())?;
    info.lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
        .map(|kb| kb * 1024)
        .ok_or_else(|| "no MemTotal in /proc/meminfo".into())
}

fn num_cpus() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}

/// "<=2G", "4", ">1024M"; sizes take K/M/G/T suffixes (base 1024) when `size`.
fn compare_number(v: &str, actual: u64, size: bool) -> Result<bool, String> {
    let (op, want) = split_operator(v);
    let (digits, suffix) = want.split_at(want.find(|c: char| !c.is_ascii_digit()).unwrap_or(want.len()));
    let mut n: u64 = digits.parse().map_err(|_| format!("not a number: {}", want))?;
    if size {
        n *= match suffix.trim().to_ascii_uppercase().as_str() {
            "" | "B" => 1,
            "K" => 1 << 10,
            "M" => 1 << 20,
            "G" => 1 << 30,
            "T" => 1 << 40,
            other => return Err(format!("unknown size suffix {}", other)),
        };
    }
    Ok(ordering_holds(op.unwrap_or(">="), actual.cmp(&n)))
}

fn os_release_matches(v: &str) -> Result<bool, String> {
    let content = std::fs::read_to_string("/etc/os-release")
        .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let fields = crate::services::exec_env::parse_environment_file(&content);
    // KEY<op>VALUE; find where the key ends
    let key_end = v.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).ok_or("no operator")?;
    let (key, rest) = v.split_at(key_end);
    let (op, want) = split_operator(rest);
    let actual = fields
        .iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    Ok(match op {
        Some("$=") => fnmatch(want, actual),
        Some("!$=") => !fnmatch(want, actual),
        Some("=") => actual == want,
        Some("!=") => actual != want,
        Some(op) => ordering_holds(op, version_cmp(actual, want)),
        None => return Err("no operator".into()),
    })
}
