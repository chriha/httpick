//! Runs a response through a shell command, such as `jq .items`.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// More output than this is cut off. It would only make the interface slow.
const LIMIT: u64 = 10_000_000;

/// Returns what the command writes, or what went wrong. Ends the command if `cancel` is set.
pub fn run(command: &str, folder: &Path, input: &[u8], cancel: &AtomicBool) -> Result<String, String> {
    let failed = |error: std::io::Error| format!("Could not run the command: {error}");
    let mut child = Command::new("sh")
        .args(["-c", command])
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own group, to end everything the shell started, and to keep it from reading the terminal.
        .process_group(0)
        .spawn()
        .map_err(failed)?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (status, (output, cut), (error, _)) = std::thread::scope(|scope| {
        scope.spawn(move || {
            // Commands such as `head` stop reading early.
            let _ = stdin.map(|mut stdin| stdin.write_all(input));
        });
        let output = scope.spawn(move || read(stdout));
        let error = scope.spawn(move || read(stderr));
        let status = loop {
            match child.try_wait() {
                Ok(None) if !cancel.load(Ordering::Relaxed) => std::thread::sleep(Duration::from_millis(5)),
                Ok(status) => break Ok(status),
                Err(error) => break Err(error),
            }
        };
        // What it left in the background would keep the output open.
        let end = format!("kill -s KILL -- -{}", child.id());
        let kill = || Command::new("sh").args(["-c", &end]).stdin(Stdio::null()).stderr(Stdio::null()).status();
        let _ = kill();
        let _ = child.wait();
        // Again, for what the shell was just starting: the first one can miss it.
        let _ = kill();
        (status, output.join().unwrap_or_default(), error.join().unwrap_or_default())
    });
    let Some(status) = status.map_err(failed)? else { return Err("Canceled".into()) };
    if cut {
        return Ok(output + "\n… cut off here");
    }
    if status.success() {
        return Ok(output);
    }
    let parts = [error.trim(), output.trim(), &format!("The command ended with {status}.")].map(str::to_owned);
    Err(parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join("\n\n"))
}

/// Also returns whether there was more.
fn read(from: Option<impl Read>) -> (String, bool) {
    let mut bytes = Vec::new();
    let _ = from.map(|from| from.take(LIMIT).read_to_end(&mut bytes));
    (String::from_utf8_lossy(&bytes).into_owned(), bytes.len() as u64 == LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn runs_commands() {
        let run = |command: &str, input: &[u8]| super::run(command, Path::new("/"), input, &AtomicBool::new(false));
        assert_eq!(run("tr a b | cat; pwd", b"banana"), Ok("bbnbnb/\n".into()));
        // More than fits in a pipe, both ways, and a command that does not read it all.
        let long = vec![b'x'; 1_000_000];
        assert_eq!(run("cat", &long).unwrap().len(), long.len());
        assert_eq!(run("head -c 3", &long), Ok("xxx".into()));
        let error = run("echo out; echo no >&2; exit 3", b"").unwrap_err();
        assert!(error.starts_with("no\n\nout\n\n") && error.contains('3'), "{error}");
        assert!(run("yes", b"").unwrap().ends_with("cut off here"));

        let started = Instant::now();
        assert_eq!(run("sleep 30 & echo done", b""), Ok("done\n".into()));
        // Often, as it matters what the shell is just starting.
        for _ in 0..100 {
            let canceled = super::run("sleep 30 | cat", Path::new("/"), b"", &AtomicBool::new(true));
            assert_eq!(canceled, Err("Canceled".into()));
            assert!(started.elapsed() < Duration::from_secs(10));
        }
    }
}
