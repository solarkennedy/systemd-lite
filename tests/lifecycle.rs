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

fn running(pattern: &str) -> bool {
    Command::new("pgrep")
        .args(["-f", pattern])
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
    assert!(running("sleep 6103"), "{}", s.log());
    send(&child, 3);
    assert_eq!(wait(&mut child, Duration::from_secs(10)), Some(0), "{}", s.log());
    assert!(!running("sleep 6103"), "service still running after shutdown");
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
    let _ = Command::new("pkill").args(["-f", "sleep 6113"]).status();
}
