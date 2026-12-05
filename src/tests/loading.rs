//! Unit file syntax and unit lookup/loading along systemd's rules.

use crate::signal_handler::ChildTermination;
use crate::units::*;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A fresh, empty directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "systemd-lite-test-{}-{}-{:?}",
            tag,
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        TempDir(p)
    }
    fn dir(&self, sub: &str) -> PathBuf {
        let p = self.0.join(sub);
        std::fs::create_dir_all(&p).unwrap();
        p
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write(dir: &Path, name: &str, content: &str) {
    std::fs::write(dir.join(name), content).unwrap();
}

fn symlink(target: impl AsRef<Path>, link: impl AsRef<Path>) {
    let link = link.as_ref();
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, link).unwrap();
}

fn values(file: &ParsedFile, section: &str, key: &str) -> Vec<String> {
    file[section]
        .get(key)
        .map(|v| v.iter().map(|(_, s)| s.clone()).collect())
        .unwrap_or_default()
}

const SIMPLE_SERVICE: &str = "[Service]\nExecStart=/bin/true\n";

#[test]
fn syntax_comments_continuations_and_resets() {
    let file = parse_file(
        "# leading comment
Junk=outside any section
[Unit]
Description=first
; semicolon comment
Wants=a.service \\
# a comment inside a continuation is skipped
  b.service
After=x.service
After=
After=y.service
[Service]
ExecStart=/bin/echo a,b
[Unit]
Before=z.service
",
    )
    .unwrap();

    assert_eq!(values(&file, "[Unit]", "DESCRIPTION"), vec!["first"]);
    assert_eq!(values(&file, "[Unit]", "WANTS"), vec!["a.service  b.service"]);
    // empty assignment resets the list
    assert_eq!(values(&file, "[Unit]", "AFTER"), vec!["y.service"]);
    // repeated section is merged
    assert_eq!(values(&file, "[Unit]", "BEFORE"), vec!["z.service"]);
    // values are not split on commas
    assert_eq!(values(&file, "[Service]", "EXECSTART"), vec!["/bin/echo a,b"]);
    assert_eq!(file.len(), 2);

    let wants = split_list(file["[Unit]"]["WANTS"].clone());
    assert_eq!(wants, vec!["a.service", "b.service"]);
}

#[test]
fn unknown_settings_and_sections_do_not_fail() {
    let tmp = TempDir::new("lenient");
    let dir = tmp.dir("units");
    write(
        &dir,
        "foo.service",
        "[Unit]
Documentation=man:foo(8)
ConditionPathExists=/nonexistent
[Service]
Type=exec
Restart=on-failure
TimeoutStopSec=1min 30s
ExecStart=-@/bin/sleep sleep-argv0 10
ProtectSystem=strict
StandardOutput=journal
Environment=A=1 \"B=two words\"
Environment=A=override C=x=y
[X-Vendor]
Anything=goes
[Install]
WantedBy=multi-user.target
",
    );
    let unit = parse_unit_file(&dir.join("foo.service"), "foo.service").unwrap();
    let Specific::Service(srvc) = &unit.specific else {
        panic!("not a service");
    };
    assert_eq!(srvc.conf.srcv_type, ServiceType::Simple);
    assert_eq!(srvc.conf.restart, ServiceRestart::OnFailure);
    assert_eq!(
        srvc.conf.stoptimeout,
        Some(Timeout::Duration(Duration::from_secs(90)))
    );
    // '@': the second word is argv[0], not an argument
    assert_eq!(srvc.conf.exec.cmd, "/bin/sleep");
    assert_eq!(srvc.conf.exec.argv0.as_deref(), Some("sleep-argv0"));
    assert_eq!(srvc.conf.exec.args, vec!["10"]);
    assert!(srvc.conf.exec.prefixes.contains(&CommandlinePrefix::Minus));
    assert_eq!(srvc.conf.exec_config.stdout_path, None);
    let env = srvc.conf.exec_config.environment.as_ref().unwrap();
    assert_eq!(
        env.vars,
        vec![
            ("B".to_owned(), "two words".to_owned()),
            ("A".to_owned(), "override".to_owned()),
            ("C".to_owned(), "x=y".to_owned()),
        ]
    );
}

