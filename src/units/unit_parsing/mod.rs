mod service_unit;
mod socket_unit;
mod target_unit;
mod unit_parser;

pub use service_unit::*;
pub use socket_unit::*;
pub use target_unit::*;
pub use unit_parser::*;

use std::path::PathBuf;

pub struct ParsedCommonConfig {
    pub unit: ParsedUnitSection,
    pub install: ParsedInstallSection,
    pub name: String,
}
pub struct ParsedServiceConfig {
    pub common: ParsedCommonConfig,
    pub srvc: ParsedServiceSection,
}
pub struct ParsedSocketConfig {
    pub common: ParsedCommonConfig,
    pub sock: ParsedSocketSection,
}
pub struct ParsedTargetConfig {
    pub common: ParsedCommonConfig,
}

#[derive(Default)]
pub struct ParsedUnitSection {
    pub description: String,
    pub actions: UnitActions,
    pub conditions: Vec<crate::units::conditions::Condition>,

    pub wants: Vec<String>,
    pub requires: Vec<String>,
    pub before: Vec<String>,
    pub after: Vec<String>,
}
/// What to do with the container when a unit fails or finishes: systemd's
/// FailureAction=/SuccessAction=. In a container, poweroff/reboot/halt mean exit too.
#[derive(Clone, Copy, Eq, PartialEq, Debug)]
pub enum UnitAction {
    None,
    /// Stop all units, then exit.
    Exit,
    /// Exit right away.
    ExitForce,
}

/// FailureAction= & co and the start limit, from [Unit].
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct UnitActions {
    /// None means "not set": the manager's default (config `failure.action`) applies.
    pub failure_action: Option<UnitAction>,
    pub success_action: UnitAction,
    pub failure_exit_status: Option<u8>,
    pub success_exit_status: Option<u8>,
    /// StartLimitIntervalSec=; zero disables the limit.
    pub start_limit_interval: std::time::Duration,
    pub start_limit_burst: u32,
}

impl Default for UnitActions {
    fn default() -> Self {
        UnitActions {
            failure_action: None,
            success_action: UnitAction::None,
            failure_exit_status: None,
            success_exit_status: None,
            // systemd's DefaultStartLimitIntervalSec= / DefaultStartLimitBurst=
            start_limit_interval: std::time::Duration::from_secs(10),
            start_limit_burst: 5,
        }
    }
}

#[derive(Clone)]
pub struct ParsedSingleSocketConfig {
    pub kind: crate::sockets::SocketKind,
    pub specialized: crate::sockets::SpecializedSocketConfig,
}

impl std::fmt::Debug for ParsedSingleSocketConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> Result<(), std::fmt::Error> {
        write!(
            f,
            "SocketConfig {{ kind: {:?}, specialized: {:?} }}",
            self.kind, self.specialized
        )?;
        Ok(())
    }
}

pub struct ParsedSocketSection {
    pub sockets: Vec<ParsedSingleSocketConfig>,
    pub filedesc_name: Option<String>,
    pub services: Vec<String>,

    pub exec_section: ParsedExecSection,
}
pub struct ParsedServiceSection {
    pub pid_file: Option<PathBuf>,
    pub restart: ServiceRestart,
    pub restart_sec: std::time::Duration,
    pub accept: bool,
    pub notifyaccess: NotifyKind,
    pub exec: Commandline,
    pub stop: Vec<Commandline>,
    pub stoppost: Vec<Commandline>,
    pub startpre: Vec<Commandline>,
    pub startpost: Vec<Commandline>,
    pub srcv_type: ServiceType,
    pub starttimeout: Option<Timeout>,
    pub stoptimeout: Option<Timeout>,
    pub generaltimeout: Option<Timeout>,

    pub dbus_name: Option<String>,

    pub sockets: Vec<String>,

    pub exec_section: ParsedExecSection,
}

