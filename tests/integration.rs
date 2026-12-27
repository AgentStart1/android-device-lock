mod common;
use common::{Fixture, check};
use serde_json::{Value, json};
use std::{
    fs,
    process::{Command, Stdio},
};

const TOKEN: &str = "owner.token";
const DIR: &str = "device/test.lock.d";
const GUARD: &str = "device/test.lock.d.guard";
const RECORD: &str = "device/test.lock.d/lock.json";

fn fixture() -> Fixture {
    let f = Fixture::new();
    fs::create_dir(f.path("device")).unwrap();
    f
}

fn expired() -> Value {
    json!({"project_dir":"/fixture","test_name":"expired","requested_at_utc":"1970-01-01T00:00:00Z","acquired_at_utc":"1970-01-01T00:00:00Z",
        "max_timeout_seconds":1,"expires_at_epoch":1,"host":"fixture","pid":1,"owner_token":"expired-private-token"})
}

impl Fixture {
    fn lease(&self, op: &str, token: &str) -> Command {
        let mut cmd = self.cli();
        cmd.args([
            op,
            "--token-file",
            token,
            "--serial",
            "fake-device",
            "--lock-path",
            "/data/local/tmp/test.lock.d",
            "--wait-timeout-seconds",
            "0",
            "--poll-seconds",
            "1",
        ]);
        cmd
    }

    fn action(&self, op: &str) -> Command {
        self.lease(op, TOKEN)
    }
    fn success(&self, op: &str) -> String {
        check(&self.action(op).output().unwrap(), 0)
    }
    fn fail(&self, op: &str, variables: &[&str], code: i32) -> String {
        let mut cmd = self.action(op);
        for v in variables {
            cmd.env(v, "1");
        }
        let result = cmd.output().unwrap();
        let log = check(&result, code);
        for success in ["Released Android", "Acquired Android", "Renewed Android"] {
            assert!(!log.contains(success));
        }
        if self.path(TOKEN).is_file() {
            let token = self.read(TOKEN);
            assert!(!log.contains(token.trim()));
            assert!(!String::from_utf8_lossy(&result.stdout).contains(token.trim()));
        }
        log
    }
    fn record(&self) -> Value {
        serde_json::from_str(&self.read(RECORD)).unwrap()
    }
    fn absent(&self, paths: &[&str]) {
        for p in paths {
            assert!(!self.path(p).exists(), "{p} still exists");
        }
    }
    fn syncs(&self) -> usize {
        self.read("calls")
            .lines()
            .filter(|s| s.ends_with("shell sync"))
            .count()
    }
}

#[test]
fn bad_invocations_do_not_contact_the_device() {
    let f = fixture();
    let help = f.cli().arg("--help").output().unwrap();
    let help = check(&help, 0) + &String::from_utf8_lossy(&help.stdout);
    for op in ["acquire", "renew", "release"] {
        assert!(help.contains(op));
        check(&f.cli().arg(op).output().unwrap(), 2);
    }
    for args in [
        vec!["run", "--token-file", TOKEN],
        vec!["acquire", "--token-file", TOKEN, "--", "fixture"],
        vec!["acquire", "--token-file", ""],
        vec!["acquire", "--token-file", TOKEN, "--no"],
        vec!["acquire", "--token-file", TOKEN, "--poll-seconds", "0"],
    ] {
        check(&f.cli().args(args).output().unwrap(), 2);
    }
    for op in ["acquire", "renew"] {
        for seconds in ["1", "2", "59"] {
            check(
                &f.action(op)
                    .args(["--max-timeout-seconds", seconds])
                    .output()
                    .unwrap(),
                2,
            );
        }
    }
    for path in [
        "/data/local/tmp/",
        "/data/local/tmp/../other",
        "/data/local/tmp/./other",
        "/",
        "/data/local/tmp/a//b",
    ] {
        check(
            &f.cli()
                .args(["acquire", "--token-file", TOKEN, "--lock-path", path])
                .output()
                .unwrap(),
            2,
        );
    }
    f.absent(&["calls", TOKEN]);
}

