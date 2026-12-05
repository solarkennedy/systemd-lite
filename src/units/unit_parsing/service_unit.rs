use crate::units::*;
use std::path::PathBuf;

pub fn parse_service(
    parsed_file: ParsedFile,
    path: &PathBuf,
) -> Result<ParsedServiceConfig, ParsingErrorReason> {
    let mut service_config = None;
    let mut install_config = None;
    let mut unit_config = None;

    let mut legacy_limits: Option<ParsedSection> = None;
    for (name, mut section) in parsed_file {
        match name.as_str() {
            "[Service]" => {
                // older spelling of the start limit, applied to [Unit] below
                let mut limits = ParsedSection::new();
                for key in ["STARTLIMITINTERVAL", "STARTLIMITINTERVALSEC", "STARTLIMITBURST"] {
                    if let Some(v) = section.remove(key) {
                        limits.insert(key.to_owned(), v);
                    }
                }
                legacy_limits = Some(limits);
                service_config = Some(parse_service_section(&mut section)?);
            }
            "[Unit]" => {
                unit_config = Some(parse_unit_section(&mut section)?);
            }
            "[Install]" => {
                install_config = Some(parse_install_section(&mut section)?);
            }
            _ => {
                warn_unknown_section(&name, path);
                continue;
            }
        }
        warn_unused(&section, &name, path);
    }

    let mut unit_config: ParsedUnitSection = unit_config.unwrap_or_default();
    if let Some(mut limits) = legacy_limits {
        apply_start_limit(&mut limits, &mut unit_config.actions)?;
    }
    let unit_config = Some(unit_config);

    let service_config = if let Some(service_config) = service_config {
        service_config
    } else {
        return Err(ParsingErrorReason::SectionNotFound("Service".to_owned()));
    };

    Ok(ParsedServiceConfig {
        common: ParsedCommonConfig {
            name: path.file_name().unwrap().to_str().unwrap().to_owned(),
            unit: unit_config.unwrap_or_else(Default::default),
            install: install_config.unwrap_or_else(Default::default),
        },
        srvc: service_config,
    })
}

/// Parse a systemd time span (systemd.time(7)): a bare number is seconds, otherwise a
/// sequence of number+unit pairs with optional whitespace, e.g. `90`, `1min 30s`,
/// `1min30s`, `500ms`, `2h`. `infinity` means no timeout.
pub fn parse_timespan(descr: &str) -> Result<Timeout, ParsingErrorReason> {
    let descr = descr.trim();
    if descr.eq_ignore_ascii_case("infinity") {
        return Ok(Timeout::Infinity);
    }
    let bad = || ParsingErrorReason::Generic(format!("Invalid time span: {}", descr));
    if let Ok(secs) = descr.parse::<f64>() {
        return Ok(Timeout::Duration(std::time::Duration::from_secs_f64(secs)));
    }

    let mut total = std::time::Duration::ZERO;
    let mut rest = descr;
    while !rest.is_empty() {
        rest = rest.trim_start();
        let num_len = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_len == 0 {
            return Err(bad());
        }
        let num: f64 = rest[..num_len].parse().map_err(|_| bad())?;
        rest = rest[num_len..].trim_start();
        let unit_len = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = &rest[..unit_len];
        rest = &rest[unit_len..];
        let factor = match unit {
            "" | "s" | "sec" | "second" | "seconds" => 1.0,
            "us" | "usec" | "µs" => 1e-6,
            "ms" | "msec" => 1e-3,
            "m" | "min" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86400.0,
            "w" | "week" | "weeks" => 604800.0,
            "M" | "month" | "months" => 2629800.0,
            "y" | "year" | "years" => 31557600.0,
            _ => return Err(bad()),
        };
        total += std::time::Duration::from_secs_f64(num * factor);
    }
    Ok(Timeout::Duration(total))
}

fn parse_cmdlines(raw_lines: &Vec<(u32, String)>) -> Result<Vec<Commandline>, ParsingErrorReason> {
    let mut cmdlines = Vec::new();
    for (_line, cmdline) in raw_lines {
        cmdlines.push(parse_cmdline(cmdline)?);
    }
    Ok(cmdlines)
}

fn parse_cmdline(raw_line: &str) -> Result<Commandline, ParsingErrorReason> {
    let mut split = shlex::split(raw_line).ok_or(ParsingErrorReason::Generic(format!(
        "Could not parse cmdline: {}",
        raw_line
    )))?;
    let mut cmd = split.remove(0);

    let mut prefixes = Vec::new();
    loop {
        let prefix = if cmd.starts_with("!!") {
            CommandlinePrefix::DoubleExclamation
        } else {
            match cmd.chars().next() {
                Some('-') => CommandlinePrefix::Minus,
                Some('+') => CommandlinePrefix::Plus,
                Some('@') => CommandlinePrefix::AtSign,
                Some(':') => CommandlinePrefix::Colon,
                Some('!') => CommandlinePrefix::Exclamation,
                _ => break,
            }
        };
        let len = if prefix == CommandlinePrefix::DoubleExclamation { 2 } else { 1 };
        cmd = cmd[len..].to_owned();
        prefixes.push(prefix);
    }
    if cmd.is_empty() {
        if split.is_empty() {
            return Err(ParsingErrorReason::Generic(format!(
                "Empty command line: {}",
                raw_line
            )));
        }
        // "- /usr/bin/foo": prefixes as a separate word
        cmd = split.remove(0);
    }
    // '@': the second word is argv[0]
    let argv0 = if prefixes.contains(&CommandlinePrefix::AtSign) && !split.is_empty() {
        Some(split.remove(0))
    } else {
        None
    };
    Ok(Commandline {
        cmd,
        argv0,
        prefixes,
        args: split,
    })
}