#[derive(Default)]
pub struct ParsedInstallSection {
    pub wanted_by: Vec<String>,
    pub required_by: Vec<String>,
}
pub struct ParsedExecSection {
    pub user: Option<String>,
    pub group: Option<String>,
    pub stdout_path: Option<StdIoOption>,
    pub stderr_path: Option<StdIoOption>,
    /// SyslogLevel=: level of output lines without a `<N>` prefix (default info).
    pub syslog_level: u8,
    /// SyslogLevelPrefix=: whether `<N>` prefixes are parsed (default yes).
    pub syslog_level_prefix: bool,
    pub supplementary_groups: Vec<String>,
    pub environment: Option<EnvVars>,
    pub environment_files: Vec<EnvironmentFile>,
    /// PassEnvironment=: variables taken from the manager's environment even when passing
    /// it all is switched off.
    pub pass_environment: Vec<String>,
    /// UnsetEnvironment=: names, or exact NAME=VALUE assignments, removed at the end.
    pub unset_environment: Vec<String>,
    pub working_directory: Option<WorkingDirectory>,
    pub directories: ExecDirectories,
}

/// `EnvironmentFile=`: read when the service starts. With a `-` prefix a missing file is
/// not an error.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct EnvironmentFile {
    pub path: PathBuf,
    pub optional: bool,
}

/// `WorkingDirectory=`. `~` means the home directory of `User=`.
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum WorkingDirectory {
    Path { path: PathBuf, optional: bool },
    Home,
}

/// `RuntimeDirectory=` and friends: directories created (and owned by `User=`/`Group=`)
/// before the service starts, under /run, /var/lib, /var/cache, /var/log and /etc.
#[derive(Clone, Eq, PartialEq, Debug, Default)]
pub struct ExecDirectories {
    pub runtime: Vec<String>,
    pub state: Vec<String>,
    pub cache: Vec<String>,
    pub logs: Vec<String>,
    pub configuration: Vec<String>,
    pub runtime_mode: Option<u32>,
    pub state_mode: Option<u32>,
    pub cache_mode: Option<u32>,
    pub logs_mode: Option<u32>,
    pub configuration_mode: Option<u32>,
    /// `RuntimeDirectoryPreserve=yes`: keep the runtime directories after the service stops.
    pub preserve_runtime: bool,
}