#[test]
fn timespans() {
    let d = |s: &str| match parse_timespan(s).unwrap() {
        Timeout::Duration(d) => d,
        Timeout::Infinity => panic!("infinity"),
    };
    assert_eq!(d("90"), Duration::from_secs(90));
    assert_eq!(d("1min 30s"), Duration::from_secs(90));
    assert_eq!(d("1min30s"), Duration::from_secs(90));
    assert_eq!(d("500ms"), Duration::from_millis(500));
    assert_eq!(d("2h"), Duration::from_secs(7200));
    assert_eq!(d("1.5s"), Duration::from_millis(1500));
    assert_eq!(parse_timespan("infinity").unwrap(), Timeout::Infinity);
    assert!(parse_timespan("5 parsecs").is_err());
}

#[test]
fn restart_policies() {
    use nix::sys::signal::Signal;
    let ok = ChildTermination::Exit(0);
    let fail = ChildTermination::Exit(1);
    let term = ChildTermination::Signal(Signal::SIGTERM);
    let segv = ChildTermination::Signal(Signal::SIGSEGV);

    let r = |p: ServiceRestart| {
        [&ok, &fail, &term, &segv]
            .iter()
            .map(|t| p.should_restart(t))
            .collect::<Vec<_>>()
    };
    assert_eq!(r(ServiceRestart::No), [false, false, false, false]);
    assert_eq!(r(ServiceRestart::Always), [true, true, true, true]);
    assert_eq!(r(ServiceRestart::OnSuccess), [true, false, true, false]);
    assert_eq!(r(ServiceRestart::OnFailure), [false, true, false, true]);
    assert_eq!(r(ServiceRestart::OnAbnormal), [false, false, false, true]);
    assert_eq!(r(ServiceRestart::OnAbort), [false, false, false, true]);
}

#[test]
fn search_path_precedence_masks_and_aliases() {
    let tmp = TempDir::new("lookup");
    let etc = tmp.dir("etc");
    let usr = tmp.dir("usr");
    write(&usr, "a.service", SIMPLE_SERVICE);
    write(&etc, "a.service", SIMPLE_SERVICE);
    write(&usr, "b.service", SIMPLE_SERVICE);
    symlink("/dev/null", etc.join("b.service"));
    write(&usr, "c.service", SIMPLE_SERVICE);
    write(&etc, "c.service", "");
    write(&usr, "multi-user.target", "[Unit]\n");
    symlink(usr.join("multi-user.target"), etc.join("default.target"));

    let search = UnitSearchPath::new(&[etc.clone(), tmp.0.join("missing"), usr.clone()]);
    assert_eq!(
        search.lookup("a.service"),
        Lookup::Found {
            path: std::fs::canonicalize(etc.join("a.service")).unwrap(),
            name: "a.service".into()
        }
    );
    assert_eq!(search.lookup("b.service"), Lookup::Masked);
    assert_eq!(search.lookup("c.service"), Lookup::Masked);
    assert_eq!(search.lookup("nope.service"), Lookup::NotFound);
    match search.lookup("default.target") {
        Lookup::Found { name, .. } => assert_eq!(name, "multi-user.target"),
        other => panic!("{:?}", other),
    }
}