#[test]
fn minimum_duration_and_literal_names_roundtrip_through_renewal() {
    let f = fixture();
    let name = "quoted \"name\" 名称\nnext line ${owner_token}\n";
    for op in ["acquire", "renew"] {
        let mut cmd = f.action(op);
        if op == "acquire" {
            cmd.args(["--test-name", name]);
        }
        check(
            &cmd.args(["--max-timeout-seconds", "60"]).output().unwrap(),
            0,
        );
        let record = f.record();
        assert_eq!(record["max_timeout_seconds"], 60);
        assert_eq!(record["test_name"], name);
        assert!(record["expires_at_epoch"].is_u64());
        assert_eq!(record["owner_token"], f.read(TOKEN).trim());
    }
    f.success("release");
    f.absent(&[TOKEN, DIR, GUARD]);
    assert_eq!(f.syncs(), 3);
    let calls = f.read("calls");
    for pair in calls.lines().collect::<Vec<_>>().windows(2) {
        if pair[1].ends_with("shell sync") {
            assert!(pair[0].contains("rmdir"));
        }
    }
}

#[test]
fn no_sync_applies_to_all_three_operations() {
    let f = fixture();
    for op in ["acquire", "renew", "release"] {
        check(
            &f.action(op)
                .arg("--no-sync")
                .env("FAIL_SYNC", "1")
                .output()
                .unwrap(),
            0,
        );
    }
    assert_eq!(f.syncs(), 0);
    f.absent(&[TOKEN, DIR, GUARD]);
}

