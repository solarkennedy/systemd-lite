//! Config can be loaded either from env vars, toml, or json.
//!
//! Currently configurable:
//! ### Logging
//! 1. Wether or not to log to disk (and the dir to put the logs in)
//! 1. Wether or not to log to stdout
//!
//! ### General config
//! 1. Where to find the units (one or more directories)
//! 1. notification-socket directory (where the unix-domain sockets are placed on which services can notify systemd-lite)
//! 1. Which unit is the target that should be started

use std::{collections::HashMap, fs::File, io::Read, path::PathBuf};
use toml;

#[derive(Debug)]
pub struct LoggingConfig {
    /// `log.level`: error, warn, info (default), debug or trace.
    pub level: log::LevelFilter,
    pub log_to_stdout: bool,
    pub log_to_disk: bool,
    pub log_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// Whether services inherit the manager's environment (`pass.environment`, default
    /// true). systemd doesn't do this, but in a container the environment PID 1 gets from
    /// the runtime (Kubernetes env:, docker run -e) is meant for the services.
    pub pass_environment: bool,
    /// What happens when a unit fails for good and has no FailureAction= of its own
    /// (`failure.action`: "exit", the default, or "none").
    pub default_failure_action: crate::units::UnitAction,
    /// Overall limit for stopping everything on SIGTERM (`shutdown.timeout`, seconds).
    /// Kubernetes sends SIGKILL after terminationGracePeriodSeconds (30 by default).
    pub shutdown_timeout: std::time::Duration,
    pub unit_dirs: Vec<PathBuf>,
    pub target_unit: String,
    pub notification_sockets_dir: PathBuf,
    pub self_path: PathBuf,
}

#[derive(Debug)]
enum SettingValue {
    Str(String),
    Array(Vec<SettingValue>),
    Boolean(bool),
}

