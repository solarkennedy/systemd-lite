//! Handle signals send to this process from either the outside or the child processes

use crate::runtime_info::*;
use crate::services;
use log::error;
use log::info;
use log::trace;
use signal_hook::iterator::Signals;

/// systemd's halt/poweroff/reboot/kexec requests (SIGRTMIN+3..6), e.g. from
/// `docker stop` with systemd images' usual STOPSIGNAL SIGRTMIN+3. In a container they
/// all mean: stop all units, then exit.
pub const SHUTDOWN_RT_SIGNALS: [i32; 4] = [3, 4, 5, 6];
/// The same, immediately (SIGRTMIN+13..16): exit without stopping units first.
pub const IMMEDIATE_RT_SIGNALS: [i32; 4] = [13, 14, 15, 16];

/// SIGRTMIN as systemd, Docker and kill(1) count it: glibc's 34. musl reserves one more
/// real-time signal and reports 35, so SYSTEMD_SIGRTMIN in a static musl build would put
/// "SIGRTMIN+3" on 38 instead of the 37 everyone else sends.
pub const SYSTEMD_SIGRTMIN: i32 = 34;

pub fn handle_signals(mut signals: Signals, run_info: ArcMutRuntimeInfo) {
    loop {
        // Pick up new signals
        for signal in signals.forever() {
            match signal as libc::c_int {
                signal_hook::consts::SIGCHLD => {
                    std::iter::from_fn(get_next_exited_child)
                        .take_while(Result::is_ok)
                        .for_each(|val| {
                            let run_info_clone = run_info.clone();
                            match val {
                                Ok((pid, code)) => services::service_exit_handler_new_thread(
                                    pid,
                                    code,
                                    run_info_clone,
                                ),
                                Err(e) => {
                                    error!("{}", e);
                                }
                            }
                        });
                }
                signal_hook::consts::SIGTERM
                | signal_hook::consts::SIGINT
                | signal_hook::consts::SIGQUIT => {
                    info!("Received termination signal. systemd-lite checking out");
                    crate::shutdown::shutdown_sequence(run_info.clone());
                }
                rt if SHUTDOWN_RT_SIGNALS.contains(&(rt - SYSTEMD_SIGRTMIN)) => {
                    info!("Received SIGRTMIN+{}: shutting down", rt - SYSTEMD_SIGRTMIN);
                    crate::shutdown::shutdown_sequence(run_info.clone());
                }
                rt if IMMEDIATE_RT_SIGNALS.contains(&(rt - SYSTEMD_SIGRTMIN)) => {
                    info!("Received SIGRTMIN+{}: exiting immediately", rt - SYSTEMD_SIGRTMIN);
                    crate::shutdown::request_exit(0, true, run_info.clone());
                }

                _ => unreachable!(),
            }
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
pub enum ChildTermination {
    Signal(nix::sys::signal::Signal),
    Exit(i32),
}

impl ChildTermination {
    pub fn success(&self) -> bool {
        match self {
            ChildTermination::Signal(_) => false,
            ChildTermination::Exit(code) => *code == 0,
        }
    }
}

type ChildIterElem = Result<(nix::unistd::Pid, ChildTermination), nix::Error>;

fn get_next_exited_child() -> Option<ChildIterElem> {
    let wait_any_pid = nix::unistd::Pid::from_raw(-1);
    let wait_flags = nix::sys::wait::WaitPidFlag::WNOHANG;
    match nix::sys::wait::waitpid(wait_any_pid, Some(wait_flags)) {
        Ok(exit_status) => match exit_status {
            nix::sys::wait::WaitStatus::Exited(pid, code) => {
                Some(Ok((pid, ChildTermination::Exit(code))))
            }
            nix::sys::wait::WaitStatus::Signaled(pid, signal, _dumped_core) => {
                // signals get handed to the parent if the child got killed by it but didnt handle the
                // signal itself
                // we dont care if the service dumped it's core
                Some(Ok((pid, ChildTermination::Signal(signal))))
            }
            nix::sys::wait::WaitStatus::StillAlive => {
                trace!("No more state changes to poll");
                None
            }
            _ => {
                trace!("Ignored child signal received with code: {:?}", exit_status);
                // return next child, we dont care about other events like stop/continue of children
                get_next_exited_child()
            }
        },
        Err(e) => {
            if let nix::Error::ECHILD = e {
            } else {
                trace!("Error while waiting: {}", e);
            }
            Some(Err(e))
        }
    }
}
