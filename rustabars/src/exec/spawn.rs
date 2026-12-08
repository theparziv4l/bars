//! Process spawning: sh -c, process group, streaming, timeout, kill. Owned by Task 23.
//!
//! Replaces the Python host_agent. A command runs as `sh -c` in its own process group so
//! timeout and cancel can signal the shell and every child it started.

use anyhow::{Result, anyhow};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};

/// Seconds between SIGTERM and SIGKILL, and between SIGKILL and giving up on the pipes.
const KILL_GRACE: Duration = Duration::from_secs(5);
/// Lines longer than this are dropped (same limit as the Python agent).
const LINE_LIMIT: usize = 16 * 1024 * 1024;

pub struct SpawnSpec {
    pub command: String,
    pub cwd: Option<PathBuf>,
    pub stdin: Option<String>,
    pub timeout: Duration,
}

/// `stdout` and `stderr` hold every line followed by `\n`.
#[derive(Debug, Default, Clone)]
pub struct SpawnResult {
    /// Shell exit code, negative signal number if killed, -1 on timeout or spawn failure.
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl SpawnResult {
    fn push(&mut self, is_stderr: bool, line: &str) {
        let buf = if is_stderr { &mut self.stderr } else { &mut self.stdout };
        buf.push_str(line);
        buf.push('\n');
    }
}

fn killpg(pgid: i32, sig: i32) {
    // ESRCH (group already gone) is the expected outcome after a clean exit; ignore it.
    unsafe { libc::killpg(pgid, sig) };
}

/// SIGTERMs the group when dropped before `disarm`, then SIGKILLs it after the grace period,
/// so aborting the run task kills the command like the Python agent did on disconnect.
struct GroupGuard {
    pgid: i32,
    armed: bool,
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        killpg(self.pgid, libc::SIGTERM);
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let pgid = self.pgid;
            rt.spawn(async move {
                sleep(KILL_GRACE).await;
                killpg(pgid, libc::SIGKILL);
            });
        }
    }
}

/// Reads `r` line by line into `tx` as `(is_stderr, line)`. Trailing `\r` is stripped,
/// invalid UTF-8 is replaced, over-long lines are replaced by a stderr notice.
async fn pump(r: impl AsyncRead + Unpin, is_stderr: bool, tx: mpsc::Sender<(bool, String)>) {
    let mut r = BufReader::new(r);
    let mut buf: Vec<u8> = Vec::new();
    let mut dropping = false;
    let notice = format!("[line exceeded {LINE_LIMIT} bytes, dropped]");
    loop {
        let chunk = match r.fill_buf().await {
            Ok(c) if !c.is_empty() => c,
            _ => break,
        };
        let nl = chunk.iter().position(|&b| b == b'\n');
        let used = nl.map_or(chunk.len(), |i| i + 1);
        if !dropping {
            buf.extend_from_slice(&chunk[..nl.unwrap_or(used)]);
            if buf.len() > LINE_LIMIT {
                dropping = true;
                buf = Vec::new();
            }
        }
        r.consume(used);
        if nl.is_some() {
            let msg = if dropping {
                dropping = false;
                (true, notice.clone())
            } else {
                (is_stderr, take_line(&mut buf))
            };
            if tx.send(msg).await.is_err() {
                return;
            }
        }
    }
    // Final line without a newline.
    let msg = if dropping {
        Some((true, notice))
    } else if !buf.is_empty() {
        Some((is_stderr, take_line(&mut buf)))
    } else {
        None
    };
    if let Some(m) = msg {
        let _ = tx.send(m).await;
    }
}

fn take_line(buf: &mut Vec<u8>) -> String {
    // Python rstrip("\r\n"): every trailing \r goes, embedded ones stay.
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    let s = String::from_utf8_lossy(buf).into_owned();
    buf.clear();
    s
}