#[derive(Clone, Copy, Eq, PartialEq, Hash, Debug)]
pub enum ServiceType {
    Simple,
    /// ExecStart= forks a daemon and exits; the daemon (from PIDFile= or found) is the
    /// main process.
    Forking,
    Notify,
    Dbus,
    OneShot,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum NotifyKind {
    Main,
    Exec,
    All,
    None,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum ServiceRestart {
    No,
    Always,
    OnSuccess,
    OnFailure,
    OnAbnormal,
    OnAbort,
    OnWatchdog,
}

impl ServiceRestart {
    /// Whether a service that exited this way should be restarted, following the table in
    /// systemd.service(5). Timeouts and the watchdog are not tracked yet, so on-watchdog
    /// never restarts and on-abnormal only reacts to signals.
    pub fn should_restart(&self, termination: &crate::signal_handler::ChildTermination) -> bool {
        use crate::signal_handler::ChildTermination;
        use nix::sys::signal::Signal;
        let clean_signal = |sig: &Signal| {
            matches!(
                sig,
                Signal::SIGHUP | Signal::SIGINT | Signal::SIGTERM | Signal::SIGPIPE
            )
        };
        let (clean, unclean_signal) = match termination {
            ChildTermination::Exit(code) => (*code == 0, false),
            ChildTermination::Signal(sig) => (clean_signal(sig), !clean_signal(sig)),
        };
        match self {
            ServiceRestart::No | ServiceRestart::OnWatchdog => false,
            ServiceRestart::Always => true,
            ServiceRestart::OnSuccess => clean,
            ServiceRestart::OnFailure => !clean,
            ServiceRestart::OnAbnormal | ServiceRestart::OnAbort => unclean_signal,
        }
    }
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum Timeout {
    Duration(std::time::Duration),
    Infinity,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum StdIoOption {
    File(PathBuf),
    AppendFile(PathBuf),
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub enum CommandlinePrefix {
    AtSign,
    Minus,
    Colon,
    Plus,
    Exclamation,
    DoubleExclamation,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct Commandline {
    pub cmd: String,
    /// argv[0] given with the `@` prefix; otherwise argv[0] is the full program path.
    pub argv0: Option<String>,
    pub args: Vec<String>,
    pub prefixes: Vec<CommandlinePrefix>,
}

#[derive(Clone, Eq, PartialEq, Debug)]
pub struct EnvVars {
    pub vars: Vec<(String, String)>,
}

impl ToString for Commandline {
    fn to_string(&self) -> String {
        format!("{:?}", self)
    }
}

#[derive(Debug)]
pub struct ParsingError {
    inner: ParsingErrorReason,
    path: std::path::PathBuf,
}

impl ParsingError {
    pub fn new(reason: ParsingErrorReason, path: std::path::PathBuf) -> ParsingError {
        ParsingError {
            inner: reason,
            path,
        }
    }
}

#[derive(Debug)]
pub enum ParsingErrorReason {
    UnknownSetting(String, String),
    UnusedSetting(String),
    UnsupportedSetting(String),
    MissingSetting(String),
    SettingTooManyValues(String, Vec<String>),
    SectionTooOften(String),
    SectionNotFound(String),
    UnknownSection(String),
    UnknownSocketAddr(String),
    FileError(Box<dyn std::error::Error>),
    Generic(String),
}

impl std::fmt::Display for ParsingError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match &self.inner {
            ParsingErrorReason::UnknownSetting(name, value) => {
                write!(
                    f,
                    "In file {:?}: setting {} was set to unrecognized value: {}",
                    self.path, name, value
                )?;
            }
            ParsingErrorReason::UnusedSetting(name) => {
                write!(
                    f,
                    "In file {:?}: unused setting {} occured",
                    self.path, name
                )?;
            }
            ParsingErrorReason::MissingSetting(name) => {
                write!(
                    f,
                    "In file {:?}: required setting {} missing",
                    self.path, name
                )?;
            }
            ParsingErrorReason::SectionNotFound(name) => {
                write!(
                    f,
                    "In file {:?}: Section {} wasn't found but is required",
                    self.path, name
                )?;
            }
            ParsingErrorReason::UnknownSection(name) => {
                write!(f, "In file {:?}: Section {} is unknown", self.path, name)?;
            }
            ParsingErrorReason::SectionTooOften(name) => {
                write!(
                    f,
                    "In file {:?}: section {} occured multiple times",
                    self.path, name
                )?;
            }
            ParsingErrorReason::UnknownSocketAddr(addr) => {
                write!(
                    f,
                    "In file {:?}: Can not open sockets of addr: {}",
                    self.path, addr
                )?;
            }
            ParsingErrorReason::UnsupportedSetting(addr) => {
                write!(
                    f,
                    "In file {:?}: Setting not supported by this build (maybe need to enable feature flag?): {}",
                    self.path, addr
                )?;
            }
            ParsingErrorReason::SettingTooManyValues(name, values) => {
                write!(
                    f,
                    "In file {:?}: setting {} occured with too many values: {:?}",
                    self.path, name, values
                )?;
            }
            ParsingErrorReason::FileError(e) => {
                write!(f, "While parsing file {:?}: {}", self.path, e)?;
            }
            ParsingErrorReason::Generic(e) => {
                write!(f, "While parsing file {:?}: {}", self.path, e)?;
            }
        }

        Ok(())
    }
}

// This is important for other errors to wrap this one.
impl std::error::Error for ParsingError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        // Generic error, underlying cause isn't tracked.
        if let ParsingErrorReason::FileError(err) = &self.inner {
            Some(err.as_ref())
        } else {
            None
        }
    }
}

impl std::convert::From<Box<std::io::Error>> for ParsingErrorReason {
    fn from(err: Box<std::io::Error>) -> Self {
        ParsingErrorReason::FileError(err)
    }
}
