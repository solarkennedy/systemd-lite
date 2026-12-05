mod dependency_resolving;
mod search_path;
pub use dependency_resolving::*;
pub use search_path::*;
use log::{debug, error, info, trace, warn};

use crate::runtime_info::*;
use crate::units::*;

use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::TryInto;
use std::path::PathBuf;

#[derive(Debug)]
pub enum LoadingError {
    Parsing(ParsingError),
    Dependency(DependencyError),
}

#[derive(Debug)]
pub struct DependencyError {
    msg: String,
}

impl std::convert::From<String> for DependencyError {
    fn from(s: String) -> DependencyError {
        DependencyError { msg: s }
    }
}

impl std::fmt::Display for DependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Dependency resolving error: {}", self.msg)
    }
}

impl std::convert::From<DependencyError> for LoadingError {
    fn from(s: DependencyError) -> Self {
        LoadingError::Dependency(s)
    }
}

impl std::convert::From<ParsingError> for LoadingError {
    fn from(s: ParsingError) -> Self {
        LoadingError::Parsing(s)
    }
}

/// Load the units needed to reach `target_unit`, the way systemd does: starting from the
/// target, look each unit up in the search path and follow its `Wants=`/`Requires=` (from
/// the file and from `.wants/`/`.requires/` directories). Sockets pull in the service they
/// activate and vice versa. `[Install]` sections are not followed; only the symlinks that
/// `systemctl enable` made from them count.
///
/// A unit that is masked, missing, of an unsupported type or fails to parse is left out
/// with a log message, and dependencies on it are dropped. Only the target itself is
/// required to load.
pub fn load_all_units(
    paths: &[PathBuf],
    target_unit: &str,
) -> Result<HashMap<UnitId, Unit>, LoadingError> {
    let search = UnitSearchPath::new(paths);
    debug!("Unit search path: {:?}", search.dirs());

    let mut unit_table: HashMap<UnitId, Unit> = HashMap::new();
    let mut aliases: HashMap<String, String> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::from([target_unit.to_owned()]);

    while let Some(name) = queue.pop_front() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let is_target = name == target_unit;
        let fail = |msg: String| -> Result<(), LoadingError> {
            if is_target {
                Err(LoadingError::Dependency(msg.into()))
            } else {
                Ok(())
            }
        };
        if TryInto::<UnitId>::try_into(name.as_str()).is_err() {
            debug!("Skipping {}: unit type not supported", name);
            fail(format!("Unit type of {} is not supported", name))?;
            continue;
        }
        if !is_target {
            if let Some(why) = not_for_containers(&name) {
                debug!("Skipping {}: {}", name, why);
                continue;
            }
        }
        let (path, canonical) = match search.lookup(&name) {
            Lookup::Found { path, name } => (Some(path), name),
            Lookup::Builtin { name } => (None, name),
            Lookup::Masked => {
                info!("Skipping {}: masked", name);
                fail(format!("Unit {} is masked", name))?;
                continue;
            }
            Lookup::NotFound => {
                debug!("Skipping {}: no unit file found", name);
                fail(format!("Unit {} not found in {:?}", name, search.dirs()))?;
                continue;
            }
        };

        // Dependency directories of the requested name and (for aliases) the real one.
        let mut wants = search.dependency_dir_entries(&name, "wants");
        let mut requires = search.dependency_dir_entries(&name, "requires");
        if canonical != name {
            trace!("{} is an alias of {}", name, canonical);
            aliases.insert(name.clone(), canonical.clone());
            wants.extend(search.dependency_dir_entries(&canonical, "wants"));
            requires.extend(search.dependency_dir_entries(&canonical, "requires"));
            if !seen.insert(canonical.clone()) {
                // already loaded under its real name; just attach the extra dependencies
                if let Some(unit) = unit_table.values_mut().find(|u| u.id.name == canonical) {
                    add_dependency_dir_entries(unit, wants, requires);
                }
                continue;
            }
        }

        let parsed = match &path {
            Some(path) => parse_unit_file(path, &canonical),
            None => parse_builtin_unit(&canonical),
        };
        let mut unit = match parsed {
            Ok(unit) => unit,
            Err(e) => {
                error!("Skipping {}: {}", canonical, e);
                fail(e)?;
                continue;
            }
        };
        match &path {
            Some(path) => trace!("Loaded {} from {:?}", canonical, path),
            None => trace!("Loaded {} (built-in)", canonical),
        }

        // [Install] is for `systemctl enable`, not a runtime dependency.
        unit.common.dependencies.wanted_by.clear();
        unit.common.dependencies.required_by.clear();
        add_dependency_dir_entries(&mut unit, wants, requires);

        let deps = &unit.common.dependencies;
        queue.extend(deps.wants.iter().map(|id| id.name.clone()));
        queue.extend(deps.requires.iter().map(|id| id.name.clone()));
        match &unit.specific {
            Specific::Socket(sock) => {
                queue.extend(sock.conf.services.iter().map(|id| id.name.clone()));
                queue.push_back(format!("{}.service", unit.id.name_without_suffix()));
            }
            Specific::Service(srvc) => {
                queue.extend(srvc.conf.sockets.iter().map(|id| id.name.clone()));
            }
            Specific::Target(_) => {}
        }
        unit_table.insert(unit.id.clone(), unit);
    }

    resolve_aliases(&mut unit_table, &aliases);
    drop_missing_references(&mut unit_table);

    trace!("Units found: {}", unit_table.len());

    fill_dependencies(&mut unit_table).map_err(|e| LoadingError::Dependency(e.into()))?;

    let target_name = aliases
        .get(target_unit)
        .map(String::as_str)
        .unwrap_or(target_unit);
    prune_units(target_name, &mut unit_table).map_err(|e| LoadingError::Dependency(e.into()))?;
    trace!("Finished pruning units");

    let removed_ids = prune_unused_sockets(&mut unit_table);
    trace!("Finished pruning sockets");

    cleanup_removed_ids(&mut unit_table, &removed_ids);

    Ok(unit_table)
}

