//! Helpers for the external programs the engines run.

use crate::CoreError;
use std::{
    io,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Windows `CREATE_NO_WINDOW`: start a console program without a console.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keep a spawned console program from opening a console window.
///
/// The desktop shell and the release server are GUI-subsystem processes, so
/// a console child (`audiocpp_server.exe`, a Python runner, ffmpeg, ...)
/// would otherwise flash a window on the desktop for every call. Every call
/// site pipes or discards the child's output, so the window carries nothing
/// the user needs. A no-op away from Windows, where this is not a concept.
pub fn hide_console(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Generous enough for the slowest music model on a CPU, short enough that
/// a deadlocked runtime cannot hold an engine's run lock forever.
pub const DEFAULT_SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// How often a running child is checked for cancellation and timeout.
const POLL: Duration = Duration::from_millis(100);

/// A cheap check the caller installs so a cancelled job can stop the work
/// it started (typically a subprocess).
pub type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// How a long-running engine call may be stopped from outside.
///
/// Every request carries one: the server fills in `cancel` for jobs the
/// user can cancel, and the default timeout catches runtimes that hang
/// without saying so.
#[derive(Clone)]
pub struct RunControl {
    /// True once the requesting job was cancelled.
    pub cancel: Option<CancelCheck>,
    /// Kill a subprocess that has run this long; `None` waits forever.
    pub timeout: Option<Duration>,
}

impl Default for RunControl {
    fn default() -> Self {
        Self {
            cancel: None,
            timeout: Some(DEFAULT_SUBPROCESS_TIMEOUT),
        }
    }
}

impl RunControl {
    pub fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|check| check())
    }
}

/// How [`wait_controlled`] ended.
pub enum Ended {
    Exited(ExitStatus),
    Cancelled,
    TimedOut(Duration),
}

impl Ended {
    /// The error a killed child should be reported as; `None` for a normal
    /// exit, whose status the caller handles as usual.
    pub fn stopped(&self, label: &str) -> Option<CoreError> {
        match self {
            Self::Exited(_) => None,
            Self::Cancelled => Some(CoreError::Synth(format!("{label} was cancelled"))),
            Self::TimedOut(limit) => Some(CoreError::Synth(format!(
                "{label} timed out after {}s and was stopped",
                limit.as_secs()
            ))),
        }
    }
}

/// Kill `child` and every process it started.
///
/// A cancelled installer is usually a shell whose `curl` or `python`
/// children would otherwise keep downloading. On Windows `taskkill /T`
/// walks the process tree. On Unix the group kill reaches the children of
/// a child spawned with `CommandExt::process_group(0)`; for children that
/// were not made group leaders only the direct kill applies.
pub fn kill_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console(&mut cmd);
        let _ = cmd.status();
    }
    #[cfg(unix)]
    {
        // A process group id is the pid of its leader, so `-pid` can only
        // name this child's group.
        let _ = Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// Wait for `child`, killing it when the request is cancelled or runs past
/// its timeout. The caller must take the pipes it wants to drain first, so
/// reader threads see EOF once the process is gone.
pub fn wait_controlled(child: &mut Child, control: &RunControl) -> io::Result<Ended> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Ended::Exited(status));
        }
        if control.cancelled() {
            kill_tree(child);
            let _ = child.wait();
            return Ok(Ended::Cancelled);
        }
        if let Some(limit) = control.timeout {
            if started.elapsed() >= limit {
                kill_tree(child);
                let _ = child.wait();
                return Ok(Ended::TimedOut(limit));
            }
        }
        std::thread::sleep(POLL);
    }
}

/// A per-request temporary directory that is deleted when dropped.
///
/// Synthesis calls write reference/input WAVs here before starting a child
/// process. The guard makes every return path clean up: spawn failure,
/// cancellation, non-zero exit, and unreadable or corrupt output.
pub struct TempDir(PathBuf);

impl TempDir {
    /// Create a uniquely named directory under the system temp dir.
    pub fn create(prefix: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "{prefix}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A file path inside the directory.
    pub fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// Spawn a command that would outlive the test unless it is killed.
    #[cfg(unix)]
    fn sleeper() -> Child {
        Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep")
    }

    #[cfg(windows)]
    fn sleeper() -> Child {
        Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >NUL"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn ping")
    }

    #[test]
    fn a_hung_child_is_killed_when_the_request_is_cancelled() {
        let mut child = sleeper();
        // The job's cancel flag goes true shortly after the call starts.
        let started = Instant::now();
        let control = RunControl {
            cancel: Some(Arc::new(move || {
                started.elapsed() > Duration::from_millis(150)
            })),
            timeout: None,
        };
        let ended = wait_controlled(&mut child, &control).expect("wait");
        assert!(
            matches!(&ended, Ended::Cancelled),
            "the cancel check must stop the child"
        );
        assert!(ended.stopped("test").is_some());
    }

    #[test]
    fn a_hung_child_is_killed_at_the_deadline() {
        let mut child = sleeper();
        let control = RunControl {
            cancel: None,
            timeout: Some(Duration::from_millis(150)),
        };
        let ended = wait_controlled(&mut child, &control).expect("wait");
        assert!(
            matches!(&ended, Ended::TimedOut(_)),
            "the deadline must stop the child"
        );
        assert!(ended
            .stopped("test")
            .expect("error")
            .to_string()
            .contains("timed out"));
    }

    #[test]
    fn a_temp_dir_is_removed_when_the_guard_drops() {
        let path;
        {
            let tmp = TempDir::create("laverock-test-temp").expect("create");
            path = tmp.join("reference.wav");
            std::fs::write(&path, b"RIFF").expect("write");
            assert!(path.is_file());
        }
        assert!(
            !path.exists(),
            "drop must remove the directory and its files"
        );
    }

    #[test]
    fn a_finished_child_reports_its_status() {
        let mut cmd = Command::new(if cfg!(windows) { "cmd" } else { "true" });
        if cfg!(windows) {
            cmd.args(["/C", "exit 0"]);
        }
        let mut child = cmd
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn");
        let control = RunControl {
            cancel: None,
            timeout: Some(Duration::from_secs(10)),
        };
        match wait_controlled(&mut child, &control).expect("wait") {
            Ended::Exited(status) => assert!(status.success()),
            _ => panic!("the child exits on its own"),
        }
    }
}
