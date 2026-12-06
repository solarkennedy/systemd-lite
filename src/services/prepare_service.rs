use super::StdIo;
use crate::services::Service;
use crate::units::ServiceConfig;
use crate::units::StdIoOption;
use crate::units::UnitId;
use crate::output::{PipeSettings, Stream};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixDatagram;

fn open_file(path: &std::path::Path, append: bool) -> Result<StdIo, String> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .open(path)
        .map_err(|e| format!("Error opening file: {:?}: {}", path, e))?;
    Ok(StdIo::File(file))
}

/// Where a service's stdout or stderr goes: a file (StandardOutput=file:..., null, ...),
/// or a pipe that `output` logs to the container's stdout or stderr.
fn open_stdio(
    setting: &Option<StdIoOption>,
    conf: &ServiceConfig,
    id: &UnitId,
    stream: Stream,
) -> Result<StdIo, String> {
    match setting {
        Some(StdIoOption::File(path)) => open_file(path, false),
        Some(StdIoOption::AppendFile(path)) => open_file(path, true),
        None => {
            let (r, w) = crate::output::new_service_pipe(PipeSettings {
                unit: id.clone(),
                stream,
                level: conf.exec_config.syslog_level,
                parse_prefix: conf.exec_config.syslog_level_prefix,
            })
            .map_err(|e| format!("Could not create a pipe: {}", e))?;
            Ok(StdIo::Piped(r, w))
        }
    }
}

pub fn prepare_service(
    srvc: &mut Service,
    conf: &ServiceConfig,
    id: &UnitId,
    notification_socket_path: &std::path::PathBuf,
) -> Result<(), String> {
    let name = &id.name;
    // setup socket for notifications from the service
    if !notification_socket_path.exists() {
        std::fs::create_dir_all(notification_socket_path).unwrap();
    }
    let daemon_socket_path = notification_socket_path.join(format!("{}.notifiy_socket", &name));

    // NOTIFY_SOCKET
    let notify_socket_env_var = if daemon_socket_path.starts_with(".") {
        let cur_dir = std::env::current_dir().unwrap();
        cur_dir.join(&daemon_socket_path)
    } else {
        daemon_socket_path
    };

    if srvc.notifications.is_none() {
        if notify_socket_env_var.exists() {
            std::fs::remove_file(&notify_socket_env_var).unwrap();
        }
        let stream = UnixDatagram::bind(&notify_socket_env_var).unwrap();
        // close these fd's on exec. They must not show up in child processes
        let new_listener_fd = stream.as_raw_fd();
        nix::fcntl::fcntl(
            new_listener_fd,
            nix::fcntl::FcntlArg::F_SETFD(nix::fcntl::FdFlag::FD_CLOEXEC),
        )
        .unwrap();

        srvc.notifications = Some(stream);
    }

    let exec = &conf.exec_config;
    if srvc.stdout.is_none() {
        srvc.stdout = Some(open_stdio(&exec.stdout_path, conf, id, Stream::Stdout)?);
    }
    if srvc.stderr.is_none() {
        srvc.stderr = Some(match (&exec.stderr_path, &srvc.stdout) {
            // StandardError= defaults to wherever StandardOutput= goes
            (None, Some(StdIo::File(f))) if exec.stdout_path.is_some() => StdIo::File(
                f.try_clone()
                    .map_err(|e| format!("Error duplicating the stdout file: {}", e))?,
            ),
            _ => open_stdio(&exec.stderr_path, conf, id, Stream::Stderr)?,
        });
    }

    srvc.notifications_path = Some(notify_socket_env_var);

    Ok(())
}