async fn at(t: Option<Instant>) {
    match t {
        Some(t) => sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// Runs `spec.command` with `sh -c`, calling `on_line(is_stderr, line)` (no trailing newline)
/// for each output line in arrival order. Sending `true` on `cancel` sends SIGTERM to the
/// process group, SIGKILL after 5 s; the same happens when `spec.timeout` expires, which
/// also appends `[Timeout] Command exceeded N seconds` to stderr and reports exit code -1.
/// If the shell exits but a background child keeps the pipes open, the group is SIGKILLed
/// after 5 s. Dropping the future terminates the group.
pub async fn run(
    spec: SpawnSpec,
    mut on_line: impl FnMut(bool, &str) + Send,
    mut cancel: watch::Receiver<bool>,
) -> Result<SpawnResult> {
    let mut res = SpawnResult::default();
    if *cancel.borrow_and_update() {
        res.cancelled = true;
        return Ok(res);
    }

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        .arg(&spec.command)
        .process_group(0)
        .stdin(if spec.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // An empty cwd means "the current directory", like Python's falsy `cwd or None`.
    if let Some(dir) = spec.cwd.as_ref().filter(|d| !d.as_os_str().is_empty()) {
        cmd.current_dir(dir);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let msg = format!("[Spawn failed] {e}").replace('\n', " ");
            on_line(true, &msg);
            res.push(true, &msg);
            res.exit_code = Some(-1);
            return Ok(res);
        }
    };
    let pgid = child.id().ok_or_else(|| anyhow!("child has no pid"))? as i32;
    let mut guard = GroupGuard { pgid, armed: true };

    // A large stdin write blocks until the command reads, so it runs beside the output drain.
    let stdin_task = match (child.stdin.take(), spec.stdin) {
        (Some(mut pipe), Some(text)) => Some(tokio::spawn(async move {
            // The command may exit without reading everything; that is not an error.
            let _ = pipe.write_all(text.as_bytes()).await;
        })),
        _ => None,
    };

    let (tx, mut rx) = mpsc::channel::<(bool, String)>(256);
    let readers = [
        tokio::spawn(pump(child.stdout.take().expect("piped"), false, tx.clone())),
        tokio::spawn(pump(child.stderr.take().expect("piped"), true, tx)),
    ];

    let timeout = sleep(spec.timeout);
    tokio::pin!(timeout);
    let mut exit = None;
    let mut pipes_done = false;
    let mut cancel_closed = false;
    let mut signalled = false;
    let mut killed = false;
    let mut kill_at: Option<Instant> = None;
    let mut give_up_at: Option<Instant> = None;

    while !(pipes_done && exit.is_some()) {
        tokio::select! {
            msg = rx.recv(), if !pipes_done => match msg {
                Some((is_stderr, line)) => {
                    on_line(is_stderr, &line);
                    res.push(is_stderr, &line);
                }
                None => pipes_done = true,
            },
            status = child.wait(), if exit.is_none() => {
                exit = Some(status?);
                // Background children may still hold the pipes: bound the drain.
                kill_at.get_or_insert(Instant::now() + KILL_GRACE);
            }
            _ = &mut timeout, if exit.is_none() && !signalled => {
                res.timed_out = true;
                signalled = true;
                killpg(pgid, libc::SIGTERM);
                kill_at = Some(Instant::now() + KILL_GRACE);
            }
            changed = cancel.changed(), if !signalled && !cancel_closed => match changed {
                Ok(()) if *cancel.borrow_and_update() => {
                    res.cancelled = true;
                    signalled = true;
                    killpg(pgid, libc::SIGTERM);
                    kill_at = Some(Instant::now() + KILL_GRACE);
                }
                Ok(()) => {}
                Err(_) => cancel_closed = true,
            },
            _ = at(kill_at), if !killed => {
                killed = true;
                killpg(pgid, libc::SIGKILL);
                give_up_at = Some(Instant::now() + KILL_GRACE);
            }
            _ = at(give_up_at) => break,
        }
    }

    for r in &readers {
        r.abort();
    }
    if let Some(t) = stdin_task {
        t.abort();
    }
    while let Ok((is_stderr, line)) = rx.try_recv() {
        on_line(is_stderr, &line);
        res.push(is_stderr, &line);
    }
    guard.armed = false;
    if exit.is_none() {
        // Gave up on the pipes while the shell was somehow still alive.
        killpg(pgid, libc::SIGKILL);
        exit = tokio::time::timeout(KILL_GRACE, child.wait()).await.ok().and_then(Result::ok);
    }

    if res.timed_out {
        let msg = format!("[Timeout] Command exceeded {} seconds", spec.timeout.as_secs());
        on_line(true, &msg);
        res.push(true, &msg);
        res.exit_code = Some(-1);
    } else {
        res.exit_code = exit.and_then(|s| s.code().or_else(|| s.signal().map(|n| -n)));
    }
    Ok(res)
}

/// Blocking run to completion with no streaming, for `cmd:` extractors and small shell helpers.
/// Lines are joined with `\n` without a trailing newline, like the Python `execute_sync`.
/// Safe to call from any thread, including runtime workers (it uses its own runtime thread).
pub fn run_sync(
    command: &str,
    stdin: Option<&str>,
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<SpawnResult> {
    let spec = SpawnSpec {
        command: command.to_string(),
        cwd: cwd.map(Path::to_path_buf),
        stdin: stdin.map(str::to_string),
        timeout,
    };
    let mut res = std::thread::scope(|s| {
        s.spawn(|| -> Result<SpawnResult> {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let (_tx, rx) = watch::channel(false);
            rt.block_on(run(spec, |_, _| {}, rx))
        })
        .join()
        .map_err(|_| anyhow!("run_sync thread panicked"))?
    })?;
    for buf in [&mut res.stdout, &mut res.stderr] {
        if buf.ends_with('\n') {
            buf.pop();
        }
    }
    Ok(res)
}
