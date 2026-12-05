//! Environment, variable expansion and command lookup for service processes.

use crate::services::exec_env::*;
use crate::units::{Commandline, CommandlinePrefix};

fn env(pairs: &[(&str, &str)]) -> Env {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn cmd(args: &[&str], prefixes: Vec<CommandlinePrefix>) -> Commandline {
    Commandline {
        cmd: "/bin/true".into(),
        argv0: None,
        args: args.iter().map(|s| s.to_string()).collect(),
        prefixes,
    }
}

#[test]
fn expansion_follows_systemd() {
    let e = env(&[("OPTS", "-a  -b"), ("DIR", "/srv"), ("EMPTY", "")]);
    // $VAR alone is word-split, ${VAR} is substituted in place, unset/empty vanish
    assert_eq!(
        expand_args(&cmd(&["-f", "$OPTS", "--dir=${DIR}/x", "$UNSET", "$EMPTY", "a$$b"], vec![]), &e),
        vec!["-f", "-a", "-b", "--dir=/srv/x", "a$b"]
    );
    // ':' disables expansion
    assert_eq!(
        expand_args(&cmd(&["$OPTS"], vec![CommandlinePrefix::Colon]), &e),
        vec!["$OPTS"]
    );
}

#[test]
fn environment_files() {
    let parsed = parse_environment_file(
        "# comment\n; also comment\n\nA=1\nB=\"two words\"\nC='single'\nexport D=4\nA=override\nE=con\\\ntinued\nnot a var\n",
    );
    assert_eq!(
        parsed,
        env(&[
            ("B", "two words"),
            ("C", "single"),
            ("D", "4"),
            ("A", "override"),
            ("E", "continued"),
        ])
    );
}

#[test]
fn bare_commands_are_found_in_systemd_path() {
    assert_eq!(resolve_command("sh").unwrap().file_name().unwrap(), "sh");
    assert!(resolve_command("/bin/sh").is_ok());
    assert!(resolve_command("no-such-command-xyz").is_err());
    assert!(resolve_command("bin/sh").is_err());
    assert!(resolve_command("./no-such-file").is_err());
}
