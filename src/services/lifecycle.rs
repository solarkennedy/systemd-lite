//! What happens after a service's main process exits or a start attempt fails: restart it
//! (Restart=, RestartSec=, within StartLimitIntervalSec=/StartLimitBurst=), or carry out
//! the unit's FailureAction=/SuccessAction=, and exit once nothing is left running.
//!
//! In a container the actions decide how the container ends: by default a unit that
//! fails for good stops the container with a non-zero status, so Kubernetes restarts the
//! pod rather than keeping a half-working one.
//!
//! Events come from places that only hold a `&RuntimeInfo` (the exit handler, unit
//! activation), so they go through a channel to a thread that owns the shared handle.

use log::{error, info, trace, warn};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use crate::runtime_info::*;
use crate::services::{RunCmdError, ServiceErrorReason};
use crate::signal_handler::ChildTermination;
use crate::units::*;

#[derive(Debug)]
pub enum UnitEvent {
    /// The main process of a running service exited.
    Exited {
        id: UnitId,
        termination: ChildTermination,
    },
    /// A start attempt failed; `termination` is the process's if one died.
    StartFailed {
        id: UnitId,
        termination: Option<ChildTermination>,
    },
    /// A Type=oneshot service ran to completion.
    Finished { id: UnitId },
}

static EVENTS: OnceLock<Mutex<Sender<UnitEvent>>> = OnceLock::new();
static BOOT_DONE: AtomicBool = AtomicBool::new(false);
/// Events reported but not fully handled yet. "Nothing left running" is only decided when
/// no other event could still change the outcome (e.g. a oneshot's SuccessAction=).
static PENDING: AtomicUsize = AtomicUsize::new(0);
/// Restart times per unit, for the start limit.
static RESTARTS: Mutex<BTreeMap<UnitId, Vec<Instant>>> = Mutex::new(BTreeMap::new());

