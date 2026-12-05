//! Condition*=/Assert*= parsing and evaluation.

use crate::units::conditions::*;

fn c(key: &str, value: &str) -> Condition {
    parse_condition(key, value).unwrap()
}

fn met(conds: &[Condition]) -> bool {
    matches!(evaluate(conds), Outcome::Met)
}

#[test]
fn prefixes() {
    let x = c("CONDITIONPATHEXISTS", "|!/etc/foo");
    assert!(x.trigger && x.negate && !x.assert);
    assert_eq!(x.kind, "PATHEXISTS");
    assert_eq!(x.value, "/etc/foo");
    assert!(c("ASSERTPATHEXISTS", "/x").assert);
    assert!(parse_condition("DESCRIPTION", "x").is_none());
}

#[test]
fn plain_checks_must_all_hold_and_one_trigger() {
    let exists = c("CONDITIONPATHEXISTS", "/");
    let missing = c("CONDITIONPATHEXISTS", "/no/such/path");
    let not_missing = c("CONDITIONPATHEXISTS", "!/no/such/path");
    assert!(met(&[exists.clone(), not_missing.clone()]));
    assert!(!met(&[exists.clone(), missing.clone()]));

    let t_missing = c("CONDITIONPATHEXISTS", "|/no/such/path");
    let t_exists = c("CONDITIONPATHEXISTS", "|/");
    assert!(met(&[t_missing.clone(), t_exists]));
    assert!(!met(&[t_missing.clone()]));
    // triggers don't rescue a failed plain check
    assert!(!met(&[missing, c("CONDITIONPATHEXISTS", "|/")]));
}

#[test]
fn asserts_fail_rather_than_skip() {
    assert!(matches!(
        evaluate(&[c("ASSERTPATHEXISTS", "/no/such/path")]),
        Outcome::AssertFailed(_)
    ));
    assert!(matches!(
        evaluate(&[c("CONDITIONPATHEXISTS", "/no/such/path")]),
        Outcome::ConditionFailed(_)
    ));
}

#[test]
fn file_checks() {
    assert!(met(&[c("CONDITIONPATHISDIRECTORY", "/proc")]));
    assert!(met(&[c("CONDITIONFILEISEXECUTABLE", "/bin/sh")]));
    assert!(met(&[c("CONDITIONFILENOTEMPTY", "!/no/such/file")]));
    assert!(met(&[c("CONDITIONDIRECTORYNOTEMPTY", "/proc")]));
    assert!(met(&[c("CONDITIONPATHISMOUNTPOINT", "/proc")]));
    assert!(met(&[c("CONDITIONPATHISMOUNTPOINT", "!/proc/self")]));
    assert!(met(&[c("CONDITIONPATHEXISTSGLOB", "/proc/sel?/stat*")]));
    assert!(met(&[c("CONDITIONPATHEXISTSGLOB", "!/proc/no-such-*")]));
}

#[test]
fn unknown_condition_types_pass() {
    assert!(met(&[c("CONDITIONSOMETHINGNEW", "whatever")]));
}

#[test]
fn matching_helpers() {
    assert!(fnmatch("web-*", "web-01"));
    assert!(fnmatch("h?st[0-9]", "host7"));
    assert!(!fnmatch("h?st[!0-9]", "host7"));
    assert!(!fnmatch("web-*", "db-01"));
    use std::cmp::Ordering::*;
    assert_eq!(version_cmp("6.8.0-111-generic", "6.8.0-99-generic"), Greater);
    assert_eq!(version_cmp("5.10", "5.9"), Greater);
    assert_eq!(version_cmp("5.10", "5.10"), Equal);
    assert!(met(&[c("CONDITIONKERNELVERSION", ">=2.6")]));
    assert!(!met(&[c("CONDITIONKERNELVERSION", "<2.6")]));
    assert!(met(&[c("CONDITIONARCHITECTURE", "native")]));
    assert!(met(&[c("CONDITIONMEMORY", ">=1M")]));
    assert!(met(&[c("CONDITIONCPUS", ">0")]));
    assert!(met(&[c("CONDITIONENVIRONMENT", "PATH")]));
    assert!(met(&[c("CONDITIONENVIRONMENT", "!NO_SUCH_VARIABLE_XYZ")]));
}