#[test]
fn loading_follows_wants_dirs_not_install_sections() {
    let tmp = TempDir::new("load");
    let etc = tmp.dir("etc");
    let usr = tmp.dir("usr");
    write(
        &usr,
        "multi-user.target",
        "[Unit]\nRequires=basic.target\nAfter=basic.target\n",
    );
    write(&usr, "basic.target", "[Unit]\nWants=missing.service local-fs.target\n");
    // the .target suffix is supported, .mount is not and must just be dropped
    write(&usr, "local-fs.target", "[Unit]\nWants=tmp.mount\n");
    let enabled = "[Service]\nExecStart=/bin/true\n[Install]\nWantedBy=multi-user.target\n";
    write(&usr, "enabled.service", enabled);
    write(&usr, "not-enabled.service", enabled);
    write(&usr, "masked.service", enabled);
    write(&usr, "broken.service", "[Service]\nType=no-such-type\nExecStart=/bin/true\n");
    symlink(usr.join("multi-user.target"), etc.join("default.target"));
    symlink(
        usr.join("enabled.service"),
        etc.join("multi-user.target.wants/enabled.service"),
    );
    symlink(
        usr.join("masked.service"),
        etc.join("multi-user.target.wants/masked.service"),
    );
    symlink("/dev/null", etc.join("masked.service"));
    symlink(
        usr.join("broken.service"),
        etc.join("multi-user.target.wants/broken.service"),
    );

    let units = load_all_units(&[etc, usr], "default.target").unwrap();
    let mut names: Vec<_> = units.keys().map(|id| id.name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "basic.target",
            "enabled.service",
            "local-fs.target",
            "multi-user.target"
        ]
    );

    let mu = units
        .values()
        .find(|u| u.id.name == "multi-user.target")
        .unwrap();
    let wants: Vec<_> = mu.common.dependencies.wants.iter().map(|i| i.name.as_str()).collect();
    assert_eq!(wants, vec!["enabled.service"]);
}

#[test]
fn missing_target_is_an_error() {
    let tmp = TempDir::new("notarget");
    let dir = tmp.dir("units");
    assert!(load_all_units(&[dir], "no-such.target").is_err());
}

/// What a Debian image with nginx installed looks like: no systemd package, so no target
/// files, just the service and the link deb-systemd-helper made from its [Install].
#[test]
fn image_without_systemd_uses_builtin_targets() {
    let tmp = TempDir::new("builtin");
    let etc = tmp.dir("etc");
    let lib = tmp.dir("lib");
    write(
        &lib,
        "nginx.service",
        "[Unit]\nAfter=network-online.target remote-fs.target nss-lookup.target\n\
         Wants=network-online.target\n\
         [Service]\nType=forking\nExecStart=/usr/sbin/nginx\n\
         [Install]\nWantedBy=multi-user.target\n",
    );
    write(&lib, "app.service", "[Service]\nExecStart=/usr/bin/app\n");
    symlink(lib.join("app.service"), etc.join("multi-user.target.wants/app.service"));

    let units = load_all_units(&[etc, lib], "default.target").unwrap();
    let mut names: Vec<_> = units.keys().map(|id| id.name.clone()).collect();
    names.sort();
    assert!(names.contains(&"app.service".to_owned()), "{:?}", names);
    assert!(names.contains(&"multi-user.target".to_owned()), "{:?}", names);
    assert!(names.contains(&"basic.target".to_owned()), "{:?}", names);
    assert!(names.contains(&"sysinit.target".to_owned()), "{:?}", names);
    // nobody enabled nginx
    assert!(!names.contains(&"nginx.service".to_owned()), "{:?}", names);
}

#[test]
fn systemd_infrastructure_is_skipped() {
    let tmp = TempDir::new("infra");
    let dir = tmp.dir("units");
    write(
        &dir,
        "sysinit.target",
        "[Unit]\nWants=systemd-journald.service systemd-udevd.service app.service\n",
    );
    write(&dir, "systemd-journald.service", SIMPLE_SERVICE);
    write(&dir, "systemd-udevd.service", SIMPLE_SERVICE);
    write(&dir, "app.service", SIMPLE_SERVICE);

    let units = load_all_units(&[dir], "sysinit.target").unwrap();
    let mut names: Vec<_> = units.keys().map(|id| id.name.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["app.service", "sysinit.target"]);
}
