//! The bridge as a user service: launchd on macOS, systemd on Linux.

use crate::{Result, bridge, process};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};

const MAC: bool = cfg!(target_os = "macos");
const LABEL: &str = "herdr-shepherd.bridge";
const UNIT: &str = "herdr-shepherd-bridge.service";
const LIMIT: Duration = Duration::from_secs(20);

fn file() -> Result<PathBuf> {
    let home = process::home()?;
    Ok(if MAC {
        home.join("Library/LaunchAgents")
            .join(format!("{LABEL}.plist"))
    } else {
        home.join(".config/systemd/user").join(UNIT)
    })
}

/// Run the service manager. Returns success and its output.
fn manager(args: &[&str]) -> Result<(bool, String)> {
    let mut command = Command::new(if MAC { "launchctl" } else { "systemctl" });
    if !MAC {
        command.arg("--user");
    }
    let output = process::output(command.args(args), LIMIT)?;
    let text = [output.stdout, output.stderr].concat();
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&text).trim().to_owned(),
    ))
}

fn require(args: &[&str]) -> Result<()> {
    match manager(args)? {
        (true, _) => Ok(()),
        (false, text) => Err(format!("The service manager refused {}: {text}", args[0]).into()),
    }
}

fn domain() -> String {
    // SAFETY: getuid has no preconditions.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn running() -> Result<bool> {
    Ok(if MAC {
        let (loaded, text) = manager(&["print", &format!("{}/{LABEL}", domain())])?;
        loaded && text.lines().any(|line| line.trim() == "state = running")
    } else {
        manager(&["is-active", "--quiet", UNIT])?.0
    })
}

/// The socket path of an SSH agent that changes at each login or connection.
fn temporary_socket(path: &str) -> bool {
    ["/tmp/", "/private/tmp/", "/var/folders/", "/private/var/"]
        .iter()
        .any(|folder| path.starts_with(folder))
}

/// The service does not get the environment of the shell, so record it.
fn environment() -> Result<Vec<(&'static str, String)>> {
    let mut variables = vec![(
        "HOME",
        process::home()?
            .to_str()
            .ok_or("HOME must use UTF-8.")?
            .to_owned(),
    )];
    for name in ["PATH", "HERDR_SOCKET_PATH", "SSH_AUTH_SOCK"] {
        let Ok(value) = env::var(name) else { continue };
        if name == "SSH_AUTH_SOCK" && temporary_socket(&value) {
            // launchd gives its own agent socket to each job.
            if !(MAC && value.contains("/com.apple.launchd.")) {
                println!(
                    "Warning: the SSH agent socket {value} is temporary, so the service cannot use it. \
                     Set IdentityAgent or a key file for the machine in ~/.ssh/config."
                );
            }
            continue;
        }
        variables.push((name, value));
    }
    if variables
        .iter()
        .any(|(_, value)| value.chars().any(char::is_control))
    {
        return Err("An environment value contains a control character.".into());
    }
    Ok(variables)
}

fn xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn plist(program: &str, log: &str, variables: &[(&str, String)]) -> String {
    let variables: String = variables
        .iter()
        .map(|(name, value)| {
            format!(
                "    <key>{name}</key>\n    <string>{}</string>\n",
                xml(value)
            )
        })
        .collect();
    let (program, log) = (xml(program), xml(log));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{program}</string>
    <string>--bridge</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict>
{variables}  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#
    )
}

