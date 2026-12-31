//! Work on the mail of all tasks: the cleanup, its log and the lists.

use crate::{Result, cli, mail, optional, process};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, DirEntry, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const KEEP_READ: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const KEEP_UNREAD: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Serialize, Deserialize, Default)]
struct Event {
    id: String,
    event: String,
    at: u128,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    task: String,
}

fn state() -> Result<PathBuf> {
    Ok(process::home()?.join(".local/state/herdr-shepherd"))
}

pub fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis())
}

pub fn ago(time: u128) -> String {
    if time == 0 {
        return "never".into();
    }
    let seconds = now().saturating_sub(time) / 1000;
    match seconds {
        0..120 => format!("{seconds} s ago"),
        120..7200 => format!("{} min ago", seconds / 60),
        7200..172_800 => format!("{} h ago", seconds / 3600),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

fn folders_in(path: &Path) -> Vec<(String, PathBuf)> {
    fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, entry.path())))
        .filter(|(name, _)| cli::task_name(name).is_ok())
        .collect()
}

/// The mailbox folders of all tasks, with the kept folders of closed teams.
fn mailboxes() -> Result<Vec<(String, PathBuf)>> {
    let state = state()?;
    let mut found = folders_in(&state.join("mail"));
    for (task, path) in folders_in(&state.join("closed")) {
        let copies = folders_in(&path).into_iter();
        found.extend(copies.map(|(_, copy)| (task.clone(), copy)));
    }
    found.sort();
    Ok(found)
}

/// A message file by its name: the ID and whether an agent read it.
fn message_file(entry: &DirEntry) -> Option<(String, bool)> {
    let name = entry.file_name().into_string().ok()?;
    let id = name.strip_suffix(".md")?;
    Some(match id.strip_suffix(".read") {
        Some(id) => (id.to_owned(), true),
        None => (id.to_owned(), false),
    })
}

/// The sender and the receiver in the first two lines of a message.
pub fn header(text: &str) -> (&str, &str) {
    let mut lines = text.lines();
    let mut value = |key| lines.next().unwrap_or("").trim_start_matches(key);
    (value("From: "), value("To: "))
}

fn older(path: &Path, limit: Duration) -> bool {
    path.metadata()
        .and_then(|data| data.modified())
        .is_ok_and(|time| time.elapsed().unwrap_or_default() > limit)
}

fn append(file: &str, event: &Event) -> Result<()> {
    let folder = state()?.join("log");
    fs::create_dir_all(&folder)?;
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    // One write, because other processes append too.
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.join(file))?
        .write_all(&line)?;
    Ok(())
}

/// Move the mailbox of an ended team away. Returns the new folder.
pub fn archive(task: &str) -> Result<Option<PathBuf>> {
    cli::task_name(task)?;
    let state = state()?;
    let mailbox = state.join("mail").join(task);
    if !fs::read_dir(&mailbox).is_ok_and(|mut entries| entries.next().is_some()) {
        return Ok(None);
    }
    let folder = state.join("closed").join(task);
    fs::create_dir_all(&folder)?;
    let copy = folder.join(now().to_string());
    fs::rename(mailbox, &copy)?;
    Ok(Some(copy))
}

/// The time in a message ID.
fn sent_at(id: &str) -> u128 {
    id.trim_start_matches('m')
        .split('-')
        .next()
        .and_then(|time| time.parse().ok())
        .unwrap_or(0)
}

/// List unread mail that no live agent can receive.
pub fn unread() -> Result<()> {
    let agents = mail::agents()?;
    let closed = state()?.join("closed");
    let mut lines = Vec::new();
    for (task, folder) in mailboxes()? {
        for entry in fs::read_dir(&folder)?.flatten() {
            let Some((id, false)) = message_file(&entry) else {
                continue;
            };
            let Ok(text) = fs::read(entry.path()) else {
                continue;
            };
            let text = String::from_utf8_lossy(&text);
            let (from, to) = header(&text);
            // A new team can reuse the names, but not the closed mailbox.
            if !folder.starts_with(&closed)
                && agents.iter().any(|agent| optional(agent, "name") == to)
            {
                continue;
            }
            let time = sent_at(&id);
            lines.push((
                time,
                format!(
                    "{id}  From: {from}  To: {to}  Task: {task}  Sent: {}\n    {}",
                    ago(time),
                    entry.path().display()
                ),
            ));
        }
    }
    lines.sort();
    for (_, line) in &lines {
        println!("{line}");
    }
    println!("{} unread message(s) have no live receiver.", lines.len());
    Ok(())
}

fn marker() -> Result<PathBuf> {
    Ok(state()?.join("cleaned"))
}

/// Permit the daily cleanup on a new installation, which has no old mail.
pub fn first_use() -> Result<()> {
    let state = state()?;
    if !state.join("mail").exists() {
        fs::create_dir_all(state)?;
        fs::write(marker()?, "")?;
    }
    Ok(())
}

/// Start the daily cleanup in the background, so a send does not wait for it.
/// Old mail from before the first `--clean` stays until the user runs it.
pub fn clean_daily() -> Result<()> {
    let marker = marker()?;
    if !older(&marker, DAY) {
        return Ok(());
    }
    // First the marker, so a second send starts no second cleanup.
    fs::write(marker, "")?;
    Command::new(env::current_exe()?)
        .arg("--clean")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// Delete the old messages of all tasks. An unread message leaves a log line.
pub fn clean(dry: bool) -> Result<()> {
    let (mut read, mut unread, mut kept) = (0, 0, 0);
    let mailboxes = mailboxes()?;
    for (task, folder) in &mailboxes {
        // Agents move files during the scan, so a missing one is no error.
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        let entries: Vec<_> = entries.flatten().collect();
        // A folder that an agent just made is empty too.
        if !dry && entries.is_empty() && older(folder, DAY) {
            let _ = fs::remove_dir(folder);
        }
        for entry in entries {
            let Some((id, was_read)) = message_file(&entry) else {
                continue;
            };
            let path = entry.path();
            if !older(&path, if was_read { KEEP_READ } else { KEEP_UNREAD }) {
                kept += 1;
                continue;
            }
            if !was_read {
                let Ok(text) = fs::read(&path) else {
                    continue;
                };
                unread += 1;
                if !dry {
                    let text = String::from_utf8_lossy(&text);
                    let (from, to) = header(&text);
                    append(
                        "deleted.jsonl",
                        &Event {
                            id,
                            event: "deleted unread".into(),
                            at: now(),
                            from: from.into(),
                            to: to.into(),
                            task: task.clone(),
                        },
                    )?;
                }
            } else {
                read += 1;
            }
            if !dry
                && let Err(error) = fs::remove_file(path)
                && error.kind() != ErrorKind::NotFound
            {
                return Err(error.into());
            }
        }
    }
    println!(
        "{} {read} read message(s) older than 7 days and {unread} unread message(s) older than \
         30 days, from {} mailbox(es). {kept} message(s) stay.",
        if dry {
            "Dry run. This would delete"
        } else {
            "Deleted"
        },
        mailboxes.len()
    );
    if !dry {
        fs::create_dir_all(state()?)?;
        fs::write(marker()?, "")?;
        if unread > 0 {
            println!(
                "Each unread message has a line in {}.",
                state()?.join("log/deleted.jsonl").display()
            );
        }
    } else if !marker()?.exists() {
        println!("The daily cleanup is off until you run: herdr-shepherd --clean");
    }
    Ok(())
}
