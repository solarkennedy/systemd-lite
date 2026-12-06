use log::error;
use log::info;
use log::trace;
use log::warn;

use crate::runtime_info::*;
use crate::units::*;

fn get_next_service_to_shutdown(unit_table: &UnitTable) -> Option<UnitId> {
    for (_, unit) in unit_table.iter() {
        let status = &unit.common.status;
        {
            let status_locked = status.read().unwrap();
            if !(*status_locked).is_started() {
                continue;
            }
        }

        let kill_before = unit
            .common
            .dependencies
            .before
            .iter()
            .cloned()
            .filter(|next_id| {
                let unit = unit_table.get(next_id).unwrap();
                let status = &unit.common.status;
                let status_locked = status.read().unwrap();
                status_locked.is_started()
            })
            .collect::<Vec<_>>();
        if kill_before.is_empty() {
            trace!("Chose unit: {}", unit.id.name);
            return Some(unit.id.clone());
        } else {
            trace!(
                "Dont kill service {} yet. These Units depend on it: {:?}",
                unit.id.name,
                kill_before
            );
        }
    }
    None
}

fn shutdown_unit(shutdown_id: &UnitId, run_info: &RuntimeInfo) {
    let unit = run_info.unit_table.get(shutdown_id).unwrap();
    {
        trace!("Set unit status: {}", unit.id.name);
        let mut status_locked = unit.common.status.write().unwrap();
        *status_locked = UnitStatus::Stopping;
    }
    match &unit.specific {
        Specific::Service(specific) => {
            let mut_state = &mut *specific.state.write().unwrap();
            let kill_res =
                mut_state
                    .srvc
                    .kill(&specific.conf, unit.id.clone(), &unit.id.name, run_info);
            match kill_res {
                Ok(()) => {
                    info!("Stopped {}", unit.id.name);
                }
                Err(e) => error!("{}", e),
            }
            if let Some(datagram) = &mut_state.srvc.notifications {
                match datagram.shutdown(std::net::Shutdown::Both) {
                    Ok(()) => {
                        trace!(
                            "Closed notification socket for service unit: {}",
                            unit.id.name
                        );
                    }
                    Err(e) => error!(
                        "Error closing notification socket for service unit {}: {}",
                        unit.id.name, e
                    ),
                }
            }
            mut_state.srvc.notifications = None;

            if let Some(note_sock_path) = &mut_state.srvc.notifications_path {
                if note_sock_path.exists() {
                    match std::fs::remove_file(note_sock_path) {
                        Ok(()) => {
                            trace!(
                                "Removed notification socket for service unit: {}",
                                unit.id.name
                            );
                        }
                        Err(e) => error!(
                            "Error removing notification socket for service unit {}: {}",
                            unit.id.name, e
                        ),
                    }
                }
            }
        }
        Specific::Socket(specific) => {
            let mut_state = &mut *specific.state.write().unwrap();
            trace!("Close socket unit: {}", unit.id.name);
            match mut_state.sock.close_all(
                &specific.conf,
                unit.id.name.clone(),
                &mut *run_info.fd_store.write().unwrap(),
            ) {
                Err(e) => error!("Error while closing sockets: {}", e),
                Ok(()) => {}
            }
            trace!("Closed socket unit: {}", unit.id.name);
        }
        Specific::Target(_) => {
            // Nothing to do
        }
    }
    {
        trace!("Set unit status: {}", unit.id.name);
        let mut status_locked = unit.common.status.write().unwrap();
        *status_locked = UnitStatus::Stopped(StatusStopped::StoppedFinal, vec![]);
    }
}

static SHUTTING_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// What the manager exits with; set by request_exit (FailureAction=, SuccessAction=, ...).
static EXIT_CODE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

pub fn is_shutting_down() -> bool {
    SHUTTING_DOWN.load(std::sync::atomic::Ordering::SeqCst)
}

/// Stop everything and exit with `code` (with `force`: exit right away). An orderly
/// request during a running shutdown is ignored, so the first reason wins; a forced one
/// still cuts it short.
pub fn request_exit(code: i32, force: bool, run_info: ArcMutRuntimeInfo) {
    if is_shutting_down() && !force {
        return;
    }
    EXIT_CODE.store(code, std::sync::atomic::Ordering::SeqCst);
    if force {
        SHUTTING_DOWN.store(true, std::sync::atomic::Ordering::SeqCst);
        info!("Exiting immediately with {}", code);
        kill_everything_left();
        exit_now(code);
    }
    info!("Shutting down, will exit with {}", code);
    shutdown_sequence(run_info);
}

/// As PID 1 of a container, nothing may outlive us: SIGKILL whatever is left in the PID
/// namespace (kill(-1) as PID 1 reaches every process but ourselves). Not done when
/// running under another init, where -1 would mean every process of the user.
fn kill_everything_left() {
    if nix::unistd::getpid().as_raw() == 1 {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(-1), nix::sys::signal::Signal::SIGKILL);
        // reap them so the runtime sees a clean exit
        while let Ok(status) = nix::sys::wait::waitpid(None, Some(nix::sys::wait::WaitPidFlag::WNOHANG)) {
            if status == nix::sys::wait::WaitStatus::StillAlive {
                break;
            }
        }
    }
}

fn exit_code() -> i32 {
    EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst)
}

// TODO maybe this should be available everywhere for situations where normally a panic would occur?
pub fn shutdown_sequence(run_info: ArcMutRuntimeInfo) {
    if SHUTTING_DOWN
        .compare_exchange(
            false,
            true,
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        )
        .is_err()
    {
        // is already shutting down. Exit the process.
        warn!("Got a second termination signal. Exiting potentially dirty");
        kill_everything_left();
        exit_now(exit_code());
    }

    // Overall deadline: stop timeouts are per unit (90s by default), but the container
    // runtime only waits so long before SIGKILL. Better to clean up ourselves.
    let deadline = match run_info.read() {
        Ok(r) => r.config.shutdown_timeout,
        Err(e) => e.into_inner().config.shutdown_timeout,
    };
    std::thread::spawn(move || {
        std::thread::sleep(deadline);
        error!(
            "Stopping units took longer than {:?}; killing what is left",
            deadline
        );
        kill_everything_left();
        exit_now(exit_code());
    });

    std::thread::spawn(move || {
        trace!("Shutting down");
        let run_info_lock = match run_info.read() {
            Ok(r) => r,
            Err(e) => e.into_inner(),
        };
        let run_info_locked = &*run_info_lock;

        trace!("Kill all units");
        loop {
            let id = {
                if let Some(id) = get_next_service_to_shutdown(&run_info_locked.unit_table) {
                    id
                } else {
                    break;
                }
            };
            shutdown_unit(&id, run_info_locked);
        }
        trace!("Killed all units");

        let control_socket = run_info_locked
            .config
            .notification_sockets_dir
            .join("control.socket");
        if control_socket.exists() {
            match std::fs::remove_file(control_socket) {
                Ok(()) => {
                    trace!("Removed control socket");
                }
                Err(e) => error!("Error removing control socket: {}", e),
            }
        }

        #[cfg(feature = "cgroups")]
        {
            let _ = crate::platform::cgroups::move_out_of_own_cgroup(&std::path::PathBuf::from(
                "/sys/fs/cgroup/unified",
            ))
            .map_err(|e| error!("Error while cleaning up cgroups: {}", e));
        }

        kill_everything_left();
        info!("Shutdown finished");
        exit_now(exit_code());
    });
}

/// The manager's last act: log what services left in their pipes, then exit.
fn exit_now(code: i32) -> ! {
    crate::output::drain_all();
    std::process::exit(code)
}
