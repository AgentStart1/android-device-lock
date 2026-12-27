//! Each mutation owns one remote guard. Only observations before publication
//! can be retried. Once the guard is released a different lease may exist.
use crate::DEFAULT_LOCK;
use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::{self, File},
    io::Write,
    num::NonZeroU64,
    path::PathBuf,
    time::{Duration, Instant},
};

mod remote;
use remote::{Adb, Device};

#[derive(Clone, Copy, PartialEq)]
pub enum Operation {
    Acquire,
    Renew,
    Release,
}

#[derive(clap::Args)]
pub struct Options {
    /// Private local owner token path for this lease.
    #[arg(long)]
    token_file: PathBuf,
    #[arg(long, default_value = "")]
    serial: String,
    #[arg(long,default_value=DEFAULT_LOCK)]
    lock_path: String,
    #[arg(long)]
    project_dir: Option<String>,
    #[arg(long, default_value = "android-device-test")]
    test_name: String,
    /// Lease duration, minimum 60 seconds for acquire and renew.
    #[arg(long, default_value = "1800")]
    max_timeout_seconds: NonZeroU64,
    #[arg(long, default_value_t = 1800)]
    wait_timeout_seconds: u64,
    #[arg(long, default_value = "5")]
    poll_seconds: NonZeroU64,
    /// Skip device-wide sync after guard cleanup.
    #[arg(long)]
    no_sync: bool,
}

impl Options {
    pub fn validate(&self, operation: Operation) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.token_file.as_os_str().is_empty(),
            "--token-file must not be empty"
        );
        anyhow::ensure!(
            self.lock_path
                .strip_prefix("/data/local/tmp/")
                .is_some_and(|s| !s.contains(['\r', '\n'])
                    && s.split('/').all(|p| !matches!(p, "" | "." | ".."))),
            "lock path must name a directory below /data/local/tmp without parent traversal"
        );
        anyhow::ensure!(
            operation == Operation::Release || self.max_timeout_seconds.get() >= 60,
            "--max-timeout-seconds must be at least 60 seconds for acquire and renew"
        );
        Ok(())
    }
}

// Serde rejects duplicate keys, nulls, non-integers and missing fields.
// Two older optional strings are filled in at renewal time.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    project_dir: String,
    test_name: String,
    requested_at_utc: String,
    acquired_at_utc: String,
    max_timeout_seconds: NonZeroU64,
    expires_at_epoch: u64,
    host: String,
    pid: NonZeroU64,
    #[serde(default)]
    adb_serial: String,
    #[serde(default)]
    lock_path: String,
    owner_token: String,
}

#[derive(Debug)]
pub enum Failure {
    Retry(String),
    Failed(String),
    Fatal(String),
    Cancelled(i32),
}

type Result<T> = std::result::Result<T, Failure>;
use Failure::*;

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Retry(s) | Failed(s) | Fatal(s) => f.write_str(s),
            Cancelled(_) => f.write_str("Lease operation cancelled"),
        }
    }
}

impl Failure {
    pub fn code(&self) -> i32 {
        match self {
            Retry(_) | Failed(_) => 1,
            Fatal(_) => 2,
            Cancelled(status) => *status,
        }
    }

    fn with_cleanup(self, cleanup: impl fmt::Display) -> Self {
        if matches!(self, Cancelled(_)) {
            eprintln!("{cleanup}");
            self
        } else {
            Fatal(format!("{self}. {cleanup}"))
        }
    }
}

impl From<std::io::Error> for Failure {
    fn from(e: std::io::Error) -> Self {
        Failed(e.to_string())
    }
}

pub fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn utc() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

struct Controller<D> {
    options: Options,
    device: D,
}

pub fn run(op: Operation, options: Options) -> Result<&'static str> {
    let device = Adb::new(&options.serial)?;
    Controller { options, device }.execute(op)
}

