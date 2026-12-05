//! How the manager ends, run as a normal process against small unit sets: start limits,
//! FailureAction=/SuccessAction=, exit statuses, and exiting when nothing is left.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

struct Scenario {
    dir: PathBuf,
}

impl Scenario {
    /// `units`: (file name, content). The target `test.target` wants every service listed.
    fn new(tag: &str, units: &[(&str, &str)]) -> Self {
        let dir = std::env::temp_dir().join(format!("systemd-lite-it-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("units")).unwrap();
        let wants: Vec<&str> = units.iter().map(|(n, _)| *n).collect();
        std::fs::write(
            dir.join("units/test.target"),
            format!("[Unit]\nWants={}\n", wants.join(" ")),
        )
        .unwrap();
        for (name, content) in units {
            std::fs::write(dir.join("units").join(name), content).unwrap();
        }
        Scenario { dir }
    }

    fn start(&self, extra_env: &[(&str, &str)]) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_systemd-lite"));
        cmd.current_dir(&self.dir)
            .env("SYSTEMD_LITE_UNIT_DIRS", self.dir.join("units"))
            .env("SYSTEMD_LITE_TARGET_UNIT", "test.target")
            .env("SYSTEMD_LITE_NOTIFICATIONS_DIR", self.dir.join("notify"))
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(self.dir.join("log")).unwrap())
            .stderr(Stdio::null());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.spawn().unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Exit status, or None if still running after `limit`.
fn wait(child: &mut Child, limit: Duration) -> Option<i32> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

fn stop(child: &mut Child) -> Option<i32> {
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(child.id() as i32),
        nix::sys::signal::Signal::SIGTERM,
    );
    wait(child, Duration::from_secs(10))
}

fn sh(script: &str) -> String {
    format!("/bin/sh -c '{}'", script)
}

#[test]
fn oneshot_job_with_success_action_sets_exit_status() {
    let s = Scenario::new(
        "job",
        &[(
            "job.service",
            &format!(
                "[Unit]\nSuccessAction=exit\nSuccessActionExitStatus=7\n\
                 [Service]\nType=oneshot\nExecStart={}\n",
                sh("exit 0")
            ),
        )],
    );
    let mut child = s.start(&[]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(7), "{}", s.log());
}

#[test]
fn crash_loop_hits_start_limit_and_exits_with_the_service_status() {
    let s = Scenario::new(
        "crash",
        &[
            (
                "crash.service",
                &format!(
                    "[Unit]\nStartLimitIntervalSec=30\nStartLimitBurst=3\n\
                     [Service]\nExecStart={}\nRestart=always\nRestartSec=10ms\n",
                    sh("exit 3")
                ),
            ),
            ("keep.service", "[Service]\nExecStart=/bin/sleep 60\n"),
        ],
    );
    let mut child = s.start(&[]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(3), "{}", s.log());
    let log = s.log();
    assert_eq!(log.matches("Restarting crash.service").count(), 3, "{}", log);
    assert!(log.contains("not restarting it again"), "{}", log);
}

#[test]
fn exits_zero_when_nothing_is_left_running() {
    let s = Scenario::new(
        "done",
        &[("once.service", "[Service]\nExecStart=/bin/true\n")],
    );
    let mut child = s.start(&[]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(0), "{}", s.log());
}

#[test]
fn failure_action_exit_status() {
    let s = Scenario::new(
        "status",
        &[
            (
                "bad.service",
                &format!(
                    "[Unit]\nFailureActionExitStatus=42\n\
                     [Service]\nType=oneshot\nExecStart={}\n",
                    sh("exit 1")
                ),
            ),
            ("keep.service", "[Service]\nExecStart=/bin/sleep 60\n"),
        ],
    );
    let mut child = s.start(&[]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(42), "{}", s.log());
}

#[test]
fn failure_action_none_keeps_running() {
    let s = Scenario::new(
        "none",
        &[
            ("bad.service", &format!("[Service]\nExecStart={}\n", sh("exit 1"))),
            ("keep.service", "[Service]\nExecStart=/bin/sleep 60\n"),
        ],
    );
    let mut child = s.start(&[("SYSTEMD_LITE_FAILURE_ACTION", "none")]);
    assert_eq!(wait(&mut child, Duration::from_secs(2)), None, "{}", s.log());
    assert_eq!(stop(&mut child), Some(0), "{}", s.log());
}

/// Send SIGRTMIN+offset, counted like systemd and kill(1) do (glibc's SIGRTMIN, 34).
fn send(child: &Child, rt_offset: i32) {
    let rc = unsafe { libc::kill(child.id() as i32, 34 + rt_offset) };
    assert_eq!(rc, 0);
}

/// Whether a process with exactly this command line runs (anchored, so it can't match a
/// shell or test runner that merely mentions it).
fn running(cmdline: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", &format!("^{}$", cmdline)])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// systemd images use STOPSIGNAL SIGRTMIN+3 (halt): stop all units, then exit.
#[test]
fn sigrtmin_plus_3_stops_units_and_exits() {
    let s = Scenario::new("rt3", &[("keep.service", "[Service]\nExecStart=/bin/sleep 6103\n")]);
    let mut child = s.start(&[]);
    std::thread::sleep(Duration::from_millis(500));
    assert!(running("/bin/sleep 6103"), "{}", s.log());
    send(&child, 3);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(0), "{}", s.log());
    assert!(!running("/bin/sleep 6103"), "service still running after shutdown");
}

/// SIGRTMIN+13 (halt immediately): exit without stopping units.
#[test]
fn sigrtmin_plus_13_exits_immediately() {
    let s = Scenario::new("rt13", &[("keep.service", "[Service]\nExecStart=/bin/sleep 6113\n")]);
    let mut child = s.start(&[]);
    std::thread::sleep(Duration::from_millis(500));
    send(&child, 13);
    assert_eq!(wait(&mut child, Duration::from_secs(5)), Some(0), "{}", s.log());
    assert!(s.log().contains("exiting immediately"), "{}", s.log());
    // not PID 1, so nothing killed the service; clean up after ourselves
    let _ = Command::new("pkill").args(["-f", "^/bin/sleep 6113$"]).status();
}

/// A unit skipped by a condition isn't started, and doesn't hold up what requires it.
#[test]
fn condition_skips_unit_without_blocking_dependents() {
    let s = Scenario::new(
        "cond",
        &[
            (
                "dep.service",
                "[Unit]\nConditionPathExists=/no/such/path\n[Service]\nExecStart=/bin/sleep 6201\n",
            ),
            (
                "app.service",
                "[Unit]\nRequires=dep.service\nAfter=dep.service\n[Service]\nExecStart=/bin/sleep 6202\n",
            ),
        ],
    );
    let mut child = s.start(&[]);
    std::thread::sleep(Duration::from_millis(700));
    let log = s.log();
    assert!(log.contains("Skipping dep.service: ConditionPathExists=/no/such/path not met"), "{}", log);
    assert!(running("/bin/sleep 6202"), "app.service did not start\n{}", log);
    assert!(!running("/bin/sleep 6201"), "dep.service ran despite its condition");
    assert_eq!(stop(&mut child), Some(0), "{}", s.log());
}

/// A failed assertion is a failure: by default it ends the container.
#[test]
fn failed_assertion_fails_the_unit() {
    let s = Scenario::new(
        "assert",
        &[
            (
                "bad.service",
                "[Unit]\nAssertPathExists=/no/such/path\n[Service]\nExecStart=/bin/sleep 6211\n",
            ),
            ("keep.service", "[Service]\nExecStart=/bin/sleep 6212\n"),
        ],
    );
    let mut child = s.start(&[]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(1), "{}", s.log());
    assert!(!running("/bin/sleep 6211"));
}

fn scenario_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("systemd-lite-it-{}-{}", tag, std::process::id()))
}

