//! What a service's processes see when they run, per systemd.exec(5): the environment,
//! the expanded command line, the working directory, and the directories created for
//! them. Used for the main process and for ExecStartPre=/ExecStop=/... alike.

use std::path::{Path, PathBuf};

use crate::units::{Commandline, CommandlinePrefix, ExecConfig, ServiceConfig, WorkingDirectory};

/// systemd's PATH for system services, also used to find commands given without a path.
pub const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

pub type Env = Vec<(String, String)>;

/// The manager's own environment as captured at startup, and whether all of it goes to
/// the services (config `pass.environment`). Unset in tests: then nothing is passed.
static MANAGER_ENV: std::sync::OnceLock<(Env, bool)> = std::sync::OnceLock::new();

/// Variables never passed on from the manager: our own configuration, and those that are
/// set per service (passing the manager's would point services at the wrong sockets).
fn is_manager_only(key: &str) -> bool {
    key.starts_with("SYSTEMD_LITE_")
        || matches!(
            key,
            "NOTIFY_SOCKET" | "LISTEN_FDS" | "LISTEN_FDNAMES" | "LISTEN_PID" | "MAINPID"
                | "WATCHDOG_PID" | "WATCHDOG_USEC" | "INVOCATION_ID"
        )
}

/// Capture the manager's environment for the services. Call once at startup.
pub fn capture_manager_environment(pass_all: bool) {
    let env: Env = std::env::vars().filter(|(k, _)| !is_manager_only(k)).collect();
    let _ = MANAGER_ENV.set((env, pass_all));
}

fn set(env: &mut Env, key: &str, value: String) {
    env.retain(|(k, _)| k != key);
    env.push((key.to_owned(), value));
}

/// The environment for the service's processes, each step overriding the ones before:
///
/// 1. PATH (systemd's default for services)
/// 2. the manager's environment, i.e. what the container runtime gave PID 1. systemd
///    starts services with a clean environment instead; with `pass.environment` off,
///    only the variables named in `PassEnvironment=` are passed, as in systemd
/// 3. USER, LOGNAME, HOME and SHELL if `User=` is set
/// 4. RUNTIME_DIRECTORY & co
/// 5. `Environment=`, then `EnvironmentFile=`
/// 6. `UnsetEnvironment=` removes variables
///
/// `main_pid` sets $MAINPID.
pub fn service_environment(
    conf: &ServiceConfig,
    main_pid: Option<nix::unistd::Pid>,
) -> Result<Env, String> {
    let exec = &conf.exec_config;
    let mut env: Env = vec![("PATH".to_owned(), DEFAULT_PATH.to_owned())];

    if let Some((manager_env, pass_all)) = MANAGER_ENV.get() {
        for (k, v) in manager_env {
            if *pass_all || exec.pass_environment.contains(k) {
                set(&mut env, k, v.clone());
            }
        }
    }

    if exec.user_name.is_some() {
        if let Ok(Some(user)) = nix::unistd::User::from_uid(exec.user) {
            set(&mut env, "USER", user.name.clone());
            set(&mut env, "LOGNAME", user.name);
            set(&mut env, "HOME", user.dir.to_string_lossy().into_owned());
            set(&mut env, "SHELL", user.shell.to_string_lossy().into_owned());
        }
    }

    let dirs = &exec.directories;
    for (var, base, names) in [
        ("RUNTIME_DIRECTORY", "/run", &dirs.runtime),
        ("STATE_DIRECTORY", "/var/lib", &dirs.state),
        ("CACHE_DIRECTORY", "/var/cache", &dirs.cache),
        ("LOGS_DIRECTORY", "/var/log", &dirs.logs),
        ("CONFIGURATION_DIRECTORY", "/etc", &dirs.configuration),
    ] {
        if !names.is_empty() {
            let paths: Vec<String> = names.iter().map(|n| format!("{}/{}", base, n)).collect();
            set(&mut env, var, paths.join(":"));
        }
    }

    if let Some(vars) = &exec.environment {
        for (k, v) in &vars.vars {
            set(&mut env, k, v.clone());
        }
    }

    for file in &exec.environment_files {
        match std::fs::read_to_string(&file.path) {
            Ok(content) => {
                for (k, v) in parse_environment_file(&content) {
                    set(&mut env, &k, v);
                }
            }
            Err(e) if file.optional && e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "EnvironmentFile {}: {}",
                    file.path.display(),
                    e
                ))
            }
        }
    }

    for unset in &exec.unset_environment {
        match unset.split_once('=') {
            // NAME=VALUE only removes that exact assignment
            Some((k, v)) => env.retain(|(ek, ev)| !(ek == k && ev == v)),
            None => env.retain(|(ek, _)| ek != unset),
        }
    }

    if let Some(pid) = main_pid {
        set(&mut env, "MAINPID", pid.to_string());
    }
    Ok(env)
}

/// `KEY=VALUE` lines as systemd reads them for `EnvironmentFile=`: `#`/`;` comments,
/// optional single or double quotes around the value, backslash line continuation.
pub fn parse_environment_file(content: &str) -> Env {
    let mut vars = Env::new();
    let mut pending = String::new();
    for raw in content.lines() {
        let line = raw.trim();
        if pending.is_empty() && (line.is_empty() || line.starts_with('#') || line.starts_with(';'))
        {
            continue;
        }
        if let Some(head) = line.strip_suffix('\\') {
            pending.push_str(head);
            continue;
        }
        pending.push_str(line);
        let logical = std::mem::take(&mut pending);
        let Some((key, value)) = logical.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_start_matches("export ").trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = if value.len() >= 2
            && ((value.starts_with('"') && value.ends_with('"'))
                || (value.starts_with('\'') && value.ends_with('\'')))
        {
            &value[1..value.len() - 1]
        } else {
            value
        };
        set(&mut vars, key, value.to_owned());
    }
    vars
}