/// Units that only make sense on a machine that systemd booted: systemd's own daemons
/// (journald, udevd, logind, networkd, tmpfiles, ...) and console/boot plumbing. They
/// show up when an image contains the systemd package, pulled in by its targets.
/// Returns why the unit is skipped.
pub fn not_for_containers(name: &str) -> Option<&'static str> {
    const BOOT_PLUMBING: &[&str] = &[
        "getty-static.service",
        "console-getty.service",
        "kmod-static-nodes.service",
        "ldconfig.service",
        "plymouth-start.service",
        "plymouth-read-write.service",
        "plymouth-quit.service",
        "plymouth-quit-wait.service",
    ];
    if name.starts_with("systemd-") {
        Some("part of systemd itself, not run in a container")
    } else if name.starts_with("dbus-org.freedesktop.") {
        Some("alias of a systemd service, not run in a container")
    } else if BOOT_PLUMBING.contains(&name)
        || name.starts_with("getty@")
        || name.starts_with("serial-getty@")
        || name.starts_with("container-getty@")
    {
        Some("console/boot service, not needed in a container")
    } else {
        None
    }
}

fn add_dependency_dir_entries(unit: &mut Unit, wants: Vec<String>, requires: Vec<String>) {
    let to_ids = |names: Vec<String>| -> Vec<UnitId> {
        names
            .iter()
            .filter_map(|n| n.as_str().try_into().ok())
            .collect()
    };
    let wants = to_ids(wants);
    let requires = to_ids(requires);
    unit.common.unit.refs_by_name.extend(wants.iter().cloned());
    unit.common.unit.refs_by_name.extend(requires.iter().cloned());
    unit.common.dependencies.wants.extend(wants);
    unit.common.dependencies.requires.extend(requires);
    unit.dedup_dependencies();
}

/// Rewrite references to an alias (`default.target`) into the real unit (`multi-user.target`).
fn resolve_aliases(units: &mut UnitTable, aliases: &HashMap<String, String>) {
    if aliases.is_empty() {
        return;
    }
    let fix = |ids: &mut Vec<UnitId>| {
        for id in ids.iter_mut() {
            if let Some(real) = aliases.get(&id.name) {
                id.name = real.clone();
            }
        }
    };
    for unit in units.values_mut() {
        let deps = &mut unit.common.dependencies;
        fix(&mut deps.wants);
        fix(&mut deps.requires);
        fix(&mut deps.wanted_by);
        fix(&mut deps.required_by);
        fix(&mut deps.after);
        fix(&mut deps.before);
        fix(&mut unit.common.unit.refs_by_name);
        match &mut unit.specific {
            Specific::Socket(sock) => fix(&mut sock.conf.services),
            Specific::Service(srvc) => fix(&mut srvc.conf.sockets),
            Specific::Target(_) => {}
        }
        unit.dedup_dependencies();
    }
}

/// Drop references to units that weren't loaded. Ordering against an absent unit is
/// meaningless and wanting one is allowed to fail; requiring one would make systemd fail
/// the requiring unit, which we only warn about for now.
fn drop_missing_references(units: &mut UnitTable) {
    let present: HashSet<UnitId> = units.keys().cloned().collect();
    for unit in units.values_mut() {
        let name = unit.id.name.clone();
        let deps = &mut unit.common.dependencies;
        for id in deps.requires.iter().filter(|id| !present.contains(*id)) {
            warn!("{} requires {}, which is not loaded; ignoring", name, id.name);
        }
        for list in [
            &mut deps.wants,
            &mut deps.requires,
            &mut deps.wanted_by,
            &mut deps.required_by,
            &mut deps.after,
            &mut deps.before,
        ] {
            list.retain(|id| present.contains(id));
        }
        unit.common.unit.refs_by_name.retain(|id| present.contains(id));
        match &mut unit.specific {
            Specific::Socket(sock) => sock.conf.services.retain(|id| present.contains(id)),
            Specific::Service(srvc) => srvc.conf.sockets.retain(|id| present.contains(id)),
            Specific::Target(_) => {}
        }
    }
}

fn cleanup_removed_ids(
    units: &mut std::collections::HashMap<UnitId, Unit>,
    removed_ids: &Vec<UnitId>,
) {
    for unit in units.values_mut() {
        for id in removed_ids {
            unit.common.dependencies.remove_id(id);
        }
    }
}

fn prune_unused_sockets(sockets: &mut UnitTable) -> Vec<UnitId> {
    let mut ids_to_remove = Vec::new();
    for unit in sockets.values() {
        if let Specific::Socket(sock) = &unit.specific {
            if sock.conf.services.is_empty() {
                trace!(
                    "Prune socket {} because it was not added to any service",
                    unit.id.name
                );
                ids_to_remove.push(unit.id.clone());
            }
        }
    }
    for id in &ids_to_remove {
        sockets.remove(id);
    }
    ids_to_remove
}