fn parse_service_section(
    section: &mut ParsedSection,
) -> Result<ParsedServiceSection, ParsingErrorReason> {
    let exec = section.remove("EXECSTART");
    let stop = section.remove("EXECSTOP");
    let stoppost = section.remove("EXECSTOPPOST");
    let startpre = section.remove("EXECSTARTPRE");
    let startpost = section.remove("EXECSTARTPOST");
    let starttimeout = last_value(section.remove("TIMEOUTSTARTSEC"));
    let stoptimeout = last_value(section.remove("TIMEOUTSTOPSEC"));
    let generaltimeout = last_value(section.remove("TIMEOUTSEC"));

    let pid_file = last_value(section.remove("PIDFILE")).map(PathBuf::from);
    let restart = last_value(section.remove("RESTART"));
    let restart_sec = last_value(section.remove("RESTARTSEC"));
    let sockets = section.remove("SOCKETS");
    let notify_access = last_value(section.remove("NOTIFYACCESS"));
    let srcv_type = last_value(section.remove("TYPE"));
    let accept = last_value(section.remove("ACCEPT"));
    let dbus_name = last_value(section.remove("BUSNAME"));

    let exec_config = super::parse_exec_section(section)?;

    let starttimeout = starttimeout.map(|t| parse_timespan(&t)).transpose()?;
    let stoptimeout = stoptimeout.map(|t| parse_timespan(&t)).transpose()?;
    let generaltimeout = generaltimeout.map(|t| parse_timespan(&t)).transpose()?;

    let exec = match exec {
        Some(mut vec) => {
            if vec.len() == 1 {
                parse_cmdline(&vec.remove(0).1)?
            } else {
                return Err(ParsingErrorReason::SettingTooManyValues(
                    "ExecStart".to_owned(),
                    super::map_tupels_to_second(vec),
                ));
            }
        }
        None => return Err(ParsingErrorReason::MissingSetting("ExecStart".to_owned())),
    };

    let srcv_type = match srcv_type.as_deref() {
        // exec differs from simple only in when the start counts as done; idle only
        // delays the start until other jobs finished. Both are close enough to simple.
        None | Some("simple") | Some("exec") | Some("idle") => ServiceType::Simple,
        Some("notify") | Some("notify-reload") => ServiceType::Notify,
        Some("oneshot") => ServiceType::OneShot,
        Some("forking") => ServiceType::Forking,
        Some("dbus") => {
            if cfg!(feature = "dbus_support") {
                ServiceType::Dbus
            } else {
                return Err(ParsingErrorReason::UnsupportedSetting(
                    "Type=dbus".to_owned(),
                ));
            }
        }
        Some(name) => {
            return Err(ParsingErrorReason::UnknownSetting(
                "Type".to_owned(),
                name.to_owned(),
            ))
        }
    };

    let notifyaccess = match notify_access.as_deref() {
        Some("all") => NotifyKind::All,
        None | Some("main") => NotifyKind::Main,
        Some("exec") => NotifyKind::Exec,
        Some("none") => NotifyKind::None,
        Some(name) => {
            return Err(ParsingErrorReason::UnknownSetting(
                "NotifyAccess".to_owned(),
                name.to_owned(),
            ))
        }
    };

    let parse_all = |v: Option<Vec<(u32, String)>>| match v {
        Some(vec) => parse_cmdlines(&vec),
        None => Ok(Vec::new()),
    };
    let stop = parse_all(stop)?;
    let stoppost = parse_all(stoppost)?;
    let startpre = parse_all(startpre)?;
    let startpost = parse_all(startpost)?;

    let restart = match restart.as_deref() {
        None | Some("no") => ServiceRestart::No,
        Some("always") => ServiceRestart::Always,
        Some("on-success") => ServiceRestart::OnSuccess,
        Some("on-failure") => ServiceRestart::OnFailure,
        Some("on-abnormal") => ServiceRestart::OnAbnormal,
        Some("on-abort") => ServiceRestart::OnAbort,
        Some("on-watchdog") => ServiceRestart::OnWatchdog,
        Some(name) => {
            return Err(ParsingErrorReason::UnknownSetting(
                "Restart".to_owned(),
                name.to_owned(),
            ))
        }
    };
    let accept = accept.map(|a| string_to_bool(&a)).unwrap_or(false);
    // systemd's default is 100ms
    let restart_sec = match restart_sec.map(|t| parse_timespan(&t)).transpose()? {
        None => std::time::Duration::from_millis(100),
        Some(Timeout::Duration(d)) => d,
        Some(Timeout::Infinity) => {
            return Err(ParsingErrorReason::UnknownSetting(
                "RestartSec".to_owned(),
                "infinity".to_owned(),
            ))
        }
    };

    if let ServiceType::Dbus = srcv_type {
        if dbus_name.is_none() {
            return Err(ParsingErrorReason::MissingSetting("BusName".to_owned()));
        }
    }

    Ok(ParsedServiceSection {
        srcv_type,
        notifyaccess,
        pid_file,
        restart,
        restart_sec,
        accept,
        dbus_name,
        exec,
        stop,
        stoppost,
        startpre,
        startpost,
        starttimeout,
        stoptimeout,
        generaltimeout,
        sockets: split_list(sockets.unwrap_or_default()),
        exec_section: exec_config,
    })
}