fn lookup<'a>(env: &'a Env, key: &str) -> Option<&'a str> {
    env.iter()
        .rev()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

/// Expand `$VAR` and `${VAR}` in command arguments the way systemd does: a word that is
/// exactly `$VAR` becomes the variable's value split on whitespace (zero or more words);
/// `${VAR}` anywhere in a word is replaced in place; `$$` is a literal `$`. Unset variables
/// are empty. Not done for commands with the `:` prefix.
pub fn expand_args(cmdline: &Commandline, env: &Env) -> Vec<String> {
    if cmdline.prefixes.contains(&CommandlinePrefix::Colon) {
        return cmdline.args.clone();
    }
    let mut out = Vec::new();
    for word in &cmdline.args {
        if let Some(name) = word.strip_prefix('$') {
            if !name.is_empty()
                && !name.starts_with('{')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if let Some(value) = lookup(env, name) {
                    out.extend(value.split_whitespace().map(str::to_owned));
                }
                continue;
            }
        }
        out.push(expand_braced(word, env));
    }
    out
}

fn expand_braced(word: &str, env: &Env) -> String {
    let mut out = String::new();
    let mut rest = word;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            out.push('$');
            rest = stripped;
        } else if let Some(inner) = after.strip_prefix('{') {
            match inner.find('}') {
                Some(end) => {
                    out.push_str(lookup(env, &inner[..end]).unwrap_or(""));
                    rest = &inner[end + 1..];
                }
                None => {
                    out.push('$');
                    rest = after;
                }
            }
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Absolute commands are used as they are; bare names are searched in [`DEFAULT_PATH`].
pub fn resolve_command(cmd: &str) -> Result<PathBuf, String> {
    let is_executable_file = |p: &Path| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    };
    if cmd.starts_with('/') {
        let p = PathBuf::from(cmd);
        return if is_executable_file(&p) {
            Ok(p)
        } else {
            Err(format!("{} is not an executable file", cmd))
        };
    }
    if cmd.starts_with("./") || cmd.starts_with("../") {
        // Not valid in systemd; kept for the development units in this repository, which
        // start test programs relative to the directory the manager runs in.
        let p = std::fs::canonicalize(cmd).map_err(|e| format!("{}: {}", cmd, e))?;
        return if is_executable_file(&p) {
            Ok(p)
        } else {
            Err(format!("{} is not an executable file", cmd))
        };
    }
    if cmd.contains('/') {
        return Err(format!("{}: relative paths are not allowed, use an absolute path", cmd));
    }
    DEFAULT_PATH
        .split(':')
        .map(|dir| Path::new(dir).join(cmd))
        .find(|p| is_executable_file(p))
        .ok_or_else(|| format!("{} not found in {}", cmd, DEFAULT_PATH))
}

/// The directory to run in, or None to stay in the manager's (which is / for PID 1, as
/// in systemd).
pub fn working_directory(exec: &ExecConfig) -> Result<Option<PathBuf>, String> {
    match &exec.working_directory {
        None => Ok(None),
        Some(WorkingDirectory::Home) => nix::unistd::User::from_uid(exec.user)
            .ok()
            .flatten()
            .map(|u| Some(u.dir))
            .ok_or_else(|| format!("No home directory for uid {}", exec.user)),
        Some(WorkingDirectory::Path { path, optional }) => {
            if path.is_dir() {
                Ok(Some(path.clone()))
            } else if *optional {
                Ok(None)
            } else {
                Err(format!("WorkingDirectory {} does not exist", path.display()))
            }
        }
    }
}

/// Create the RuntimeDirectory=/StateDirectory=/... directories, owned by the service's
/// user and group, with their configured (or systemd's default 0755) modes.
pub fn create_exec_directories(exec: &ExecConfig) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let dirs = &exec.directories;
    for (base, names, mode) in [
        ("/run", &dirs.runtime, dirs.runtime_mode),
        ("/var/lib", &dirs.state, dirs.state_mode),
        ("/var/cache", &dirs.cache, dirs.cache_mode),
        ("/var/log", &dirs.logs, dirs.logs_mode),
        ("/etc", &dirs.configuration, dirs.configuration_mode),
    ] {
        for name in names {
            let path = Path::new(base).join(name);
            std::fs::create_dir_all(&path)
                .map_err(|e| format!("Creating {}: {}", path.display(), e))?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode.unwrap_or(0o755)))
                .map_err(|e| format!("chmod {}: {}", path.display(), e))?;
            if nix::unistd::getuid().is_root() {
                nix::unistd::chown(&path, Some(exec.user), Some(exec.group))
                    .map_err(|e| format!("chown {}: {}", path.display(), e))?;
            }
        }
    }
    Ok(())
}

/// Remove the RuntimeDirectory= directories after the service stopped, unless
/// RuntimeDirectoryPreserve=yes.
pub fn remove_runtime_directories(exec: &ExecConfig) {
    if exec.directories.preserve_runtime {
        return;
    }
    for name in &exec.directories.runtime {
        let path = Path::new("/run").join(name);
        if let Err(e) = std::fs::remove_dir_all(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Removing {}: {}", path.display(), e);
            }
        }
    }
}
