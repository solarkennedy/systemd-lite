use crate::services::*;
use crate::sockets::*;
use crate::units::*;

#[cfg(feature = "cgroups")]
use log::trace;

use std::convert::TryInto;
use std::path::PathBuf;
use std::sync::RwLock;

#[cfg(feature = "cgroups")]
fn make_cgroup_path(srvc_name: &str) -> Result<PathBuf, String> {
    let systemd_lite_cgroup =
        crate::platform::cgroups::get_own_freezer(&PathBuf::from("/sys/fs/cgroup"))
            .map_err(|e| format!("Couldnt get own cgroup: {}", e))?;
    let service_cgroup = systemd_lite_cgroup.join(srvc_name);
    trace!(
        "Service {} will be moved into cgroup: {:?}",
        srvc_name,
        service_cgroup
    );
    Ok(service_cgroup)
}

#[cfg(not(feature = "cgroups"))]
fn make_cgroup_path(_srvc_name: &str) -> Result<PathBuf, String> {
    // doesnt matter, wont be used anyways
    Ok(PathBuf::from("/ree"))
}

pub fn unit_from_parsed_service(conf: ParsedServiceConfig) -> Result<Unit, String> {
    // TODO make the cgroup path dynamic so multiple systemd-lite instances can exist
    let platform_specific = PlatformSpecificServiceFields {
        #[cfg(target_os = "linux")]
        cgroup_path: make_cgroup_path(&conf.common.name)?,
    };

    let mut sockets: Vec<UnitId> = Vec::new();
    for sock in conf.srvc.sockets {
        sockets.push(sock.as_str().try_into()?);
    }

    let mut common = make_common_from_parsed(conf.common.unit, conf.common.install)?;
    common.unit.refs_by_name.extend(sockets.iter().cloned());

    Ok(Unit {
        id: UnitId {
            kind: UnitIdKind::Service,
            name: conf.common.name,
        },
        common,
        specific: Specific::Service(ServiceSpecific {
            conf: ServiceConfig {
                exec_config: conf.srvc.exec_section.try_into()?,
                sockets: sockets,
                accept: conf.srvc.accept,
                dbus_name: conf.srvc.dbus_name,
                pid_file: conf.srvc.pid_file,
                restart: conf.srvc.restart,
                restart_sec: conf.srvc.restart_sec,
                notifyaccess: conf.srvc.notifyaccess,
                exec: conf.srvc.exec,
                startpre: conf.srvc.startpre,
                startpost: conf.srvc.startpost,
                stop: conf.srvc.stop,
                stoppost: conf.srvc.stoppost,
                srcv_type: conf.srvc.srcv_type,
                starttimeout: conf.srvc.starttimeout,
                stoptimeout: conf.srvc.stoptimeout,
                generaltimeout: conf.srvc.generaltimeout,
                platform_specific,
            },
            state: RwLock::new(ServiceState {
                common: CommonState::default(),
                srvc: Service {
                    pid: None,
                    status_msgs: Vec::new(),
                    process_group: None,
                    signaled_ready: false,
                    notifications: None,
                    notifications_path: None,
                    stdout: None,
                    stderr: None,
                    notifications_buffer: String::new(),
                },
            }),
        }),
    })
}

pub fn unit_from_parsed_socket(conf: ParsedSocketConfig) -> Result<Unit, String> {
    let mut services: Vec<UnitId> = Vec::new();
    for srvc in conf.sock.services {
        services.push(srvc.as_str().try_into()?);
    }

    let mut common = make_common_from_parsed(conf.common.unit, conf.common.install)?;
    common.unit.refs_by_name.extend(services.iter().cloned());

    Ok(Unit {
        id: UnitId {
            kind: UnitIdKind::Socket,
            name: conf.common.name,
        },
        common,
        specific: Specific::Socket(SocketSpecific {
            conf: SocketConfig {
                exec_config: conf.sock.exec_section.try_into()?,
                filedesc_name: conf.sock.filedesc_name.unwrap_or("unknown".to_owned()),
                services: services,
                sockets: conf.sock.sockets.into_iter().map(Into::into).collect(),
            },
            state: RwLock::new(SocketState {
                common: CommonState::default(),
                sock: Socket { activated: false },
            }),
        }),
    })
}
pub fn unit_from_parsed_target(conf: ParsedTargetConfig) -> Result<Unit, String> {
    Ok(Unit {
        id: UnitId {
            kind: UnitIdKind::Target,
            name: conf.common.name,
        },
        common: make_common_from_parsed(conf.common.unit, conf.common.install)?,
        specific: Specific::Target(TargetSpecific {
            state: RwLock::new(TargetState {
                common: CommonState::default(),
            }),
        }),
    })
}

impl From<ParsedSingleSocketConfig> for SingleSocketConfig {
    fn from(parsed: ParsedSingleSocketConfig) -> SingleSocketConfig {
        SingleSocketConfig {
            kind: parsed.kind,
            specialized: parsed.specialized,
        }
    }
}

