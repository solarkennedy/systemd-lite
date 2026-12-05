use log::trace;

use crate::runtime_info::*;
use crate::units;

use std::collections::HashMap;
use std::path::PathBuf;

/// Loads a unit with a given name from the unit search path.
pub fn load_new_unit(unit_dirs: &[PathBuf], find_name: &str) -> Result<units::Unit, String> {
    match units::UnitSearchPath::new(unit_dirs).lookup(find_name) {
        units::Lookup::Found { path, name } => units::parse_unit_file(&path, &name),
        units::Lookup::Builtin { name } => units::parse_builtin_unit(&name),
        units::Lookup::Masked => Err(format!("Unit {} is masked", find_name)),
        units::Lookup::NotFound => Err(format!("Cannot find unit file for unit: {}", find_name)),
    }
}

// check that all names referenced in the new units exist either in the old units
// or in the new units
fn check_all_names_exist(
    new_units: &HashMap<units::UnitId, units::Unit>,
    unit_table_locked: &UnitTable,
) -> Result<(), String> {
    let mut names_needed = Vec::new();
    for new_unit in new_units.values() {
        names_needed.extend(new_unit.common.unit.refs_by_name.iter().cloned());
    }

    let mut names_needed: std::collections::HashMap<_, _> =
        names_needed.iter().map(|name| (name, ())).collect();

    for unit in unit_table_locked.values() {
        for new_unit in new_units.values() {
            if unit.id == new_unit.id {
                return Err(format!("Id {} exists already", new_unit.id));
            }
            if unit.id.name == new_unit.id.name {
                return Err(format!("Name {} exists already", new_unit.id.name));
            }
        }
        if names_needed.contains_key(&unit.id) {
            names_needed.remove(&unit.id).unwrap();
        }
    }
    for unit in new_units.values() {
        if names_needed.contains_key(&unit.id) {
            names_needed.remove(&unit.id).unwrap();
        }
    }
    if names_needed.len() > 0 {
        return Err(format!(
            "Names referenced by unit but not found in the known set of units: {:?}",
            names_needed.keys().collect::<Vec<_>>()
        ));
    }
    Ok(())
}

/// Inserts new units but first checks that the units referenced by the new units do exist
pub fn insert_new_units(new_units: UnitTable, run_info: &mut RuntimeInfo) -> Result<(), String> {
    // TODO check if new unit only refs existing units
    // TODO check if all ref'd units are not failed
    {
        let unit_table = &mut run_info.unit_table;
        trace!("Check all names exist");
        check_all_names_exist(&new_units, unit_table)?;

        for (new_id, new_unit) in new_units.into_iter() {
            trace!("Add new unit: {}", new_unit.id.name);
            // Setup relations of before <-> after / requires <-> requiredby
            for unit in unit_table.values_mut() {
                if new_unit.common.dependencies.after.contains(&unit.id) {
                    unit.common.dependencies.before.push(new_id.clone());
                }
                if new_unit.common.dependencies.before.contains(&unit.id) {
                    unit.common.dependencies.after.push(new_id.clone());
                }
                if new_unit.common.dependencies.requires.contains(&unit.id) {
                    unit.common.dependencies.required_by.push(new_id.clone());
                }
                if new_unit.common.dependencies.wants.contains(&unit.id) {
                    unit.common.dependencies.wanted_by.push(new_id.clone());
                }
                if new_unit.common.dependencies.required_by.contains(&unit.id) {
                    unit.common.dependencies.requires.push(new_id.clone());
                }
                if new_unit.common.dependencies.wanted_by.contains(&unit.id) {
                    unit.common.dependencies.wants.push(new_id.clone());
                }
            }
            unit_table.insert(new_id, new_unit);
        }
    }
    Ok(())
}
