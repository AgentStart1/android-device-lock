use super::{remote::Reply, *};
use std::cell::{Cell, RefCell};

#[derive(Default)]
struct Remote {
    calls: RefCell<Vec<String>>,
    token: PathBuf,
    expired: Cell<bool>,
    interrupt: Cell<bool>,
    fault: &'static str,
}

impl Device for Remote {
    fn now(&self) -> u64 {
        if self.expired.get() { 160 } else { 100 }
    }
    fn check_cancel(&self) -> Result<()> {
        if self.interrupt.get() {
            Err(Cancelled(130))
        } else {
            Ok(())
        }
    }
    fn invoke(&self, args: &[&str]) -> Result<Reply> {
        let cmd = if args[0] == "shell" { args[1] } else { args[0] };
        let op = cmd.split_whitespace().next().unwrap();
        self.calls.borrow_mut().push(op.into());
        let mut reply = Reply {
            success: true,
            text: "present\n".into(),
        };
        match op {
            "cat" => {
                reply.text = serde_json::json!({"owner_token":"fixture","host":"","pid":1,
                "expires_at_epoch":99,"project_dir":"","test_name":"","max_timeout_seconds":1,
                "acquired_at_utc":"","requested_at_utc":""})
                .to_string()
            }
            "push" => {
                let record: Record = serde_json::from_slice(&fs::read(args[1])?).unwrap();
                assert_eq!(record.expires_at_epoch, 160);
                assert_eq!(record.owner_token, fs::read_to_string(&self.token)?.trim());
                match self.fault {
                    "cancel" | "cancel-guard" | "cancel-rollback" => self.interrupt.set(true),
                    "local" => {
                        fs::remove_file(&self.token)?;
                        fs::create_dir(&self.token)?;
                        reply.success = false;
                    }
                    "remote" => reply.success = false,
                    _ => (),
                }
            }
            "rm" if matches!(self.fault, "remote" | "cancel-rollback") => {
                return Err(Fatal("Failed to start ADB shell".into()));
            }
            "rmdir" if self.fault == "cancel-guard" => reply.success = false,
            "sync" | "rmdir" if self.fault == "expired" => {
                assert!(self.token.is_file());
                self.expired.set(true);
            }
            "mkdir" if self.fault == "fatal" => return Err(Failed("stop".into())),
            _ => (),
        }
        Ok(reply)
    }
}

fn controller(dir: &tempfile::TempDir, fault: &'static str) -> Controller<Remote> {
    let token = dir.path().join("token");
    Controller {
        options: Options {
            token_file: token.clone(),
            serial: "fixture".into(),
            lock_path: DEFAULT_LOCK.into(),
            project_dir: None,
            test_name: "fixture".into(),
            max_timeout_seconds: 60.try_into().unwrap(),
            wait_timeout_seconds: 0,
            poll_seconds: 1.try_into().unwrap(),
            no_sync: false,
        },
        device: Remote {
            token,
            fault,
            ..Default::default()
        },
    }
}

#[test]
fn expiry_after_guard_or_sync_never_rolls_back_or_announces_success() {
    for op in [Operation::Acquire, Operation::Renew] {
        for no_sync in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut c = controller(&dir, "expired");
            c.options.no_sync = no_sync;
            if op == Operation::Renew {
                fs::write(&c.device.token, "fixture").unwrap();
            }
            let e = c.execute(op).unwrap_err();
            assert_eq!(e.code(), 2);
            assert!(e.to_string().contains("Lease expired"));
            assert!(c.device.token.is_file());
            let calls = c.device.calls.borrow();
            assert_eq!(calls.iter().filter(|s| s.as_str() == "push").count(), 1);
            assert_eq!(calls.contains(&"sync".into()), !no_sync);
            assert!(!calls.contains(&"rm".into()));
        }
    }
}

#[test]
fn cancellation_rolls_back_before_releasing_guard_and_preserves_exit_code() {
    for fault in ["cancel", "cancel-guard", "cancel-rollback"] {
        let dir = tempfile::tempdir().unwrap();
        let c = controller(&dir, fault);
        let err = c.execute(Operation::Acquire).unwrap_err();
        assert_eq!(err.code(), 130);
        let calls = c.device.calls.borrow();
        assert_eq!(calls[calls.len() - 2..], ["rm", "rmdir"]);
        assert_eq!(c.device.token.exists(), fault == "cancel-rollback");
    }
}

#[test]
fn rollback_errors_keep_the_original_publication_diagnostic() {
    for (fault, detail) in [
        ("remote", "Failed to start ADB shell"),
        ("local", "local owner token file"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let c = controller(&dir, fault);
        let err = c.execute(Operation::Acquire).unwrap_err();
        assert_eq!(err.code(), 2);
        let diagnostic = err.to_string();
        assert!(diagnostic.contains("Failed to upload") && diagnostic.contains(detail));
        assert!(c.device.token.exists());
    }
}

#[test]
fn only_retryable_observations_become_timeouts() {
    let dir = tempfile::tempdir().unwrap();
    let c = controller(&dir, "fatal");
    assert_eq!(
        c.execute(Operation::Acquire).unwrap_err().to_string(),
        "stop"
    );
}
