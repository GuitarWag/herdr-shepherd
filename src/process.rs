use crate::Result;
use serde_json::Value;
use std::{
    env,
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn available(program: &str) -> bool {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|directory| {
        let path = directory.join(program);
        path.is_file()
            && path
                .metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    })
}

pub fn output(command: &mut Command, timeout: Duration) -> Result<Output> {
    run_child(command, None, timeout, usize::MAX - 1)
}

pub fn output_with_input(
    command: &mut Command,
    input: Vec<u8>,
    timeout: Duration,
    limit: usize,
) -> Result<Output> {
    run_child(command, Some(input), timeout, limit)
}

fn run_child(
    command: &mut Command,
    input: Option<Vec<u8>>,
    timeout: Duration,
    limit: usize,
) -> Result<Output> {
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A thread, so a child that does not read cannot block the time limit.
        thread::spawn(move || stdin.write_all(&input));
    }
    let stdout = child
        .stdout
        .take()
        .ok_or("The child stdout pipe is missing.")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("The child stderr pipe is missing.")?;
    let read = move |stream: Box<dyn Read + Send>| {
        let mut bytes = Vec::new();
        stream
            .take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    };
    let stdout = thread::spawn(move || read(Box::new(stdout)));
    let stderr = thread::spawn(move || read(Box::new(stderr)));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) if stdout.is_finished() && stderr.is_finished() => break Ok(status),
            Ok(_) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            result => {
                // The process group includes children that can hold the output pipes open.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                break Err(match result {
                    Err(error) => error.to_string(),
                    _ => format!(
                        "The command timed out after {} seconds.",
                        timeout.as_secs_f64()
                    ),
                });
            }
        }
    };
    let stdout = stdout.join().map_err(|_| "The stdout reader failed.")??;
    let stderr = stderr.join().map_err(|_| "The stderr reader failed.")??;
    if stdout.len() > limit || stderr.len() > limit {
        return Err("The command output is too large.".into());
    }
    Ok(Output {
        status: status?,
        stdout,
        stderr,
    })
}

/// Whether standard input is not a terminal and has text.
/// shortcut: waits 1 s for the first text, raise it for slower writers.
pub fn piped_text() -> bool {
    use std::{io::IsTerminal, os::fd::AsRawFd};
    let input = std::io::stdin();
    if input.is_terminal() {
        return false;
    }
    let mut input = input.lock();
    let deadline = Instant::now() + Duration::from_secs(1);
    // A caller can keep the pipe open with no text, so a plain read could block.
    loop {
        let mut ready = libc::pollfd {
            fd: input.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let left = deadline.saturating_duration_since(Instant::now());
        // SAFETY: the pointer is valid for one entry during the call.
        if unsafe { libc::poll(&mut ready, 1, left.as_millis() as i32) } <= 0 {
            return false;
        }
        let mut bytes = [0; 1024];
        match input.read(&mut bytes) {
            Ok(0) | Err(_) => return false,
            Ok(count) if !bytes[..count].iter().all(u8::is_ascii_whitespace) => return true,
            Ok(_) => {}
        }
    }
}

pub fn herdr(args: &[&str]) -> Result<Value> {
    let response = output(Command::new("herdr").args(args), Duration::from_secs(10))
        .map_err(|error| format!("Check that the herdr server is running. {error}"))?;
    if !response.status.success() {
        return Err(format!(
            "Check that the herdr server is running. {}",
            String::from_utf8_lossy(&response.stderr).trim()
        )
        .into());
    }
    if response.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Value::Null);
    }
    let data: Value = serde_json::from_slice(&response.stdout)?;
    if let Some(error) = data.get("error") {
        return Err(error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("herdr returned an error.")
            .into());
    }
    data.get("result")
        .cloned()
        .ok_or_else(|| "The herdr response has no result.".into())
}

pub fn quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

pub fn shell_command(args: &[String]) -> String {
    args.iter()
        .map(|value| quote(value))
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn run(dry: bool, args: &[&str]) -> Result<()> {
    if dry {
        println!(
            "  herdr {}",
            args.iter()
                .map(|value| quote(value))
                .collect::<Vec<_>>()
                .join(" ")
        );
    } else {
        herdr(args)?;
    }
    Ok(())
}

pub fn home() -> Result<PathBuf> {
    env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "HOME is not set.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_arguments_preserve_literal_text() {
        for argument in [
            "",
            "a'b",
            "$(touch never)",
            "line\nnext",
            "path with spaces",
        ] {
            let result = output(
                Command::new("/bin/sh").args(["-c", &format!("printf %s {}", quote(argument))]),
                Duration::from_secs(1),
            )
            .unwrap();
            assert_eq!(String::from_utf8(result.stdout).unwrap(), argument);
        }
    }

    #[test]
    fn quote_empty_string_returns_empty_single_quotes() {
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn quote_safe_word_is_unquoted() {
        assert_eq!(quote("abc"), "abc");
    }

    #[test]
    fn quote_value_with_space_is_single_quoted() {
        assert_eq!(quote("a b"), "'a b'");
    }

    #[test]
    fn quote_value_with_single_quote_is_escaped() {
        assert_eq!(quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn timeout_stops_children_that_hold_output_pipes() {
        for script in ["sleep 10 & wait", "sleep 10 & exit 0"] {
            let start = Instant::now();
            let error = output(
                Command::new("/bin/sh").args(["-c", script]),
                Duration::from_millis(100),
            )
            .unwrap_err();
            assert!(error.to_string().contains("timed out"));
            assert!(start.elapsed() < Duration::from_secs(2));
        }
    }
}
