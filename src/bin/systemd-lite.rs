//! One binary, several roles, picked by the name it was started as (argv[0]), so it can
//! be installed as systemd's paths:
//!
//!   systemctl                                  -> the systemctl command
//!   journalctl                                 -> explains where the logs are
//!   exec_helper                                -> internal: sets up and execs a service
//!   init, systemd, systemd-lite, anything else -> the service manager
//!
//! `systemd-lite systemctl ARGS...` also runs systemctl, for use without a symlink.

fn main() {
    let mut args = std::env::args();
    let argv0 = args.next().unwrap_or_default();
    let name = std::path::Path::new(&argv0)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();

    match name.as_str() {
        "exec_helper" => systemd_lite::entrypoints::run_exec_helper(),
        "systemctl" => std::process::exit(systemd_lite::systemctl::run(args)),
        "journalctl" => journalctl(),
        _ => {
            let mut rest = args.peekable();
            if rest.peek().map(String::as_str) == Some("systemctl") {
                rest.next();
                std::process::exit(systemd_lite::systemctl::run(rest));
            }
            systemd_lite::entrypoints::run_service_manager();
        }
    }
}

/// There is no journal to read: everything is logged to the container's output. Exit 0
/// with empty output so scripts calling journalctl carry on.
fn journalctl() {
    eprintln!(
        "journalctl: systemd-lite keeps no journal; service logs go to the container's \
         output (kubectl logs, docker logs)"
    );
}