pub fn start_lifecycle_thread(run_info: ArcMutRuntimeInfo) {
    let (tx, rx) = channel::<UnitEvent>();
    if EVENTS.set(Mutex::new(tx)).is_err() {
        warn!("lifecycle thread started twice");
        return;
    }
    std::thread::spawn(move || {
        for event in rx {
            trace!("Lifecycle event: {:?}", event);
            let run_info = run_info.clone();
            // handling can sleep (RestartSec=) and start units; don't block other events
            std::thread::spawn(move || {
                handle(event, run_info);
                PENDING.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
}

pub fn report(event: UnitEvent) {
    match EVENTS.get() {
        Some(tx) => {
            PENDING.fetch_add(1, Ordering::SeqCst);
            if tx.lock().unwrap().send(event).is_err() {
                PENDING.fetch_sub(1, Ordering::SeqCst);
            }
        }
        // tests and tools that activate units without the manager running
        None => trace!("No lifecycle thread for {:?}", event),
    }
}

/// Called once all units of the target were activated: from now on, running out of
/// services means the container is done.
pub fn boot_done(run_info: ArcMutRuntimeInfo) {
    BOOT_DONE.store(true, Ordering::SeqCst);
    exit_if_nothing_left(&run_info, 0);
}

/// The process termination behind a failed start, if a process died.
pub fn termination_of(reason: &ServiceErrorReason) -> Option<ChildTermination> {
    let cmd_err = match reason {
        ServiceErrorReason::StartFailed(e)
        | ServiceErrorReason::StartAndPoststopFailed(e, _)
        | ServiceErrorReason::PrestartFailed(e)
        | ServiceErrorReason::PrestartAndPoststopFailed(e, _) => e,
        _ => return None,
    };
    match cmd_err {
        RunCmdError::BadExitCode(_, code) | RunCmdError::ExitBeforeNotify(_, code) => Some(*code),
        _ => None,
    }
}

fn handle(event: UnitEvent, run_info: ArcMutRuntimeInfo) {
    match event {
        UnitEvent::Exited { id, termination } => after_stop(id, Some(termination), true, run_info),
        UnitEvent::StartFailed { id, termination } => after_stop(id, termination, false, run_info),
        UnitEvent::Finished { id } => succeeded(&id, None, &run_info),
    }
}

fn service_settings(
    id: &UnitId,
    run_info: &ArcMutRuntimeInfo,
) -> Option<(ServiceRestart, std::time::Duration, UnitActions)> {
    let run_info = run_info.read().unwrap();
    let unit = run_info.unit_table.get(id)?;
    match &unit.specific {
        Specific::Service(srvc) => Some((
            srvc.conf.restart.clone(),
            srvc.conf.restart_sec,
            unit.common.unit.actions.clone(),
        )),
        _ => None,
    }
}

/// Returns false if restarting now would exceed the unit's start limit.
fn may_restart(id: &UnitId, actions: &UnitActions) -> bool {
    if actions.start_limit_interval.is_zero() || actions.start_limit_burst == 0 {
        return true;
    }
    let mut restarts = RESTARTS.lock().unwrap();
    let times = restarts.entry(id.clone()).or_default();
    let now = Instant::now();
    times.retain(|t| now.duration_since(*t) < actions.start_limit_interval);
    if times.len() >= actions.start_limit_burst as usize {
        return false;
    }
    times.push(now);
    true
}

fn after_stop(
    id: UnitId,
    termination: Option<ChildTermination>,
    was_running: bool,
    run_info: ArcMutRuntimeInfo,
) {
    if crate::shutdown::is_shutting_down() {
        return;
    }
    let Some((restart, restart_sec, actions)) = service_settings(&id, &run_info) else {
        return;
    };
    // A failed start without a dead process (missing binary, ExecStartPre= failed, ...)
    // counts as a failure.
    let wants_restart = match &termination {
        Some(t) => restart.should_restart(t),
        None => matches!(restart, ServiceRestart::Always | ServiceRestart::OnFailure),
    };

    if wants_restart {
        if may_restart(&id, &actions) {
            std::thread::sleep(restart_sec);
            let run_info = &*run_info.read().unwrap();
            let status = run_info
                .unit_table
                .get(&id)
                .map(|u| u.common.status.read().unwrap().clone());
            // not if it was stopped on purpose (shutdown, control interface) meanwhile
            let still_wanted = matches!(
                status,
                Some(UnitStatus::Started(_))
                    | Some(UnitStatus::Stopped(StatusStopped::StoppedUnexpected, _))
            );
            if still_wanted && !crate::shutdown::is_shutting_down() {
                info!("Restarting {}", id.name);
                // a failed start reports StartFailed itself
                if let Err(e) = crate::units::reactivate_unit(id, run_info) {
                    trace!("Restart failed: {}", e);
                }
            }
            return;
        }
        error!(
            "{} was restarted {} times within {:?}; not restarting it again",
            id.name, actions.start_limit_burst, actions.start_limit_interval
        );
        failed(&id, termination, &run_info);
        return;
    }

    if was_running {
        // it is gone for good: stop what requires it (upstream rustysd behaviour)
        let run_info_locked = &*run_info.read().unwrap();
        loop {
            match crate::units::deactivate_unit_recursive(&id, run_info_locked) {
                Err(e) if matches!(e.reason, UnitOperationErrorReason::DependencyError(_)) => {
                    continue
                }
                Err(e) => {
                    error!("{}", e);
                    break;
                }
                Ok(()) => break,
            }
        }
    }

    match termination {
        Some(t) if t.success() => succeeded(&id, Some(t), &run_info),
        _ => failed(&id, termination, &run_info),
    }
}

fn exit_status_of(termination: &Option<ChildTermination>) -> Option<i32> {
    match termination {
        Some(ChildTermination::Exit(code)) => Some(*code),
        Some(ChildTermination::Signal(sig)) => Some(128 + *sig as i32),
        None => None,
    }
}

fn failed(id: &UnitId, termination: Option<ChildTermination>, run_info: &ArcMutRuntimeInfo) {
    let (action, status) = {
        let r = run_info.read().unwrap();
        let actions = r.unit_table.get(id).map(|u| u.common.unit.actions.clone()).unwrap_or_default();
        let action = actions.failure_action.unwrap_or(r.config.default_failure_action);
        let status = actions
            .failure_exit_status
            .map(i32::from)
            .or(exit_status_of(&termination).filter(|c| *c != 0))
            .unwrap_or(1);
        (action, status)
    };
    error!("{} failed ({:?})", id.name, termination);
    match action {
        UnitAction::None => exit_if_nothing_left(run_info, 1),
        UnitAction::Exit => crate::shutdown::request_exit(status, false, run_info.clone()),
        UnitAction::ExitForce => crate::shutdown::request_exit(status, true, run_info.clone()),
    }
}

fn succeeded(id: &UnitId, termination: Option<ChildTermination>, run_info: &ArcMutRuntimeInfo) {
    let (action, status) = {
        let r = run_info.read().unwrap();
        let actions = r.unit_table.get(id).map(|u| u.common.unit.actions.clone()).unwrap_or_default();
        let status = actions
            .success_exit_status
            .map(i32::from)
            .or(exit_status_of(&termination))
            .unwrap_or(0);
        (actions.success_action, status)
    };
    info!("{} finished", id.name);
    match action {
        UnitAction::None => exit_if_nothing_left(run_info, 1),
        UnitAction::Exit => crate::shutdown::request_exit(status, false, run_info.clone()),
        UnitAction::ExitForce => crate::shutdown::request_exit(status, true, run_info.clone()),
    }
}

/// After startup, exit 0 when no service process is left and no socket is waiting for
/// connections: the container's work is done (e.g. only oneshot jobs). `own_events` is
/// how many pending events the caller itself accounts for (1 from an event handler).
fn exit_if_nothing_left(run_info: &ArcMutRuntimeInfo, own_events: usize) {
    if !BOOT_DONE.load(Ordering::SeqCst)
        || crate::shutdown::is_shutting_down()
        || PENDING.load(Ordering::SeqCst) > own_events
    {
        return;
    }
    {
        let r = run_info.read().unwrap();
        let processes = r
            .pid_table
            .lock()
            .unwrap()
            .values()
            .any(|e| matches!(e, PidEntry::Service(..) | PidEntry::Helper(..)));
        let busy = r.unit_table.values().any(|u| {
            let status = u.common.status.read().unwrap();
            match &u.specific {
                Specific::Socket(_) => status.is_started(),
                Specific::Service(_) => *status == UnitStatus::Starting,
                Specific::Target(_) => false,
            }
        });
        if processes || busy {
            return;
        }
    }
    info!("No services left running");
    crate::shutdown::request_exit(0, false, run_info.clone());
}