/// A quoted value of a unit file. systemd expands `%` in each value.
fn unit_value(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

fn unit(program: &str, variables: &[(&str, String)]) -> String {
    let variables: String = variables
        .iter()
        .map(|(name, value)| format!("Environment={}\n", unit_value(&format!("{name}={value}"))))
        .collect();
    format!(
        "[Unit]
Description=herdr-shepherd mail bridge
StartLimitIntervalSec=0

[Service]
ExecStart={} --bridge
{variables}Restart=always
RestartSec=10

[Install]
WantedBy=default.target
",
        unit_value(program).replace('$', "$$")
    )
}

fn stop(path: &Path) -> Result<()> {
    if MAC {
        // An error means that the service is not loaded.
        manager(&["bootout", &format!("{}/{LABEL}", domain())])?;
    } else if path.exists() {
        manager(&["disable", "--now", UNIT])?;
    }
    Ok(())
}

fn install() -> Result<()> {
    if !bridge::is_hub()? {
        return Err("The service runs on the hub only, and needs its bridge.yaml.".into());
    }
    let path = file()?;
    let program = env::current_exe()?.canonicalize()?;
    let program = program.to_str().ok_or("The command path must use UTF-8.")?;
    let log = bridge::log_path()?;
    let variables = environment()?;
    if !running()? && bridge::runs()? {
        return Err("A bridge already runs in a terminal. Stop it first.".into());
    }
    stop(&path)?;
    fs::create_dir_all(path.parent().ok_or("The service path has no parent.")?)?;
    fs::create_dir_all(log.parent().ok_or("The log path has no parent.")?)?;
    if MAC {
        let log = log.to_str().ok_or("The log path must use UTF-8.")?;
        fs::write(&path, plist(program, log, &variables))?;
        let target = path.to_str().ok_or("The service path must use UTF-8.")?;
        // launchd ends the old job after bootout returns.
        let mut tries = 0;
        while let Err(error) = require(&["bootstrap", &domain(), target]) {
            tries += 1;
            if tries == 20 {
                return Err(error);
            }
            thread::sleep(Duration::from_millis(500));
        }
    } else {
        fs::write(&path, unit(program, &variables))?;
        require(&["daemon-reload"])?;
        require(&["enable", UNIT])?;
        require(&["restart", UNIT])?;
    }
    println!("Installed the bridge service: {}", path.display());
    println!("It starts at each login, and again 10 seconds after a crash.");
    if !MAC {
        println!("To keep it after a logout, run: loginctl enable-linger");
    }
    Ok(())
}

fn remove() -> Result<()> {
    let path = file()?;
    stop(&path)?;
    if !path.exists() {
        println!("The bridge service is not installed.");
        return Ok(());
    }
    fs::remove_file(&path)?;
    if !MAC {
        require(&["daemon-reload"])?;
    }
    println!("Removed the bridge service. Queued mail stays in the outbox.");
    Ok(())
}

fn status() -> Result<()> {
    let path = file()?;
    if !path.exists() {
        return Err("The bridge service is not installed.".into());
    }
    let running = running()?;
    println!(
        "The bridge service {}. File: {}",
        if running { "runs" } else { "does not run" },
        path.display()
    );
    if MAC {
        println!("Log: {}", bridge::log_path()?.display());
    } else {
        println!("Log: journalctl --user -u {UNIT}");
    }
    bridge::status()?;
    if running {
        Ok(())
    } else {
        Err("The bridge service does not run.".into())
    }
}

pub fn run(command: &str) -> Result<()> {
    match command {
        "install" => install(),
        "remove" => remove(),
        "status" => status(),
        _ => Err("usage: herdr-shepherd --bridge-service install|remove|status".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_files_escape_values() {
        let variables = [("PATH", "/a&b/<c>:/d\"%h".to_owned())];
        assert!(plist("/x&y", "/log", &variables).contains("<string>/a&amp;b/&lt;c&gt;:/d\"%h"));
        let unit = unit("/x y/$z", &variables);
        assert!(unit.contains("ExecStart=\"/x y/$$z\" --bridge\n"), "{unit}");
        assert!(unit.contains("Environment=\"PATH=/a&b/<c>:/d\\\"%%h\"\n"));
    }

    #[test]
    fn a_login_socket_is_temporary() {
        assert!(temporary_socket(
            "/private/tmp/com.apple.launchd.x/Listeners"
        ));
        assert!(temporary_socket("/tmp/ssh-x/agent.1"));
        assert!(!temporary_socket("/run/user/1000/keyring/ssh"));
    }
}
