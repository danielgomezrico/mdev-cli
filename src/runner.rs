use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Result of a subprocess execution.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl RunResult {
    pub fn new(exit_code: i32, stdout: String, stderr: String) -> Self {
        Self {
            exit_code,
            stdout,
            stderr,
        }
    }

    #[cfg(test)]
    pub fn success(stdout: String) -> Self {
        Self::new(0, stdout, String::new())
    }

    #[cfg(test)]
    pub fn failure(exit_code: i32, stderr: String) -> Self {
        Self::new(exit_code, String::new(), stderr)
    }

    pub fn is_success(&self) -> bool {
        self.exit_code == 0
    }
}

/// Abstract subprocess runner — allows real and mock implementations.
/// Object-safe: all methods take `&self` and return owned values.
pub trait Runner {
    fn run(&self, executable: &str, args: &[&str], working_dir: Option<&str>) -> RunResult;
    fn which(&self, executable: &str) -> Option<String>;

    /// [`Runner::run`] that gives up after `timeout`: the process is killed
    /// and a failure returned. Stdin is closed so prompts cannot block.
    fn run_timeout(
        &self,
        executable: &str,
        args: &[&str],
        working_dir: Option<&str>,
        _timeout: Duration,
    ) -> RunResult {
        self.run(executable, args, working_dir)
    }
}

/// Every `run` bounded by `timeout` — for calls that must never hang the
/// caller (scan-time probes). Other calls pass through.
pub struct Timed<'a> {
    inner: &'a (dyn Runner + Sync),
    timeout: Duration,
}

impl<'a> Timed<'a> {
    pub fn new(inner: &'a (dyn Runner + Sync), timeout: Duration) -> Self {
        Self { inner, timeout }
    }
}

impl Runner for Timed<'_> {
    fn run(&self, executable: &str, args: &[&str], working_dir: Option<&str>) -> RunResult {
        self.inner
            .run_timeout(executable, args, working_dir, self.timeout)
    }

    fn run_timeout(
        &self,
        executable: &str,
        args: &[&str],
        working_dir: Option<&str>,
        timeout: Duration,
    ) -> RunResult {
        self.inner
            .run_timeout(executable, args, working_dir, timeout)
    }

    fn which(&self, executable: &str) -> Option<String> {
        self.inner.which(executable)
    }
}

/// Read `r` to the end on its own thread so a full pipe never blocks the child.
fn drain(mut r: impl Read + Send + 'static) -> Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = r.read_to_end(&mut buf);
        let _ = tx.send(String::from_utf8_lossy(&buf).trim().to_string());
    });
    rx
}

/// Drained output, or empty if a grandchild still holds the pipe at `deadline`
/// (its reader thread is then left behind rather than blocking the caller).
fn collect(rx: Option<Receiver<String>>, deadline: Instant) -> String {
    rx.and_then(|rx| {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .ok()
    })
    .unwrap_or_default()
}

/// Production runner using `std::process::Command`.
pub struct ProcessRunner;

impl ProcessRunner {
    pub fn new() -> Self {
        Self
    }
}

impl Default for ProcessRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl Runner for ProcessRunner {
    fn run(&self, executable: &str, args: &[&str], working_dir: Option<&str>) -> RunResult {
        let mut cmd = Command::new(executable);
        cmd.args(args);
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }

        match cmd.output() {
            Ok(output) => {
                let exit_code = output.status.code().unwrap_or(1);
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                RunResult::new(exit_code, stdout, stderr)
            }
            Err(e) => RunResult::new(1, String::new(), e.to_string()),
        }
    }

    fn run_timeout(
        &self,
        executable: &str,
        args: &[&str],
        working_dir: Option<&str>,
        timeout: Duration,
    ) -> RunResult {
        let mut cmd = Command::new(executable);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = working_dir {
            cmd.current_dir(dir);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return RunResult::new(1, String::new(), e.to_string()),
        };
        let out = child.stdout.take().map(drain);
        let err = child.stderr.take().map(drain);
        let deadline = Instant::now() + timeout;
        let mut poll = Duration::from_millis(1);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let grace = deadline.max(Instant::now() + Duration::from_secs(1));
                    return RunResult::new(
                        status.code().unwrap_or(1),
                        collect(out, grace),
                        collect(err, grace),
                    );
                }
                Ok(None) if Instant::now() < deadline => {
                    thread::sleep(poll);
                    poll = (poll * 2).min(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return RunResult::new(
                        1,
                        String::new(),
                        format!("{executable}: timed out after {timeout:?}"),
                    );
                }
            }
        }
    }

    fn which(&self, executable: &str) -> Option<String> {
        let which_cmd = if cfg!(target_os = "windows") {
            "where"
        } else {
            "which"
        };

        match Command::new(which_cmd).arg(executable).output() {
            Ok(output) if output.status.success() => {
                let raw = String::from_utf8_lossy(&output.stdout);
                raw.lines().next().map(|l| l.trim().to_string())
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn run_timeout_kills_a_hung_process() {
        let started = Instant::now();
        let r = ProcessRunner.run_timeout("sleep", &["5"], None, Duration::from_millis(200));
        assert!(!r.is_success());
        assert!(r.stderr.contains("timed out"), "{r:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn run_timeout_returns_output_of_fast_process() {
        let r = ProcessRunner.run_timeout(
            "sh",
            &["-c", "head -c 300000 /dev/zero; echo err >&2; exit 3"],
            None,
            Duration::from_secs(10),
        );
        assert_eq!(r.exit_code, 3);
        assert_eq!(r.stdout.len(), 300_000, "large output must not deadlock");
        assert_eq!(r.stderr, "err");
    }

    #[test]
    fn run_timeout_reports_spawn_failure() {
        let r = ProcessRunner.run_timeout("mdev-no-such-exe", &[], None, Duration::from_secs(1));
        assert!(!r.is_success());
    }
}