fn load_toml(
    config_path: &PathBuf,
    settings: &mut HashMap<String, SettingValue>,
) -> Result<(), String> {
    let mut file =
        File::open(config_path).map_err(|e| format!("Error while opening config file: {}", e))?;
    let mut config = String::new();
    file.read_to_string(&mut config).unwrap();

    let toml_conf =
        toml::from_str(&config).map_err(|e| format!("Error while decoding config toml: {}", e))?;

    if let toml::Value::Table(map) = &toml_conf {
        if let Some(toml::Value::Array(elems)) = map.get("unit_dirs") {
            settings.insert(
                "unit.dirs".to_owned(),
                SettingValue::Array(
                    elems
                        .iter()
                        .map(|e| {
                            if let toml::Value::String(s) = e {
                                SettingValue::Str(s.clone())
                            } else {
                                SettingValue::Str("".to_owned())
                            }
                        })
                        .collect(),
                ),
            );
        }

        if let Some(toml::Value::String(val)) = map.get("logging_dir") {
            settings.insert("logging.dir".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(toml::Value::Boolean(val)) = map.get("log_to_disk") {
            settings.insert("logging.to.disk".to_owned(), SettingValue::Boolean(*val));
        }
        if let Some(toml::Value::Boolean(val)) = map.get("log_to_stdout") {
            settings.insert("logging.to.stdout".to_owned(), SettingValue::Boolean(*val));
        }
        if let Some(toml::Value::Boolean(val)) = map.get("pass_environment") {
            settings.insert("pass.environment".to_owned(), SettingValue::Boolean(*val));
        }
        if let Some(toml::Value::String(val)) = map.get("log_level") {
            settings.insert("log.level".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(toml::Value::String(val)) = map.get("failure_action") {
            settings.insert("failure.action".to_owned(), SettingValue::Str(val.clone()));
        }
        match map.get("shutdown_timeout") {
            Some(toml::Value::Integer(n)) => {
                settings.insert("shutdown.timeout".to_owned(), SettingValue::Str(n.to_string()));
            }
            Some(toml::Value::Float(n)) => {
                settings.insert("shutdown.timeout".to_owned(), SettingValue::Str(n.to_string()));
            }
            _ => {}
        }
        if let Some(toml::Value::String(val)) = map.get("target_unit") {
            settings.insert("target.unit".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(toml::Value::String(val)) = map.get("selfpath") {
            settings.insert("selfpath".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(toml::Value::String(val)) = map.get("notifications_dir") {
            settings.insert(
                "notifications.dir".to_owned(),
                SettingValue::Str(val.clone()),
            );
        }
    }
    Ok(())
}

fn load_json(
    config_path: &PathBuf,
    settings: &mut HashMap<String, SettingValue>,
) -> Result<(), String> {
    let mut file =
        File::open(config_path).map_err(|e| format!("Error while decoding config json: {}", e))?;
    let json_conf = serde_json::from_reader(&mut file)
        .map_err(|e| format!("Error while decoding config json: {}", e))?;

    if let serde_json::Value::Object(map) = &json_conf {
        if let Some(serde_json::Value::Array(elems)) = map.get("unit_dirs") {
            settings.insert(
                "unit.dirs".to_owned(),
                SettingValue::Array(
                    elems
                        .iter()
                        .map(|e| {
                            if let serde_json::Value::String(s) = e {
                                SettingValue::Str(s.clone())
                            } else {
                                SettingValue::Str("".to_owned())
                            }
                        })
                        .collect(),
                ),
            );
        }

        if let Some(serde_json::Value::String(val)) = map.get("logging_dir") {
            settings.insert("logging.dir".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(serde_json::Value::Bool(val)) = map.get("log_to_disk") {
            settings.insert("logging.to.disk".to_owned(), SettingValue::Boolean(*val));
        }
        if let Some(serde_json::Value::Bool(val)) = map.get("log_to_stdout") {
            settings.insert("logging.to.stdout".to_owned(), SettingValue::Boolean(*val));
        }
        if let Some(serde_json::Value::String(val)) = map.get("target_unit") {
            settings.insert("target.unit".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(serde_json::Value::String(val)) = map.get("selfpath") {
            settings.insert("selfpath".to_owned(), SettingValue::Str(val.clone()));
        }
        if let Some(serde_json::Value::String(val)) = map.get("notifications_dir") {
            settings.insert(
                "notifications.dir".to_owned(),
                SettingValue::Str(val.clone()),
            );
        }
    }
    Ok(())
}

pub fn load_config(config_path: &Option<PathBuf>) -> (LoggingConfig, Result<Config, String>) {
    let mut settings: HashMap<String, SettingValue> = HashMap::new();

    let default_config_path_json = PathBuf::from("./config/systemd_lite_config.json");
    let default_config_path_toml = PathBuf::from("./config/systemd_lite_config.toml");

    let config_path_json = if let Some(config_path) = config_path {
        config_path.join("systemd_lite_config.json")
    } else {
        default_config_path_json
    };

    let config_path_toml = if let Some(config_path) = config_path {
        config_path.join("systemd_lite_config.toml")
    } else {
        default_config_path_toml.clone()
    };

    let json_conf = if config_path_json.exists() {
        Some(load_json(&config_path_json, &mut settings))
    } else {
        None
    };

    let toml_conf = if config_path_toml.exists() {
        Some(load_toml(&config_path_toml, &mut settings))
    } else {
        None
    };

    std::env::vars().for_each(|(key, value)| {
        // SYSTEMD_LITE_LOGGING_DIR -> logging.dir
        if let Some(rest) = key.strip_prefix("SYSTEMD_LITE_") {
            let new_key = rest.to_lowercase().replace('_', ".");
            settings.insert(new_key, SettingValue::Str(value));
        }
    });

    let log_dir = settings.get("logging.dir").map(|dir| match dir {
        SettingValue::Str(s) => Some(PathBuf::from(s)),
        _ => None,
    });

    // from a file these are booleans, from the environment strings
    let get_bool = |key: &str| {
        settings.get(key).map(|val| match val {
            SettingValue::Boolean(b) => *b,
            SettingValue::Str(s) => matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
            _ => false,
        })
    };
    let log_to_stdout = get_bool("logging.to.stdout");
    let log_to_disk = get_bool("logging.to.disk");
    let level = match settings.get("log.level") {
        Some(SettingValue::Str(s)) => s.parse::<log::LevelFilter>().unwrap_or(log::LevelFilter::Info),
        _ => log::LevelFilter::Info,
    };

    let notification_sockets_dir = settings.get("notifications.dir").and_then(|dir| match dir {
        SettingValue::Str(s) => Some(PathBuf::from(s)),
        _ => None,
    });
    let target_unit = settings.get("target.unit").and_then(|name| match name {
        SettingValue::Str(s) => Some(s.clone()),
        _ => None,
    });
    let self_path = settings.get("selfpath").and_then(|dir| match dir {
        SettingValue::Str(s) => Some(PathBuf::from(s)),
        _ => None,
    });

    let unit_dirs = settings.get("unit.dirs").map(|dir| match dir {
        SettingValue::Str(s) => vec![PathBuf::from(s)],
        SettingValue::Array(arr) => arr
            .iter()
            .map(|el| match el {
                SettingValue::Str(s) => Some(PathBuf::from(s)),
                _ => None,
            })
            .fold(Vec::new(), |mut acc, el| {
                if let Some(path) = el {
                    if path.exists() {
                        acc.push(path)
                    }
                }
                acc
            }),
        _ => Vec::new(),
    });

    let default_failure_action = match settings.get("failure.action") {
        Some(SettingValue::Str(s)) if s == "none" => crate::units::UnitAction::None,
        _ => crate::units::UnitAction::Exit,
    };
    let shutdown_timeout = match settings.get("shutdown.timeout") {
        Some(SettingValue::Str(s)) => s.parse::<f64>().ok(),
        _ => None,
    }
    .map(std::time::Duration::from_secs_f64)
    .unwrap_or(std::time::Duration::from_secs(25));

    let config = Config {
        pass_environment: get_bool("pass.environment").unwrap_or(true),
        default_failure_action,
        shutdown_timeout,
        unit_dirs: unit_dirs.unwrap_or_else(crate::units::default_unit_dirs),
        target_unit: target_unit.unwrap_or("default.target".to_owned()),

        notification_sockets_dir: notification_sockets_dir
            .unwrap_or_else(|| PathBuf::from("/run/systemd-lite/notify")),

        self_path: self_path.unwrap_or_else(|| {
            std::env::current_exe()
                .expect("Could not get own executable name and it was not configured explicitly")
        }),
    };

    let conf = if let Some(json_conf) = json_conf {
        if toml_conf.is_some() {
            Err(format!("Found both json and toml conf!"))
        } else {
            match json_conf {
                Err(e) => Err(e),
                Ok(_) => Ok(config),
            }
        }
    } else {
        match toml_conf {
            Some(Err(e)) => Err(e),
            Some(Ok(_)) => Ok(config),
            None => {
                if *config_path_toml == default_config_path_toml {
                    Ok(config)
                } else {
                    Err("No config file was loaded".into())
                }
            }
        }
    };

    (
        LoggingConfig {
            level,
            log_dir: log_dir
                .unwrap_or_else(|| Some(PathBuf::from("./logs")))
                .unwrap_or_else(|| PathBuf::from("./logs")),
            log_to_disk: log_to_disk.unwrap_or(false),
            log_to_stdout: log_to_stdout.unwrap_or(true),
        },
        conf,
    )
}
