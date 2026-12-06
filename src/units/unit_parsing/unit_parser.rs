//! Parse all supported unit types / options for these and do needed operations like matching services <-> sockets and adding implicit dependencies like
//! all sockets to socket.target

use log::{debug, warn};

use crate::units::*;
use std::collections::HashMap;
use std::path::PathBuf;

pub type ParsedSection = HashMap<String, Vec<(u32, String)>>;
pub type ParsedFile = HashMap<String, ParsedSection>;

/// Parse a unit file into sections of `KEY -> [(entry number, value)]`.
///
/// Follows systemd's syntax rules (systemd.syntax(7)):
/// - `#` and `;` start comment lines
/// - a trailing `\` joins the line with the next one, the backslash becoming a space;
///   comment lines in the middle of a continuation are skipped
/// - a section may appear more than once; later occurrences add to it
/// - an empty assignment (`Foo=`) resets everything assigned to that key so far
/// - lines outside of any section are ignored
///
/// Keys are upper-cased so lookups are case-insensitive. Values are kept whole; list
/// settings are split by the code that interprets them (see [`split_list`]).
pub fn parse_file(content: &str) -> Result<ParsedFile, ParsingErrorReason> {
    let mut sections: ParsedFile = HashMap::new();
    let mut current: Option<String> = None;
    let mut entry_number = 0;
    let mut continued = String::new();

    let mut handle_line = |line: &str| {
        if line.starts_with('[') && line.ends_with(']') {
            sections.entry(line.to_owned()).or_default();
            current = Some(line.to_owned());
            return;
        }
        let Some(section_name) = &current else {
            return;
        };
        let Some((key, value)) = line.split_once('=') else {
            return;
        };
        let section = sections.get_mut(section_name).unwrap();
        let key = key.trim().to_uppercase();
        let value = value.trim();
        if value.is_empty() {
            section.remove(&key);
        } else {
            section
                .entry(key)
                .or_insert_with(Vec::new)
                .push((entry_number, value.to_owned()));
            entry_number += 1;
        }
    };

    for raw in content.lines() {
        let line = raw.trim();
        let is_comment = line.starts_with('#') || line.starts_with(';');
        if is_comment || (line.is_empty() && continued.is_empty()) {
            continue;
        }
        if let Some(head) = line.strip_suffix('\\') {
            continued.push_str(head);
            continued.push(' ');
            continue;
        }
        if continued.is_empty() {
            handle_line(line);
        } else {
            continued.push_str(line);
            handle_line(continued.trim());
            continued.clear();
        }
    }
    if !continued.is_empty() {
        handle_line(continued.trim());
    }

    Ok(sections)
}