impl<D: Device> Controller<D> {
    fn execute(&self, op: Operation) -> Result<&'static str> {
        if op == Operation::Acquire && self.options.token_file.try_exists()? {
            return Err(Fatal(
                "Owner token file already exists. Use a new path".into(),
            ));
        }
        if !self.device.invoke(&["get-state"])?.success {
            return Err(Failed("ADB device is unavailable".into()));
        }
        self.device.check_cancel()?;
        match op {
            Operation::Acquire => self.acquire(),
            Operation::Renew => {
                let expiry = self.guarded(|| {
                    if !self.exists(&self.options.lock_path, "lease directory")? {
                        return Err(Failed("No Android device lock exists".into()));
                    }
                    let mut record = self.owned_record()?;
                    record.expires_at_epoch = self.expiry()?;
                    record.max_timeout_seconds = self.options.max_timeout_seconds;
                    record.adb_serial.clone_from(&self.options.serial);
                    record.lock_path.clone_from(&self.options.lock_path);
                    self.publish(&record)?;
                    Ok(record.expires_at_epoch)
                })?;
                self.finish("Renewal published", expiry)?;
                Ok("Renewed Android device lock")
            }
            Operation::Release => self.release(),
        }
    }

    fn guarded<T>(&self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        self.device.check_cancel()?;
        let guard = format!("{}.guard", self.options.lock_path);
        if !self
            .device
            .shell(&format!("mkdir {}", quote(&guard)))?
            .success
        {
            return Err(Retry(
                if self.exists(&guard, "mutation guard")? {
                    "Mutation guard exists"
                } else {
                    "ADB failed to create mutation guard. Guard absent on recheck"
                }
                .into(),
            ));
        }
        let result = self.device.check_cancel().and_then(|_| operation());
        if !self
            .device
            .shell(&format!("rmdir {}", quote(&guard)))
            .is_ok_and(|r| r.success)
        {
            let message = "Failed to remove mutation guard via ADB. Inspect before recovery";
            return Err(match result {
                Err(e) => e.with_cleanup(message),
                Ok(_) => Fatal(message.into()),
            });
        }
        result
    }

    fn exists(&self, path: &str, label: &str) -> Result<bool> {
        let output = self.device.shell(&format!(
            "if [ -e {} ]; then echo present; else echo absent; fi",
            quote(path)
        ))?;
        match (output.success, output.text.trim()) {
            (true, "present") => Ok(true),
            (true, "absent") => Ok(false),
            _ => Err(Retry(format!("ADB failed to check {label}"))),
        }
    }

    fn read(&self) -> Result<Record> {
        let path = format!("{}/lock.json", self.options.lock_path);
        let output = self
            .device
            .shell(&format!("cat {} 2>/dev/null", quote(&path)))?;
        if !output.success {
            return Err(Retry(
                if self.exists(&path, "lease metadata")? {
                    "ADB failed to read lease metadata"
                } else {
                    "Lease metadata is missing"
                }
                .into(),
            ));
        }
        serde_json::from_str::<Record>(&output.text)
            .ok()
            .filter(|r| !r.owner_token.is_empty())
            .ok_or_else(|| Retry("Lease metadata is invalid".into()))
    }

    fn owned_record(&self) -> Result<Record> {
        let token = fs::read_to_string(&self.options.token_file)
            .map_err(|_| Fatal("Cannot read local owner token file".into()))?;
        let record = self.read()?;
        if record.owner_token != token.trim_end_matches(['\n', '\r']) {
            return Err(Failed(
                "Refusing mutation: owner token does not match".into(),
            ));
        }
        Ok(record)
    }

    fn expiry(&self) -> Result<u64> {
        self.device
            .now()
            .checked_add(self.options.max_timeout_seconds.get())
            .ok_or_else(|| Fatal("Lease duration overflow".into()))
    }

    fn publish(&self, record: &Record) -> Result<()> {
        let mut source = tempfile::NamedTempFile::new()?;
        serde_json::to_writer_pretty(&mut source, record)
            .map_err(|_| Fatal("Failed to encode lease metadata".into()))?;
        source.flush()?;
        let path = format!("{}/lock.json", self.options.lock_path);
        let tmp = format!("{path}.tmp");
        self.device.check_cancel()?;
        let source_path = source
            .path()
            .to_str()
            .ok_or_else(|| Fatal("Invalid temporary path".into()))?;
        let pushed = self.device.invoke(&["push", source_path, &tmp]);
        self.device.check_cancel()?;
        if !pushed?.success {
            return Err(Fatal("Failed to upload lease metadata".into()));
        }
        if !self
            .device
            .shell(&format!("mv {} {}", quote(&tmp), quote(&path)))?
            .success
        {
            return Err(Fatal("Failed to publish lease metadata".into()));
        }
        Ok(())
    }

    fn remove(&self) -> Result<bool> {
        Ok(self
            .device
            .shell(&format!("rm -rf {}", quote(&self.options.lock_path)))?
            .success)
    }

    fn unlink_token(&self, context: &str) -> Result<()> {
        match fs::remove_file(&self.options.token_file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Fatal(format!(
                "{context}. Failed to remove local owner token file"
            ))),
        }
    }

    fn rollback(&self, created_token: bool) -> Result<()> {
        match self.remove() {
            Err(e) => Err(Fatal(format!("Failed to roll back remote lease. {e}"))),
            Ok(false) => Err(Fatal(
                "Failed to roll back remote lease. Inspect the lease directory before retrying"
                    .into(),
            )),
            Ok(true) if created_token => self.unlink_token("Remote lease rolled back"),
            Ok(true) => Ok(()),
        }
    }

    fn try_acquire(&self, requested: &str, token: &str) -> Result<u64> {
        let o = &self.options;
        let mkdir = format!("mkdir {}", quote(&o.lock_path));
        if !self.device.shell(&mkdir)?.success {
            if !self.exists(&o.lock_path, "lease directory")? {
                return Err(Retry("ADB failed to create lease directory".into()));
            }
            if self.read()?.expires_at_epoch > self.device.now() {
                return Err(Retry("Active lease".into()));
            }
            self.device.check_cancel()?;
            if !self.remove()? || !self.device.shell(&mkdir)?.success {
                return Err(Fatal("Failed to replace expired lease".into()));
            }
        }
        let mut created = false;
        let result = (|| {
            self.device.check_cancel()?;
            let mut open = File::options();
            open.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                open.mode(0o600);
            }
            let mut file = open.open(&o.token_file).map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => {
                    Fatal("Owner token file already exists. Use a new path".into())
                }
                _ => Failed(format!("Cannot create {}: {e}", o.token_file.display())),
            })?;
            created = true;
            writeln!(file, "{token}")?;
            file.sync_all()?;
            drop(file);
            let expiry = self.expiry()?;
            let record = Record {
                project_dir: match &o.project_dir {
                    Some(s) => s.clone(),
                    None => std::env::current_dir()?.to_string_lossy().into_owned(),
                },
                test_name: o.test_name.clone(),
                requested_at_utc: requested.into(),
                acquired_at_utc: utc(),
                max_timeout_seconds: o.max_timeout_seconds,
                expires_at_epoch: expiry,
                host: hostname::get()?.to_string_lossy().into_owned(),
                pid: NonZeroU64::new(std::process::id().into())
                    .ok_or_else(|| Fatal("Invalid process id".into()))?,
                adb_serial: o.serial.clone(),
                lock_path: o.lock_path.clone(),
                owner_token: token.into(),
            };
            self.publish(&record)?;
            self.device.check_cancel()?;
            Ok(expiry)
        })();
        result.map_err(|e: Failure| match self.rollback(created) {
            Ok(()) => e,
            Err(cleanup) => e.with_cleanup(cleanup),
        })
    }

    fn acquire(&self) -> Result<&'static str> {
        let requested = utc();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let start = Instant::now();
        let timeout = Duration::from_secs(self.options.wait_timeout_seconds);
        let poll = Duration::from_secs(self.options.poll_seconds.get());
        let mut last_reason = None;
        let expiry = loop {
            match self.guarded(|| self.try_acquire(&requested, &token)) {
                Ok(expiry) => break expiry,
                Err(Retry(reason)) => {
                    let remaining = timeout.saturating_sub(start.elapsed());
                    if remaining.is_zero() {
                        return Err(Failed(format!(
                            "Timed out waiting for Android device lock. Last reason: {reason}"
                        )));
                    }
                    if last_reason.as_ref() != Some(&reason) {
                        eprintln!("Waiting for Android device lock. Reason: {reason}");
                        last_reason = Some(reason);
                    }
                    let pause = Instant::now();
                    while let Some(left) = poll.min(remaining).checked_sub(pause.elapsed()) {
                        self.device.check_cancel()?;
                        std::thread::sleep(left.min(Duration::from_millis(100)));
                    }
                }
                Err(e) => return Err(e),
            }
        };
        self.finish("Lease published", expiry)?;
        Ok("Acquired Android device lock")
    }

    fn sync(&self, outcome: &str) -> Result<()> {
        if !self.options.no_sync && !self.device.shell("sync").is_ok_and(|r| r.success) {
            return Err(Fatal(format!(
                "{outcome}. Device sync failed. Persistence unconfirmed"
            )));
        }
        self.device.check_cancel()
    }

    fn finish(&self, outcome: &str, expiry: u64) -> Result<()> {
        self.sync(outcome)?;
        if self.device.now() >= expiry {
            return Err(Fatal(format!(
                "{outcome}. Lease expired before completion. Owner token retained"
            )));
        }
        Ok(())
    }

    fn release(&self) -> Result<&'static str> {
        let deleted = self.guarded(|| {
            if !self.exists(&self.options.lock_path, "lease directory")? {
                return Ok(false);
            }
            self.owned_record()?;
            self.device.check_cancel()?;
            if !self.remove()? {
                return Err(Failed(
                    "Failed to delete Android device lock; owner token retained for recovery"
                        .into(),
                ));
            }
            Ok(true)
        })?;
        self.sync(if deleted {
            "Lease deleted"
        } else {
            "Lease already absent"
        })?;
        if !deleted {
            return Ok("No Android device lock exists. Local token file left unchanged.");
        }
        self.unlink_token("Lease and guard removed")?;
        Ok("Released Android device lock")
    }
}

#[cfg(test)]
mod tests;
