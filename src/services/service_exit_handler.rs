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
        if let Err(e) = service_exit_handler(pid, code, &*run_info.read().unwrap()) {
            error!("{}", e);
        }
    });
}

/// Handles the exit of a process: records it, and for the main process of a running
/// service hands over to the lifecycle thread (restart or failure/success actions).
pub fn service_exit_handler(
    pid: nix::unistd::Pid,
    code: ChildTermination,
    run_info: &RuntimeInfo,
) -> Result<(), String> {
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
                    return Ok(());
                }
                PidEntry::HelperExited(_) => {
                    // TODO is this sensibel? How do we handle this?
                    error!("Pid exited that was already saved as exited");
                    return Ok(());
                }
                PidEntry::ServiceExited(_) => {
                    // TODO is this sensibel? How do we handle this?
                    error!("Pid exited that was already saved as exited");
                    return Ok(());
                }
            },
            None => {
                trace!(
                    "All processes spawned by systemd-lite have a pid entry. This did not: {}. Probably a rerooted orphan that got killed.",
                    pid
                );
                return Ok(());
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

    // log what it wrote last, even without a final newline
    crate::output::process_exited(&srvc_id);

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
                return Ok(());
            }
        }
    }

    let status = unit.common.status.read().unwrap().clone();
    if status == UnitStatus::Starting {
        // the start attempt notices this and reports the failed start itself
        trace!("{} exited while starting", unit.id.name);
        return Ok(());
    }
    if !status.is_started() {
        // stopped on purpose (shutdown, control interface): nothing to decide
        trace!(
            "Exit handler ignores exit of service {}. Its status is {:?}",
            unit.id.name,
            status
        );
        return Ok(());
    }
    trace!(
        "Service {} (pid {}) exited with {:?}",
        unit.id.name,
        pid,
        code
    );
    crate::services::lifecycle::report(crate::services::lifecycle::UnitEvent::Exited {
        id: srvc_id,
        termination: code,
    });
    Ok(())
}