/// A oneshot that writes "$FOO|$BAR|$SYSTEMD_LITE_TARGET_UNIT" into `out`.
fn env_dumper(out: &PathBuf, extra: &str) -> String {
    format!(
        "[Service]\nType=oneshot\n{}\nExecStart=/bin/sh -c 'echo \"$FOO|$BAR|$SYSTEMD_LITE_TARGET_UNIT\" > {}'\n",
        extra,
        out.display()
    )
}

/// Containers get their configuration through PID 1's environment (Kubernetes env:,
/// docker run -e), so services inherit it, unlike under systemd. Unit settings win.
#[test]
fn services_inherit_the_container_environment() {
    let dir = scenario_dir("env");
    let s = Scenario::new(
        "env",
        &[
            ("plain.service", &env_dumper(&dir.join("plain"), "")),
            (
                "unit.service",
                &env_dumper(&dir.join("unit"), "Environment=BAR=from-unit\nUnsetEnvironment=FOO"),
            ),
        ],
    );
    let mut child = s.start(&[("FOO", "from-container"), ("BAR", "from-container")]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(0), "{}", s.log());
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    // systemd-lite's own settings are not passed on
    assert_eq!(read("plain").trim(), "from-container|from-container|");
    assert_eq!(read("unit").trim(), "|from-unit|");
}

/// With pass.environment off it's systemd's behaviour: only PassEnvironment= names.
#[test]
fn pass_environment_off_is_like_systemd() {
    let dir = scenario_dir("noenv");
    let s = Scenario::new(
        "noenv",
        &[
            ("plain.service", &env_dumper(&dir.join("plain"), "")),
            ("pass.service", &env_dumper(&dir.join("pass"), "PassEnvironment=FOO")),
        ],
    );
    let mut child = s.start(&[
        ("FOO", "from-container"),
        ("BAR", "from-container"),
        ("SYSTEMD_LITE_PASS_ENVIRONMENT", "false"),
    ]);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(0), "{}", s.log());
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
    assert_eq!(read("plain").trim(), "||");
    assert_eq!(read("pass").trim(), "from-container||");
}
