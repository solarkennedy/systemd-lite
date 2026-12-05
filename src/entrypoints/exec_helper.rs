use std::path::{PathBuf, Path};

use crate::units::PlatformSpecificServiceFields;

#[derive(serde::Serialize, serde::Deserialize, Debug)]
pub struct ExecHelperConfig {
    pub name: String,

    pub cmd: PathBuf,
    pub argv0: String,
    pub args: Vec<String>,

    /// The complete environment; the helper's own is discarded.
    pub env: Vec<(String, String)>,
    pub working_directory: Option<PathBuf>,

    pub group: libc::gid_t,
    pub supplementary_groups: Vec<libc::gid_t>,
    pub user: libc::uid_t,

    pub platform_specific: PlatformSpecificServiceFields,
}

fn prepare_exec_args(
    cmd_str: &Path,
    argv0: &str,
    args_str: &[String],
) -> (std::ffi::CString, Vec<std::ffi::CString>) {
    let cmd = std::ffi::CString::new(cmd_str.to_string_lossy().as_bytes()).unwrap();

    let mut args = Vec::new();
    args.push(std::ffi::CString::new(argv0).unwrap());

    for word in args_str {
        args.push(std::ffi::CString::new(word.as_str()).unwrap());
    }

    (cmd, args)
}

pub fn run_exec_helper() {
    let config: ExecHelperConfig = serde_json::from_reader(std::io::stdin()).unwrap();

    nix::unistd::close(libc::STDIN_FILENO).expect("I want to be able to close this fd!");

    if let Err(e) =
        crate::services::fork_os_specific::post_fork_os_specific(&config.platform_specific)
    {
        eprintln!("[FORK_CHILD {}] postfork error: {}", config.name, e);
        std::process::exit(1);
    }

    if nix::unistd::getuid().is_root() {
        match crate::platform::drop_privileges(
            nix::unistd::Gid::from_raw(config.group),
            &config
                .supplementary_groups
                .iter()
                .map(|gid| nix::unistd::Gid::from_raw(*gid))
                .collect(),
            nix::unistd::Uid::from_raw(config.user),
        ) {
            Ok(()) => { /* Happy */ }
            Err(e) => {
                eprintln!(
                    "[EXEC_HELPER {}] could not drop privileges because: {}",
                    config.name, e
                );
                std::process::exit(1);
            }
        }
    }

    let (cmd, args) = prepare_exec_args(&config.cmd, &config.argv0, &config.args);

    // the service gets exactly the environment it was configured with
    for (k, _) in std::env::vars_os() {
        std::env::remove_var(k);
    }
    for (k, v) in config.env.iter() {
        std::env::set_var(k, v);
    }

    // Without WorkingDirectory= the service runs where the manager runs (/ as PID 1).
    if let Some(dir) = &config.working_directory {
        if let Err(e) = std::env::set_current_dir(dir) {
            eprintln!("[EXEC_HELPER {}] cannot chdir to {:?}: {}", config.name, dir, e);
            std::process::exit(1);
        }
    }

    std::env::set_var("LISTEN_PID", format!("{}", nix::unistd::getpid()));

    // Only errors are printed: this goes to the service's log, and the config holds the
    // service's environment, which may contain secrets.
    if let Err(e) = nix::unistd::execv(&cmd, &args) {
        eprintln!("[EXEC_HELPER {}] cannot execute {:?}: {}", config.name, cmd, e);
        std::process::exit(1);
    }
}