#[test]
fn expired_lease_race_has_exactly_one_owner() {
    let f = fixture();
    f.write(RECORD, expired().to_string());
    let launch = |token: &str| {
        f.lease("acquire", token)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = launch("a.token");
    let b = launch("b.token");
    let results = [a.wait_with_output().unwrap(), b.wait_with_output().unwrap()];
    let codes = results.each_ref().map(|r| r.status.code().unwrap());
    assert!(matches!(codes, [0, 1] | [1, 0]), "{results:?}");
    let winner = if codes[0] == 0 { "a.token" } else { "b.token" };
    let token = f.read(winner);
    assert_eq!(f.record()["owner_token"], token.trim());
    for result in results {
        let log = String::from_utf8_lossy(&result.stderr);
        assert!(!log.contains("owner_token") && !log.contains(token.trim()));
    }
    check(&f.lease("release", winner).output().unwrap(), 0);
    f.absent(&[DIR, GUARD, "a.token", "b.token"]);
}

#[test]
fn a_token_created_during_acquisition_is_never_overwritten_or_deleted() {
    let f = fixture();
    let log = f.fail("acquire", &["TOKEN_RACE"], 2);
    assert!(log.contains("already exists"));
    assert_eq!(f.read(TOKEN), "other");
    f.absent(&[DIR, GUARD]);
    assert!(!f.read("calls").contains("push"));
}

#[test]
fn existing_token_cannot_be_reused_for_another_lease() {
    let f = fixture();
    f.success("acquire");
    let before = f.read(TOKEN);
    let result = f
        .cli()
        .args([
            "acquire",
            "--token-file",
            TOKEN,
            "--lock-path",
            "/data/local/tmp/other",
        ])
        .output()
        .unwrap();
    assert!(check(&result, 2).contains("already exists"));
    assert_eq!(before, f.read(TOKEN));
    f.absent(&["device/other", "device/other.guard"]);
}

#[test]
fn wrong_owner_cannot_renew_or_release() {
    let f = fixture();
    f.success("acquire");
    f.write("wrong", "wrong-owner");
    let before = f.read(RECORD);
    for op in ["renew", "release"] {
        let log = check(&f.lease(op, "wrong").output().unwrap(), 1);
        assert!(log.contains("owner token does not match") && !log.contains("wrong-owner"));
        assert_eq!(before, f.read(RECORD));
        f.absent(&[GUARD]);
    }
}

#[test]
fn contention_never_syncs_or_discloses_the_current_owner() {
    let f = fixture();
    f.success("acquire");
    let result = f.lease("acquire", "other").output().unwrap();
    let log = check(&result, 1);
    assert!(log.contains("Last reason: Active lease"));
    assert!(!log.contains(f.read(TOKEN).trim()));
    f.absent(&["other", GUARD]);
    assert_eq!(f.syncs(), 1);
}

#[test]
fn unreachable_device_and_missing_guard_are_not_contention() {
    for failure in ["FAIL_GET_STATE", "FAIL_MKDIR"] {
        let f = fixture();
        let log = f.fail("acquire", &[failure], 1);
        assert!(log.contains("ADB") && !log.contains("Mutation guard exists"));
        f.absent(&[TOKEN, DIR, GUARD]);
    }
}

#[test]
fn existing_guard_is_not_removed() {
    let f = fixture();
    fs::create_dir(f.path(GUARD)).unwrap();
    assert!(
        f.fail("acquire", &[], 1)
            .contains("Last reason: Mutation guard exists")
    );
    assert!(f.path(GUARD).is_dir());
    f.absent(&[DIR, TOKEN]);
}

#[test]
fn missing_metadata_does_not_authorize_takeover() {
    let f = fixture();
    fs::create_dir(f.path(DIR)).unwrap();
    assert!(
        f.fail("acquire", &[], 1)
            .contains("Lease metadata is missing")
    );
    assert!(f.path(DIR).is_dir());
    f.absent(&[RECORD, TOKEN, GUARD]);
}

#[test]
fn failed_read_or_replacement_preserves_expired_lease() {
    for (failure, reason, code) in [
        ("FAIL_CAT", "ADB failed to read", 1),
        ("FAIL_REMOTE_RM", "Failed to replace expired lease", 2),
    ] {
        let f = fixture();
        f.write(RECORD, expired().to_string());
        let log = f.fail("acquire", &[failure], code);
        assert!(log.contains(reason) && !log.contains("expired-private-token"));
        assert_eq!(log.contains("Timed out"), code == 1);
        assert_eq!(f.record(), expired());
        f.absent(&[TOKEN, GUARD]);
    }
}

#[test]
fn invalid_metadata_is_neither_exposed_nor_replaced() {
    let f = fixture();
    let mut missing = expired();
    missing.as_object_mut().unwrap().remove("host");
    let mut cases = vec![
        r#"{"owner_token":"must-stay-private", broken}"#.to_string(),
        missing.to_string(),
    ];
    for field in [r#""expires_at_epoch":1"#, r#""extra":NaN"#] {
        cases.push(format!(
            "{},{field}}}",
            expired().to_string().trim_end_matches('}')
        ));
    }
    for (key, bad) in [
        ("expires_at_epoch", json!(true)),
        ("pid", json!(0)),
        ("owner_token", json!("")),
        ("max_timeout_seconds", json!(1.5)),
        ("adb_serial", Value::Null),
    ] {
        let mut data = expired();
        data[key] = bad;
        cases.push(data.to_string());
    }
    for raw in cases {
        f.write(RECORD, &raw);
        let log = f.fail("acquire", &[], 1);
        assert!(log.contains("Lease metadata is invalid"));
        assert!(!log.contains("must-stay-private") && !log.contains("expired-private-token"));
        assert_eq!(raw, f.read(RECORD));
        f.absent(&[TOKEN, GUARD]);
    }
}

#[test]
fn failed_upload_or_rename_rolls_back_before_removing_guard() {
    for failure in ["FAIL_PUSH", "FAIL_MV"] {
        let f = fixture();
        f.fail("acquire", &[failure], 2);
        f.absent(&[TOKEN, DIR, GUARD]);
        let calls = f.read("calls");
        assert!(calls.find("rm -rf").unwrap() < calls.find("rmdir").unwrap());
        assert_eq!(f.syncs(), 0);
    }
}

#[test]
fn failed_rollback_reports_both_causes_and_keeps_recovery_token() {
    let f = fixture();
    let log = f.fail("acquire", &["FAIL_PUSH", "FAIL_REMOTE_RM"], 2);
    assert!(log.contains("Failed to upload") && log.contains("Failed to roll back remote lease"));
    assert!(!f.read(TOKEN).trim().is_empty());
    assert!(f.path(DIR).is_dir());
    assert_eq!(f.syncs(), 0);
    f.absent(&[RECORD, GUARD]);
}

#[test]
fn local_token_failure_survives_guard_cleanup_error() {
    let f = fixture();
    let result = f
        .lease("acquire", "missing/owner.token")
        .env("FAIL_GUARD_RMDIR", "1")
        .output()
        .unwrap();
    let log = check(&result, 2);
    assert!(log.contains("owner.token") && log.contains("Failed to remove mutation guard"));
    f.absent(&[DIR, "missing/owner.token"]);
    assert!(f.path(GUARD).is_dir());
    assert_eq!(f.syncs(), 0);
}

#[test]
fn guard_failure_never_reports_success_or_syncs() {
    for op in ["acquire", "renew", "release"] {
        let f = fixture();
        if op != "acquire" {
            f.success("acquire");
        }
        let count = usize::from(op != "acquire");
        let result = f
            .action(op)
            .args(["--max-timeout-seconds", "123"])
            .env("FAIL_GUARD_RMDIR", "1")
            .output()
            .unwrap();
        let log = check(&result, 2);
        assert!(
            log.contains("Failed to remove mutation guard")
                && !log.contains(" Android device lock\n")
        );
        assert_eq!(f.syncs(), count);
        assert!(f.path(GUARD).is_dir() && f.path(TOKEN).is_file());
        if op == "release" {
            f.absent(&[DIR]);
        } else {
            assert_eq!(f.record()["owner_token"], f.read(TOKEN).trim());
            assert_eq!(f.record()["max_timeout_seconds"], 123);
        }
    }
}

#[test]
fn sync_failure_never_retries_or_rolls_back_a_published_lease() {
    for (op, outcome) in [
        ("acquire", "Lease published"),
        ("renew", "Renewal published"),
    ] {
        let f = fixture();
        if op == "renew" {
            f.success("acquire");
        }
        let count = if op == "renew" { 1 } else { 0 };
        let result = f
            .action(op)
            .args(["--max-timeout-seconds", "123"])
            .env("FAIL_SYNC", "1")
            .output()
            .unwrap();
        let log = check(&result, 2);
        assert!(log.contains(&format!(
            "{outcome}. Device sync failed. Persistence unconfirmed"
        )));
        assert_eq!(f.syncs(), count + 1);
        assert_eq!(f.record()["owner_token"], f.read(TOKEN).trim());
        assert_eq!(f.record()["max_timeout_seconds"], 123);
        f.absent(&[GUARD]);
        f.success("release");
    }
}

#[test]
fn release_can_repeat_sync_but_cannot_remove_unverified_token() {
    let f = fixture();
    f.success("acquire");
    let before = f.read(TOKEN);
    for outcome in ["Lease deleted", "Lease already absent"] {
        let log = f.fail("release", &["FAIL_SYNC"], 2);
        assert!(log.contains(&format!("{outcome}. Device sync failed")));
        f.absent(&[DIR, GUARD]);
        assert_eq!(before, f.read(TOKEN));
    }
    assert!(
        f.success("release")
            .contains("No Android device lock exists")
    );
    assert_eq!(f.syncs(), 4);
    assert_eq!(before, f.read(TOKEN));
}

#[test]
fn release_refuses_uncertain_probe_or_deletion() {
    for (failure, reason) in [
        ("FAIL_PROBE", "ADB failed to check"),
        ("FAIL_REMOTE_RM", "Failed to delete Android device lock"),
    ] {
        let f = fixture();
        f.success("acquire");
        let before = f.read(TOKEN);
        assert!(f.fail("release", &[failure], 1).contains(reason));
        assert_eq!(f.read(TOKEN), before);
        assert_eq!(f.record()["owner_token"], before.trim());
        f.absent(&[GUARD]);
        f.success("release");
    }
}

#[test]
fn guard_failure_does_not_hide_failed_deletion() {
    let f = fixture();
    f.success("acquire");
    let log = f.fail("release", &["FAIL_REMOTE_RM", "FAIL_GUARD_RMDIR"], 2);
    assert!(
        log.contains("Failed to delete Android device lock")
            && log.contains("Failed to remove mutation guard")
    );
    assert_eq!(f.record()["owner_token"], f.read(TOKEN).trim());
}

#[test]
fn local_cleanup_failure_is_not_a_successful_release() {
    let f = fixture();
    f.success("acquire");
    assert!(
        f.fail("release", &["BREAK_TOKEN"], 2)
            .contains("Failed to remove local owner token file")
    );
    f.absent(&[GUARD, DIR]);
}

#[test]
fn display_is_redacted_and_offline_devices_are_not_probed() {
    let f = fixture();
    f.write("devices","emulator-5554 device\nphone offline\nusb no permissions\n[::1]:5555 device\n[fe80::1%eth0]:5555 device\n");
    f.write("observation",r#"present
{"project_dir":"C:\\private\\project","host":"runner","pid":7,"test_name":"login","expires_at_epoch":4102444800,"owner_token":"do-not-expose"}"#);
    let snapshot = f.status();
    let lease = &snapshot["devices"][0]["lock"];
    assert_eq!(lease["state"], "held");
    assert_eq!(lease["project"], "project");
    assert_eq!(lease["task"], "login");
    assert!(
        !snapshot.to_string().contains("private")
            && !snapshot.to_string().contains("do-not-expose")
    );
    assert_eq!(snapshot["warnings"], json!([]));
    assert_eq!(snapshot["devices"][2]["connection"], "no permissions");
    for i in [1, 2] {
        assert_eq!(snapshot["devices"][i]["lock"]["state"], "unavailable");
    }
    let log = f.read("calls");
    assert!(!log.contains("-s phone") && !log.contains("-s usb"));
    for serial in ["[::1]:5555", "[fe80::1%eth0]:5555"] {
        assert!(log.contains(&format!("-s {serial} shell")));
    }
}

#[test]
fn empty_list_is_distinct_from_adb_failure() {
    let f = fixture();
    f.write("devices", "");
    assert_eq!(f.status()["adb"]["state"], "available");
    let failed = f
        .cli()
        .env("FAIL_LIST", "1")
        .arg("status")
        .output()
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&failed.stdout).unwrap()["adb"]["state"],
        "unavailable"
    );
}

#[test]
fn timeout_reports_the_last_reason_if_contention_changes() {
    use std::io::{BufRead, BufReader};
    let f = fixture();
    fs::create_dir(f.path(GUARD)).unwrap();
    let mut record = expired();
    record["expires_at_epoch"] = json!(4102444800u64);
    f.write(RECORD, record.to_string());
    let mut child = f
        .cli()
        .args([
            "acquire",
            "--lock-path",
            "/data/local/tmp/test.lock.d",
            "--token-file",
            TOKEN,
            "--poll-seconds",
            "1",
            "--wait-timeout-seconds",
            "1",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(child.stderr.as_mut().unwrap())
        .read_line(&mut first)
        .unwrap();
    assert!(first.contains("Mutation guard exists"));
    fs::remove_dir(f.path(GUARD)).unwrap();
    let log = check(&child.wait_with_output().unwrap(), 1);
    assert!(log.contains("Last reason: Active lease"));
    assert_eq!(f.syncs(), 0);
}