/// Split a list-valued setting (`Wants=a.service b.service`). systemd separates list
/// entries with whitespace; commas are accepted too, since unit names can't contain them.
pub fn split_list(values: Vec<(u32, String)>) -> Vec<String> {
    values
        .iter()
        .flat_map(|(_, v)| {
            v.split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Settings that are accepted and deliberately ignored without a warning: they are
/// documentation, or only matter to a full systemd (isolation, `systemctl enable` aliases).
const SILENTLY_IGNORED: &[&str] = &[
    "DOCUMENTATION",
    "DEFAULTDEPENDENCIES",
    "ALLOWISOLATE",
    "IGNOREONISOLATE",
    "ALIAS",
    "ALSO",
    "DEFAULTINSTANCE",
    "SOURCEPATH",
];

/// Log a warning for every setting left in `section` after the known ones were taken out.
pub fn warn_unused(section: &ParsedSection, section_name: &str, path: &std::path::Path) {
    let mut keys: Vec<_> = section
        .keys()
        .filter(|k| !SILENTLY_IGNORED.contains(&k.as_str()))
        .collect();
    keys.sort();
    for key in keys {
        warn!("{}: ignoring unsupported setting {} in {}", path.display(), key, section_name);
    }
}

/// Unknown sections: `[X-...]` are vendor extensions and skipped silently, others warn.
pub fn warn_unknown_section(name: &str, path: &std::path::Path) {
    if !name.starts_with("[X-") {
        warn!("{}: ignoring unsupported section {}", path.display(), name);
    }
}

pub fn map_tupels_to_second<X, Y: Clone>(v: Vec<(X, Y)>) -> Vec<Y> {
    v.iter().map(|(_, scnd)| scnd.clone()).collect()
}

pub fn string_to_bool(s: &str) -> bool {
    if s.len() == 0 {
        return false;
    }

    let s_upper = &s.to_uppercase();
    let c: char = s_upper.chars().nth(0).unwrap();

    let is_num_and_one = s.len() == 1 && c == '1';
    *s_upper == *"YES" || *s_upper == *"TRUE" || is_num_and_one
}

/// `Environment=` assignments: each value is a space-separated list of `KEY=VALUE`
/// words with shell-like quoting. Later assignments override earlier ones.
fn parse_environment(values: &[(u32, String)]) -> Result<EnvVars, ParsingErrorReason> {
    let mut vars: Vec<(String, String)> = Vec::new();
    for (_, raw_line) in values {
        let split = shlex::split(raw_line).ok_or(ParsingErrorReason::Generic(format!(
            "Could not parse Environment: {}",
            raw_line
        )))?;
        debug!("Environment words: {:?}", split);
        for pair in split {
            let Some((key, val)) = pair.split_once('=') else {
                warn!("Ignoring Environment entry without '=': {}", pair);
                continue;
            };
            vars.retain(|(k, _)| k != key);
            vars.push((key.to_owned(), val.to_owned()));
        }
    }
    Ok(EnvVars { vars })
}

pub fn parse_unit_section(
    section: &mut ParsedSection,
) -> Result<ParsedUnitSection, ParsingErrorReason> {
    let wants = section.remove("WANTS");
    let requires = section.remove("REQUIRES");
    let after = section.remove("AFTER");
    let before = section.remove("BEFORE");
    let description = section.remove("DESCRIPTION");

    let mut actions = UnitActions::default();
    if let Some(a) = last_value(section.remove("FAILUREACTION")) {
        actions.failure_action = Some(parse_unit_action("FailureAction", &a)?);
    }
    if let Some(a) = last_value(section.remove("SUCCESSACTION")) {
        actions.success_action = parse_unit_action("SuccessAction", &a)?;
    }
    actions.failure_exit_status = parse_exit_status(section, "FAILUREACTIONEXITSTATUS")?;
    actions.success_exit_status = parse_exit_status(section, "SUCCESSACTIONEXITSTATUS")?;
    apply_start_limit(section, &mut actions)?;

    let condition_keys: Vec<String> = section
        .keys()
        .filter(|k| k.starts_with("CONDITION") || k.starts_with("ASSERT"))
        .cloned()
        .collect();
    let mut conditions = Vec::new();
    for key in condition_keys {
        for (_, value) in section.remove(&key).unwrap_or_default() {
            if let Some(c) = crate::units::conditions::parse_condition(&key, &value) {
                conditions.push(c);
            }
        }
    }

    Ok(ParsedUnitSection {
        actions,
        conditions,
        description: description
            .and_then(|mut x| x.pop())
            .map(|(_, d)| d)
            .unwrap_or_default(),
        wants: split_list(wants.unwrap_or_default()),
        requires: split_list(requires.unwrap_or_default()),
        after: split_list(after.unwrap_or_default()),
        before: split_list(before.unwrap_or_default()),
    })
}

fn parse_unit_action(key: &str, value: &str) -> Result<UnitAction, ParsingErrorReason> {
    Ok(match value {
        "none" => UnitAction::None,
        "exit" | "poweroff" | "reboot" | "halt" | "kexec" | "soft-reboot" => UnitAction::Exit,
        "exit-force" | "poweroff-force" | "reboot-force" | "halt-force" | "kexec-force"
        | "soft-reboot-force" | "poweroff-immediate" | "reboot-immediate"
        | "halt-immediate" => UnitAction::ExitForce,
        other => {
            return Err(ParsingErrorReason::UnknownSetting(
                key.to_owned(),
                other.to_owned(),
            ))
        }
    })
}

fn parse_exit_status(section: &mut ParsedSection, key: &str) -> Result<Option<u8>, ParsingErrorReason> {
    match last_value(section.remove(key)) {
        None => Ok(None),
        Some(v) => v
            .parse::<u8>()
            .map(Some)
            .map_err(|_| ParsingErrorReason::UnknownSetting(key.to_owned(), v)),
    }
}

/// StartLimitIntervalSec=/StartLimitBurst= (in [Unit]; older units put StartLimitInterval=
/// and StartLimitBurst= in [Service], which is also accepted).
pub fn apply_start_limit(
    section: &mut ParsedSection,
    actions: &mut UnitActions,
) -> Result<(), ParsingErrorReason> {
    let interval = last_value(section.remove("STARTLIMITINTERVALSEC"))
        .or(last_value(section.remove("STARTLIMITINTERVAL")));
    if let Some(i) = interval {
        actions.start_limit_interval = match super::parse_timespan(&i)? {
            Timeout::Duration(d) => d,
            Timeout::Infinity => std::time::Duration::ZERO,
        };
    }
    if let Some(b) = last_value(section.remove("STARTLIMITBURST")) {
        actions.start_limit_burst = b
            .parse()
            .map_err(|_| ParsingErrorReason::UnknownSetting("StartLimitBurst".into(), b))?;
    }
    Ok(())
}

/// `StandardOutput=` / `StandardError=`. `None` means "inherit", i.e. the output goes to
/// systemd-lite's own log. There is no journal, kmsg or syslog in a container, so those
/// targets are treated as inherit too.
fn make_stdio_option(setting: &str) -> Result<Option<StdIoOption>, ParsingErrorReason> {
    if let Some(p) = setting.strip_prefix("file:") {
        Ok(Some(StdIoOption::File(p.into())))
    } else if let Some(p) = setting.strip_prefix("truncate:") {
        Ok(Some(StdIoOption::File(p.into())))
    } else if let Some(p) = setting.strip_prefix("append:") {
        Ok(Some(StdIoOption::AppendFile(p.into())))
    } else {
        match setting {
            "null" => Ok(Some(StdIoOption::File("/dev/null".into()))),
            "inherit" | "journal" | "kmsg" | "syslog" | "tty" | "journal+console"
            | "kmsg+console" | "syslog+console" => Ok(None),
            _ => Err(ParsingErrorReason::UnsupportedSetting(format!(
                "StandardOutput/StandardError: {}",
                setting
            ))),
        }
    }
}

/// For single-valued settings systemd uses the last assignment (which is how drop-ins
/// override a value).
pub fn last_value(values: Option<Vec<(u32, String)>>) -> Option<String> {
    values.and_then(|mut v| v.pop()).map(|(_, value)| value)
}

pub fn parse_exec_section(
    section: &mut ParsedSection,
) -> Result<ParsedExecSection, ParsingErrorReason> {
    let user = last_value(section.remove("USER"));
    let group = last_value(section.remove("GROUP"));
    let stdout = last_value(section.remove("STANDARDOUTPUT"));
    let stderr = last_value(section.remove("STANDARDERROR"));
    let syslog_level = match last_value(section.remove("SYSLOGLEVEL")) {
        Some(l) => crate::output::parse_level(&l).unwrap_or_else(|| {
            log::warn!("Ignoring unknown SyslogLevel={}", l);
            crate::output::LEVEL_INFO
        }),
        None => crate::output::LEVEL_INFO,
    };
    // lines are labelled with the unit name and there are no facilities to sort by
    section.remove("SYSLOGFACILITY");
    section.remove("SYSLOGIDENTIFIER");
    let syslog_level_prefix = match last_value(section.remove("SYSLOGLEVELPREFIX")) {
        Some(v) => string_to_bool(&v),
        None => true,
    };
    let supplementary_groups = section.remove("SUPPLEMENTARYGROUPS");
    let environment = section.remove("ENVIRONMENT");
    let environment_files = section.remove("ENVIRONMENTFILE");
    let pass_environment = split_list(section.remove("PASSENVIRONMENT").unwrap_or_default());
    let unset_environment = section
        .remove("UNSETENVIRONMENT")
        .unwrap_or_default()
        .iter()
        .flat_map(|(_, v)| shlex::split(v).unwrap_or_default())
        .collect::<Vec<_>>();
    let working_directory = last_value(section.remove("WORKINGDIRECTORY"));

    let mode = |key: &str, section: &mut ParsedSection| -> Result<Option<u32>, ParsingErrorReason> {
        match last_value(section.remove(key)) {
            None => Ok(None),
            Some(m) => u32::from_str_radix(&m, 8).map(Some).map_err(|_| {
                ParsingErrorReason::UnknownSetting(key.to_owned(), m.clone())
            }),
        }
    };
    let directories = ExecDirectories {
        runtime: split_list(section.remove("RUNTIMEDIRECTORY").unwrap_or_default()),
        state: split_list(section.remove("STATEDIRECTORY").unwrap_or_default()),
        cache: split_list(section.remove("CACHEDIRECTORY").unwrap_or_default()),
        logs: split_list(section.remove("LOGSDIRECTORY").unwrap_or_default()),
        configuration: split_list(section.remove("CONFIGURATIONDIRECTORY").unwrap_or_default()),
        runtime_mode: mode("RUNTIMEDIRECTORYMODE", section)?,
        state_mode: mode("STATEDIRECTORYMODE", section)?,
        cache_mode: mode("CACHEDIRECTORYMODE", section)?,
        logs_mode: mode("LOGSDIRECTORYMODE", section)?,
        configuration_mode: mode("CONFIGURATIONDIRECTORYMODE", section)?,
        preserve_runtime: last_value(section.remove("RUNTIMEDIRECTORYPRESERVE"))
            .map(|v| string_to_bool(&v))
            .unwrap_or(false),
    };
    for dir in directories
        .runtime
        .iter()
        .chain(&directories.state)
        .chain(&directories.cache)
        .chain(&directories.logs)
        .chain(&directories.configuration)
    {
        if dir.starts_with('/') || dir.split('/').any(|c| c == "..") {
            return Err(ParsingErrorReason::UnknownSetting(
                "RuntimeDirectory/StateDirectory/...".to_owned(),
                dir.clone(),
            ));
        }
    }

    let environment_files = environment_files
        .unwrap_or_default()
        .into_iter()
        .map(|(_, v)| match v.strip_prefix('-') {
            Some(p) => EnvironmentFile {
                path: p.trim().into(),
                optional: true,
            },
            None => EnvironmentFile {
                path: v.into(),
                optional: false,
            },
        })
        .collect();

    let working_directory = working_directory.map(|w| {
        let (w, optional) = match w.strip_prefix('-') {
            Some(rest) => (rest.to_owned(), true),
            None => (w, false),
        };
        if w == "~" {
            WorkingDirectory::Home
        } else {
            WorkingDirectory::Path {
                path: w.into(),
                optional,
            }
        }
    });

    let stdout_path = match stdout {
        Some(p) => make_stdio_option(&p)?,
        None => None,
    };
    let stderr_path = match stderr {
        Some(p) => make_stdio_option(&p)?,
        None => None,
    };

    let environment = match environment {
        Some(vec) => Some(parse_environment(&vec)?),
        None => None,
    };

    Ok(ParsedExecSection {
        user,
        group,
        stderr_path,
        stdout_path,
        syslog_level,
        syslog_level_prefix,
        supplementary_groups: split_list(supplementary_groups.unwrap_or_default()),
        environment,
        environment_files,
        pass_environment,
        unset_environment,
        working_directory,
        directories,
    })
}

/// `[Install]` is only read by `systemctl enable`, which turns it into `.wants/` and
/// `.requires/` symlinks. At runtime the symlinks are what counts, so this section is
/// parsed (for the control interface) but does not create dependencies.
pub fn parse_install_section(
    section: &mut ParsedSection,
) -> Result<ParsedInstallSection, ParsingErrorReason> {
    let wantedby = section.remove("WANTEDBY");
    let requiredby = section.remove("REQUIREDBY");

    Ok(ParsedInstallSection {
        wanted_by: split_list(wantedby.unwrap_or_default()),
        required_by: split_list(requiredby.unwrap_or_default()),
    })
}

pub fn get_file_list(path: &PathBuf) -> Result<Vec<std::fs::DirEntry>, ParsingErrorReason> {
    if !path.exists() {
        return Err(ParsingErrorReason::Generic(format!(
            "Path to services does not exist: {:?}",
            path
        )));
    }
    if !path.is_dir() {
        return Err(ParsingErrorReason::Generic(format!(
            "Path to services does not exist: {:?}",
            path
        )));
    }
    let mut files: Vec<_> = match std::fs::read_dir(path) {
        Ok(iter) => {
            let files_vec = iter.fold(Ok(Vec::new()), |acc, file| {
                if let Ok(mut files) = acc {
                    match file {
                        Ok(f) => {
                            files.push(f);
                            Ok(files)
                        }
                        Err(e) => Err(e),
                    }
                } else {
                    acc
                }
            });
            match files_vec {
                Ok(files) => files,
                Err(e) => return Err(ParsingErrorReason::FileError(Box::new(e))),
            }
        }
        Err(e) => return Err(ParsingErrorReason::FileError(Box::new(e))),
    };
    files.sort_by(|l, r| l.path().cmp(&r.path()));

    Ok(files)
}