impl std::convert::TryFrom<ParsedExecSection> for ExecConfig {
    type Error = String;
    fn try_from(parsed: ParsedExecSection) -> Result<ExecConfig, String> {
        // Like systemd: with User= but no Group=, use the user's primary group.
        let (uid, user_gid) = match &parsed.user {
            Some(user) => {
                let entry = match user.parse::<u32>() {
                    Ok(uid) => nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid)),
                    Err(_) => nix::unistd::User::from_name(user),
                }
                .map_err(|e| format!("Looking up user {}: {}", user, e))?;
                match (entry, user.parse::<u32>()) {
                    (Some(entry), _) => (entry.uid, Some(entry.gid)),
                    // a numeric uid without a passwd entry is allowed
                    (None, Ok(uid)) => (nix::unistd::Uid::from_raw(uid), None),
                    (None, Err(_)) => return Err(format!("No such user: {}", user)),
                }
            }
            None => (nix::unistd::getuid(), None),
        };

        let resolve_group = |group: &str| -> Result<nix::unistd::Gid, String> {
            if let Ok(gid) = group.parse::<u32>() {
                return Ok(nix::unistd::Gid::from_raw(gid));
            }
            match nix::unistd::Group::from_name(group) {
                Ok(Some(entry)) => Ok(entry.gid),
                Ok(None) => Err(format!("No such group: {}", group)),
                Err(e) => Err(format!("Looking up group {}: {}", group, e)),
            }
        };

        let gid = match &parsed.group {
            Some(group) => resolve_group(group)?,
            None => user_gid.unwrap_or_else(nix::unistd::getgid),
        };

        let supp_gids = parsed
            .supplementary_groups
            .iter()
            .map(|g| resolve_group(g))
            .collect::<Result<Vec<_>, _>>()?;

        let user_name = match &parsed.user {
            Some(_) => nix::unistd::User::from_uid(uid)
                .ok()
                .flatten()
                .map(|u| u.name)
                .or(parsed.user.clone()),
            None => None,
        };
        Ok(ExecConfig {
            user: uid,
            group: gid,
            user_name,
            supplementary_groups: supp_gids,
            stderr_path: parsed.stderr_path,
            stdout_path: parsed.stdout_path,
            syslog_level: parsed.syslog_level,
            syslog_level_prefix: parsed.syslog_level_prefix,
            environment: parsed.environment,
            environment_files: parsed.environment_files,
            pass_environment: parsed.pass_environment,
            unset_environment: parsed.unset_environment,
            working_directory: parsed.working_directory,
            directories: parsed.directories,
        })
    }
}

/// Turn unit names into ids, dropping kinds systemd-lite doesn't run (.mount, .timer,
/// .slice, ...). In a container those are handled by the runtime or not needed, so a
/// dependency on one is treated as satisfied.
fn supported_ids(names: Vec<String>) -> Vec<UnitId> {
    names
        .into_iter()
        .filter_map(|name| match name.as_str().try_into() {
            Ok(id) => Some(id),
            Err(_) => {
                log::debug!("Ignoring dependency on unsupported unit type: {}", name);
                None
            }
        })
        .collect()
}

fn make_common_from_parsed(
    unit: ParsedUnitSection,
    install: ParsedInstallSection,
) -> Result<Common, String> {
    let wants = supported_ids(unit.wants);
    let requires = supported_ids(unit.requires);
    let wanted_by = supported_ids(install.wanted_by);
    let required_by = supported_ids(install.required_by);
    let after = supported_ids(unit.after);
    let before = supported_ids(unit.before);

    let mut refs_by_name = Vec::new();
    refs_by_name.extend(wants.iter().cloned());
    refs_by_name.extend(wanted_by.iter().cloned());
    refs_by_name.extend(requires.iter().cloned());
    refs_by_name.extend(required_by.iter().cloned());
    refs_by_name.extend(before.iter().cloned());
    refs_by_name.extend(after.iter().cloned());

    Ok(Common {
        status: RwLock::new(UnitStatus::NeverStarted),
        unit: UnitConfig {
            description: unit.description,
            actions: unit.actions,
            conditions: unit.conditions,
            refs_by_name,
        },
        dependencies: Dependencies {
            wants,
            wanted_by,
            requires,
            required_by,
            after,
            before,
        },
    })
}

impl std::convert::TryInto<UnitId> for &str {
    type Error = String;
    fn try_into(self) -> Result<UnitId, String> {
        if self.ends_with(".target") {
            Ok(UnitId {
                name: self.to_owned(),
                kind: UnitIdKind::Target,
            })
        } else if self.ends_with(".service") {
            Ok(UnitId {
                name: self.to_owned(),
                kind: UnitIdKind::Service,
            })
        } else if self.ends_with(".socket") {
            Ok(UnitId {
                name: self.to_owned(),
                kind: UnitIdKind::Socket,
            })
        } else {
            Err(format!(
                "{} is not a valid unit name. The suffix is not supported.",
                self
            ))
        }
    }
}

impl std::convert::TryFrom<ParsedServiceConfig> for Unit {
    type Error = String;
    fn try_from(conf: ParsedServiceConfig) -> Result<Unit, String> {
        unit_from_parsed_service(conf)
    }
}
impl std::convert::TryFrom<ParsedSocketConfig> for Unit {
    type Error = String;
    fn try_from(conf: ParsedSocketConfig) -> Result<Unit, String> {
        unit_from_parsed_socket(conf)
    }
}
impl std::convert::TryFrom<ParsedTargetConfig> for Unit {
    type Error = String;
    fn try_from(conf: ParsedTargetConfig) -> Result<Unit, String> {
        unit_from_parsed_target(conf)
    }
}
