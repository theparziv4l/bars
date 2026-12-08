mod common;

use rustabars::exec::spawn::{SpawnResult, SpawnSpec, run, run_sync};
use std::path::Path;
use std::time::{Duration, Instant};
use tokio::sync::watch;

fn spec(command: &str, timeout_secs: u64) -> SpawnSpec {
    SpawnSpec {
        command: command.into(),
        cwd: None,
        stdin: None,
        timeout: Duration::from_secs(timeout_secs),
    }
}

/// Runs to completion, returning the result and every streamed (is_stderr, line).
async fn go(s: SpawnSpec) -> (SpawnResult, Vec<(bool, String)>) {
    let (_tx, rx) = watch::channel(false);
    let mut lines = Vec::new();
    let r = run(s, |e, l| lines.push((e, l.to_string())), rx).await.unwrap();
    (r, lines)
}

/// True once the process no longer exists (a zombie counts as gone).
fn gone(pid: i32) -> bool {
    for _ in 0..40 {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => return true,
            Ok(s) if s.rsplit(')').next().is_some_and(|t| t.trim_start().starts_with('Z')) => {
                return true;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    false
}

fn read_pid(path: &Path) -> i32 {
    for _ in 0..40 {
        if let Ok(s) = std::fs::read_to_string(path)
            && let Ok(p) = s.trim().parse()
        {
            return p;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no pid in {}", path.display());
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_streams_lines_in_order() {
    let (r, lines) = go(spec("echo a; echo b; echo c", 10)).await;
    let got: Vec<_> = lines.iter().map(|(e, l)| (*e, l.as_str())).collect();
    assert_eq!(got, [(false, "a"), (false, "b"), (false, "c")]);
    assert_eq!(r.stdout, "a\nb\nc\n");
    assert_eq!(r.stderr, "");
    assert_eq!(r.exit_code, Some(0));
    assert!(!r.timed_out && !r.cancelled);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_stderr_flag_crlf_and_ansi() {
    let (r, lines) = go(spec(r"printf 'x\r\n\033[31mred\033[0m\n' ; echo warn >&2; exit 3", 10)).await;
    assert_eq!(r.stdout, "x\n\x1b[31mred\x1b[0m\n");
    assert_eq!(r.stderr, "warn\n");
    assert_eq!(r.exit_code, Some(3));
    assert!(lines.contains(&(true, "warn".to_string())));
    assert!(lines.contains(&(false, "x".to_string())));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_stdin_text() {
    let mut s = spec("cat", 10);
    s.stdin = Some("a\nb\n".into());
    let (r, _) = go(s).await;
    assert_eq!(r.stdout, "a\nb\n");
    assert_eq!(r.exit_code, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_large_stdin_no_deadlock() {
    let mut s = spec("cat", 10);
    s.stdin = Some(format!("{}\n", "y".repeat(99)).repeat(5000));
    let (r, lines) = go(s).await;
    assert_eq!(lines.len(), 5000);
    assert_eq!(r.stdout.len(), 500_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_stdin_is_devnull_by_default() {
    let (r, _) = go(spec("cat; echo done", 5)).await;
    assert_eq!(r.stdout, "done\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_cwd_and_missing_cwd() {
    let dir = common::tmp("cwd");
    let mut s = spec("pwd", 10);
    s.cwd = Some(dir.clone());
    let (r, _) = go(s).await;
    assert_eq!(r.stdout.trim_end(), dir.canonicalize().unwrap().to_str().unwrap());

    let mut s = spec("echo hi", 10);
    s.cwd = Some("/nonexistent/dir/xyz".into());
    let (r, lines) = go(s).await;
    assert_eq!(r.exit_code, Some(-1));
    assert_eq!(r.stdout, "");
    assert!(r.stderr.starts_with("[Spawn failed] "), "{}", r.stderr);
    assert_eq!(r.stderr.matches('\n').count(), 1);
    assert!(lines[0].0);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_timeout_kills_group() {
    let dir = common::tmp("timeout");
    let pidfile = dir.join("pid");
    let cmd = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
    let t0 = Instant::now();
    let (r, lines) = go(spec(&cmd, 1)).await;
    assert!(r.timed_out && !r.cancelled);
    assert_eq!(r.exit_code, Some(-1));
    assert_eq!(r.stderr, "[Timeout] Command exceeded 1 seconds\n");
    assert_eq!(lines.last().unwrap(), &(true, "[Timeout] Command exceeded 1 seconds".to_string()));
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(gone(read_pid(&pidfile)), "child sleep survived");
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_cancel_term_then_kill() {
    let dir = common::tmp("cancel");
    let pidfile = dir.join("pid");
    // The shell and its sleeps ignore SIGTERM, only SIGKILL stops them.
    let cmd = format!("trap '' TERM; echo $$ > {}; while :; do sleep 1; done", pidfile.display());
    let (tx, rx) = watch::channel(false);
    let task = tokio::spawn(async move { run(spec(&cmd, 60), |_, _| {}, rx).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t0 = Instant::now();
    tx.send(true).unwrap();
    let r = task.await.unwrap();
    let took = t0.elapsed();
    assert!(r.cancelled && !r.timed_out);
    assert_eq!(r.exit_code, Some(-9));
    assert!(took >= Duration::from_secs(4), "killed too early: {took:?}");
    assert!(took < Duration::from_secs(6), "killed too late: {took:?}");
    assert!(gone(read_pid(&pidfile)));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_cancel_term_is_enough_for_normal_commands() {
    let (tx, rx) = watch::channel(false);
    let t0 = Instant::now();
    let task = tokio::spawn(async move { run(spec("echo up; sleep 30", 60), |_, _| {}, rx).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(300)).await;
    tx.send(true).unwrap();
    let r = task.await.unwrap();
    assert!(r.cancelled);
    assert_eq!(r.exit_code, Some(-15));
    assert_eq!(r.stdout, "up\n");
    assert!(t0.elapsed() < Duration::from_secs(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_cancelled_before_start_never_runs() {
    let dir = common::tmp("precancel");
    let marker = dir.join("ran");
    let (_tx, rx) = watch::channel(true);
    let r = run(spec(&format!("touch {}", marker.display()), 10), |_, _| {}, rx).await.unwrap();
    assert!(r.cancelled);
    assert!(!marker.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_dropping_run_kills_group() {
    let dir = common::tmp("drop");
    let pidfile = dir.join("pid");
    let cmd = format!("echo $$ > {}; sleep 30", pidfile.display());
    let (_tx, rx) = watch::channel(false);
    let task = tokio::spawn(async move { run(spec(&cmd, 60), |_, _| {}, rx).await });
    let pid = read_pid(&pidfile);
    task.abort();
    assert!(gone(pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_background_child_holding_pipes_does_not_hang() {
    let t0 = Instant::now();
    let (r, _) = go(spec("sleep 30 & echo hi", 10)).await;
    assert_eq!(r.stdout, "hi\n");
    assert_eq!(r.exit_code, Some(0));
    assert!(!r.timed_out);
    assert!(t0.elapsed() < Duration::from_secs(8));
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_large_output_5mb() {
    let n: usize = 5 * 1024 * 1024;
    // Many 99-byte lines (last one unterminated).
    let (r, lines) = go(spec(&format!("head -c {n} /dev/zero | tr '\\0' a | fold -w 99"), 30)).await;
    assert_eq!(lines.len(), n.div_ceil(99));
    assert_eq!(r.stdout.len(), n + n.div_ceil(99));
    // One single 5 MB line.
    let (r, lines) = go(spec(&format!("head -c {n} /dev/zero | tr '\\0' x"), 30)).await;
    assert_eq!(lines.len(), 1);
    assert_eq!(r.stdout.len(), n + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_overlong_line_is_dropped() {
    let (r, lines) = go(spec("head -c 17825792 /dev/zero | tr '\\0' x; echo; echo after", 30)).await;
    assert_eq!(r.stdout, "after\n");
    assert_eq!(r.stderr, "[line exceeded 16777216 bytes, dropped]\n");
    assert_eq!(lines.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn spawn_non_utf8_lossy() {
    let (r, _) = go(spec(r"printf 'a\377b\n'", 10)).await;
    assert_eq!(r.stdout, "a\u{FFFD}b\n");
}

#[tokio::test(flavor = "multi_thread")]
async fn timeout_status_not_from_stderr_text() {
    let (r, _) = go(spec("echo '[Timeout] Command exceeded 5 seconds' >&2", 10)).await;
    assert!(!r.timed_out);
    assert_eq!(r.exit_code, Some(0));
    assert!(r.stderr.contains("[Timeout]"));
}

#[test]
fn run_sync_joins_lines_without_trailing_newline() {
    let r = run_sync("echo a; echo b; echo err >&2", None, None, Duration::from_secs(10)).unwrap();
    assert_eq!((r.stdout.as_str(), r.stderr.as_str()), ("a\nb", "err"));
    assert_eq!(r.exit_code, Some(0));
}

#[test]
fn run_sync_stdin_cwd_and_timeout() {
    let r = run_sync("cat", Some("hi\n"), None, Duration::from_secs(10)).unwrap();
    assert_eq!(r.stdout, "hi");
    let dir = common::tmp("sync");
    let r = run_sync("pwd", None, Some(&dir), Duration::from_secs(10)).unwrap();
    assert_eq!(r.stdout, dir.canonicalize().unwrap().to_str().unwrap());
    let r = run_sync("sleep 30", None, None, Duration::from_secs(1)).unwrap();
    assert!(r.timed_out);
    assert_eq!(r.exit_code, Some(-1));
}

#[tokio::test(flavor = "multi_thread")]
async fn run_sync_works_inside_a_runtime() {
    let r = tokio::task::spawn_blocking(|| run_sync("echo x", None, None, Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r.stdout, "x");
}
