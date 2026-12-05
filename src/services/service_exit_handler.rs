use log::{error, trace};

use crate::runtime_info::*;
use crate::signal_handler::ChildTermination;
use crate::units::*;

pub fn service_exit_handler_new_thread(
    pid: nix::unistd::Pid,
    code: ChildTermination,
    run_info: ArcMutRuntimeInfo,
) {
    std::thread::spawn(move || {
        let restart = service_exit_handler(pid, code, &*run_info.read().unwrap());
        match restart {
            Err(e) => error!("{}", e),
            Ok(None) => {}
            // Wait RestartSec= without holding the lock, so shutdown isn't held up, then
            // restart unless the unit was stopped in the meantime.
            Ok(Some((id, delay))) => {
                std::thread::sleep(delay);
                // If it died while starting, let that start attempt fail first.
                let status = loop {
                    let status = run_info
                        .read()
                        .unwrap()
                        .unit_table
                        .get(&id)
                        .map(|u| u.common.status.read().unwrap().clone());
                    if status != Some(UnitStatus::Starting) {
                        break status;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                };
                let run_info = &*run_info.read().unwrap();
                // Restart after a crash while running, or after a failed start; not if the
                // unit was stopped on purpose (shutdown, control interface) meanwhile.
                let still_wanted = matches!(
                    status,
                    Some(UnitStatus::Started(_))
                        | Some(UnitStatus::Stopped(StatusStopped::StoppedUnexpected, _))
                );
                if !still_wanted {
                    trace!("Not restarting {}: status is now {:?}", id.name, status);
                }
                if still_wanted {
                    trace!("Restart service {} after it died", id.name);
                    if let Err(e) = crate::units::reactivate_unit(id, run_info) {
                        error!("{}", e);
                    }
                }
            }
        }
    });
}

/// Handles the exit of a process. Returns the service to restart and after how long, if
/// it should be restarted.
pub fn service_exit_handler(
    pid: nix::unistd::Pid,
    code: ChildTermination,
    run_info: &RuntimeInfo,
) -> Result<Option<(UnitId, std::time::Duration)>, String> {
    trace!("Exit handler with pid: {}", pid);

    // Handle exiting of helper processes and oneshot processes
    {
        let pid_table_locked = &mut *run_info.pid_table.lock().unwrap();
        let entry = pid_table_locked.get(&pid);
        match entry {
            Some(entry) => match entry {
                PidEntry::Service(_id, _srvctype) => {
                    // ignore at this point, will be handled below
                }
                PidEntry::Helper(_id, srvc_name) => {
                    trace!(
                        "Helper process for service: {} exited with: {:?}",
                        srvc_name,
                        code
                    );
                    // this will be collected by the thread that waits for the helper process to exit
                    pid_table_locked.insert(pid, PidEntry::HelperExited(code));
                    return Ok(None);
                }
                PidEntry::HelperExited(_) => {
                    // TODO is this sensibel? How do we handle this?
                    error!("Pid exited that was already saved as exited");
                    return Ok(None);
                }
                PidEntry::ServiceExited(_) => {
                    // TODO is this sensibel? How do we handle this?
                    error!("Pid exited that was already saved as exited");
                    return Ok(None);
                }
            },
            None => {
                trace!(
                    "All processes spawned by systemd-lite have a pid entry. This did not: {}. Probably a rerooted orphan that got killed.",
                    pid
                );
                return Ok(None);
            }
        }
    }

    // find out which service exited and if it was a oneshot service save an entry in the pid table that marks the service as exited
    let srvc_id = {
        let pid_table_locked = &mut *run_info.pid_table.lock().unwrap();
        let entry = pid_table_locked.remove(&pid);
        match entry {
            Some(entry) => match entry {
                PidEntry::Service(id, _srvctype) => {
                    trace!("Save service as exited. PID: {}", pid);
                    pid_table_locked.insert(pid, PidEntry::ServiceExited(code));
                    id
                }
                PidEntry::Helper(_id, _srvc_name) => {
                    unreachable!();
                }
                PidEntry::HelperExited(_) => {
                    unreachable!();
                }
                PidEntry::ServiceExited(_) => {
                    unreachable!();
                }
            },
            None => {
                unreachable!();
            }
        }
    };

    let unit = match run_info.unit_table.get(&srvc_id) {
        Some(unit) => unit,
        None => {
            panic!("Tried to run a unit that has been removed from the map");
        }
    };

    // kill oneshot service processes. There should be none but just in case...
    {
        if let Specific::Service(srvc) = &unit.specific {
            if srvc.conf.srcv_type == ServiceType::OneShot {
                let mut_state = &mut *srvc.state.write().unwrap();
                mut_state
                    .srvc
                    .kill_all_remaining_processes(&srvc.conf, &unit.id.name);
                return Ok(None);
            }
        }
    }

    trace!("Check if we want to restart the unit");
    let name = &unit.id.name;
    let restart_after = {
        if let Specific::Service(srvc) = &unit.specific {
            trace!(
                "Service with id: {:?}, name: {} pid: {} exited with: {:?}",
                srvc_id,
                unit.id.name,
                pid,
                code
            );

            if srvc.conf.restart.should_restart(&code) {
                Some(srvc.conf.restart_sec)
            } else {
                None
            }
        } else {
            None
        }
    };

    // check that the status is "Started". If thats not the case this service got killed by something else (control interface for example) so dont interfere
    {
        let status_locked = &*unit.common.status.read().unwrap();
        if !(status_locked.is_started() || *status_locked == UnitStatus::Starting) {
            trace!("Exit handler ignores exit of service {}. Its status is not 'Started'/'Starting', it is: {:?}", name, *status_locked);
            return Ok(None);
        }
    }

    if let Some(delay) = restart_after {
        trace!("Restart service {} in {:?}", name, delay);
        return Ok(Some((srvc_id, delay)));
    } else {
        trace!(
            "Recursively killing all services requiring service {}",
            name
        );
        loop {
            let res = crate::units::deactivate_unit_recursive(&srvc_id, run_info.clone());
            let retry = if let Err(e) = &res {
                if let UnitOperationErrorReason::DependencyError(_) = e.reason {
                    // Only retry if this is the case. This only occurs if, while the units are being deactivated,
                    // another unit got activated that would not be able to run with this unit deactivated.
                    // This should generally be pretty rare but it should be handled properly.
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !retry {
                res.map_err(|e| format!("{}", e))?;
                break;
            }
        }
    }
    Ok(None)
}
