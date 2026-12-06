//! Messages on the services' notification sockets (sd_notify) are parsed and applied to
//! the respective service. Their stdout/stderr is handled by `output`.

use log::trace;
use log::warn;

use crate::platform::reset_event_fd;
use crate::runtime_info::*;
use crate::services::Service;
use crate::units::*;
use std::{collections::HashMap, os::unix::io::AsRawFd};

fn collect_from_srvc<F>(run_info: ArcMutRuntimeInfo, f: F) -> HashMap<i32, UnitId>
where
    F: Fn(&mut HashMap<i32, UnitId>, &Service, UnitId),
{
    let run_info_locked = run_info.read().unwrap();
    let unit_table = &run_info_locked.unit_table;
    unit_table
        .iter()
        .fold(HashMap::new(), |mut map, (id, srvc_unit)| {
            if let Specific::Service(srvc) = &srvc_unit.specific {
                // A service being started (or stopped) holds its state lock for the whole
                // operation and reads its own streams meanwhile. Skip it rather than
                // stalling every other service's output; the eventfd fires when it's done.
                if let Ok(state) = srvc.state.try_read() {
                    f(&mut map, &state.srvc, id.clone());
                }
            }
            map
        })
}

pub fn handle_all_streams(run_info: ArcMutRuntimeInfo) {
    let eventfd = { run_info.read().unwrap().notification_eventfd };
    loop {
        // need to collect all again. There might be a newly started service
        let fd_to_srvc_id = collect_from_srvc(run_info.clone(), |map, srvc, id| {
            if let Some(socket) = &srvc.notifications {
                map.insert(socket.as_raw_fd(), id);
            }
        });

        let mut fdset = nix::sys::select::FdSet::new();
        for fd in fd_to_srvc_id.keys() {
            fdset.insert(*fd);
        }
        fdset.insert(eventfd.read_end());

        let result = nix::sys::select::select(None, Some(&mut fdset), None, None, None);

        let run_info_locked = run_info.read().unwrap();
        let unit_table = &run_info_locked.unit_table;
        match result {
            Ok(_) => {
                if fdset.contains(eventfd.read_end()) {
                    trace!("Interrupted notification select because the eventfd fired");
                    reset_event_fd(eventfd);
                    trace!("Reset eventfd value");
                }
                let mut buf = [0u8; 512];
                for (fd, id) in &fd_to_srvc_id {
                    if fdset.contains(*fd) {
                        if let Some(srvc_unit) = unit_table.get(id) {
                            if let Specific::Service(srvc) = &srvc_unit.specific {
                                let Ok(mut guard) = srvc.state.try_write() else {
                                    continue;
                                };
                                let mut_state = &mut *guard;
                                if let Some(socket) = &mut_state.srvc.notifications {
                                    let old_flags =
                                        nix::fcntl::fcntl(*fd, nix::fcntl::FcntlArg::F_GETFL)
                                            .unwrap();

                                    let old_flags =
                                        nix::fcntl::OFlag::from_bits(old_flags).unwrap();
                                    let mut new_flags = old_flags.clone();
                                    new_flags.insert(nix::fcntl::OFlag::O_NONBLOCK);
                                    nix::fcntl::fcntl(
                                        *fd,
                                        nix::fcntl::FcntlArg::F_SETFL(new_flags),
                                    )
                                    .unwrap();
                                    let bytes = {
                                        match socket.recv(&mut buf[..]) {
                                            Ok(b) => b,
                                            Err(e) => match e.kind() {
                                                std::io::ErrorKind::WouldBlock => 0,
                                                _ => panic!("{}", e),
                                            },
                                        }
                                    };
                                    nix::fcntl::fcntl(
                                        *fd,
                                        nix::fcntl::FcntlArg::F_SETFL(old_flags),
                                    )
                                    .unwrap();
                                    let note_str =
                                        String::from_utf8(buf[..bytes].to_vec()).unwrap();
                                    mut_state.srvc.notifications_buffer.push_str(&note_str);
                                    crate::notification_handler::handle_notifications_from_buffer(
                                        &mut mut_state.srvc,
                                        &srvc_unit.id.name,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            // a unit being stopped closed its socket meanwhile; the next round won't have it
            Err(nix::Error::EBADF) => trace!("Notification socket closed while selecting"),
            Err(e) => {
                warn!("Error while selecting: {}", e);
            }
        }
    }
}

pub fn handle_notification_message(msg: &str, srvc: &mut Service, name: &str) {
    let split: Vec<_> = msg.split('=').collect();
    match split[0] {
        "STATUS" => {
            srvc.status_msgs.push(split[1].to_owned());
            trace!(
                "New status message pushed from service {}: {}",
                name,
                srvc.status_msgs.last().unwrap()
            );
        }
        "READY" => {
            srvc.signaled_ready = true;
        }
        _ => {
            warn!("Unknown notification name{}", split[0]);
        }
    }
}

/// The buffer holds whole datagrams from NOTIFY_SOCKET. Each datagram is complete: a
/// newline-separated list of assignments where the last one needs no trailing newline
/// (sd_notify(3)), so process everything and clear the buffer.
pub fn handle_notifications_from_buffer(srvc: &mut Service, name: &str) {
    let buffer = std::mem::take(&mut srvc.notifications_buffer);
    for line in buffer.split('\n').filter(|l| !l.is_empty()) {
        handle_notification_message(line, srvc, name);
    }
}
