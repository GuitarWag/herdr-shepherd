//! Work on the mail of all tasks: the cleanup, its log and the lists.

use crate::{Result, bridge, cli, mail, optional, process};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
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
const KEEP_LOG: Duration = Duration::from_secs(90 * 24 * 60 * 60);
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
    /// The message that this message answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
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

pub fn older(path: &Path, limit: Duration) -> bool {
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

/// Record what happened to a message. A full disk must not stop the mail.
pub fn log(event: &str, id: &str, task: &str, from: &str, to: &str, reply_to: Option<&str>) {
    // One file for 30 days, so the cleanup deletes complete files.
    let file = format!("{}.jsonl", now() / (30 * DAY.as_millis()));
    let _ = append(
        &file,
        &Event {
            id: id.into(),
            event: event.into(),
            at: now(),
            from: from.into(),
            to: to.into(),
            task: task.into(),
            reply_to: reply_to.map(str::to_owned),
        },
    );
}

fn logs() -> Result<Vec<PathBuf>> {
    let mut paths: Vec<_> = fs::read_dir(state()?.join("log"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|end| end == "jsonl"))
        .collect();
    paths.sort();
    Ok(paths)
}

/// The log lines that contain a text. The text saves the parse of the others.
fn events(part: &str) -> Result<Vec<Event>> {
    let mut found = Vec::new();
    for path in logs()? {
        let text = fs::read(path)?;
        found.extend(
            String::from_utf8_lossy(&text)
                .lines()
                .filter(|line| line.contains(part))
                .filter_map(|line| serde_json::from_str::<Event>(line).ok()),
        );
    }
    Ok(found)
}

/// Local date and time, with the age.
fn clock(millis: u128) -> String {
    let seconds = (millis / 1000) as libc::time_t;
    let mut parts = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: both pointers are valid, and a null result means no value.
    let time = unsafe {
        if libc::localtime_r(&seconds, parts.as_mut_ptr()).is_null() {
            return ago(millis);
        }
        parts.assume_init()
    };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} ({})",
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
        ago(millis)
    )
}

/// The file of a message in a mailbox, its task, and whether it was read.
pub fn find(id: &str) -> Result<Option<(String, PathBuf, bool)>> {
    for (task, folder) in mailboxes()? {
        for (end, read) in [("md", false), ("read.md", true)] {
            let path = folder.join(format!("{id}.{end}"));
            if path.is_file() {
                return Ok(Some((task, path, read)));
            }
        }
    }
    Ok(None)
}

/// The text of a message file without its two header lines.
fn body(text: &str) -> &str {
    text.splitn(3, '\n').nth(2).unwrap_or("").trim()
}

/// Print a message with all messages before and after it, in order.
pub fn thread(id: &str) -> Result<()> {
    mail::message_id(id)?;
    let copies = bridge::copies()?;
    let mut links: Vec<(String, String)> = events("\"reply_to\"")?
        .into_iter()
        .filter_map(|event| Some((event.id, event.reply_to?)))
        .collect();
    links.extend(
        copies
            .iter()
            .filter_map(|(_, copy)| Some((copy.id.clone(), copy.reply_to.clone()?))),
    );
    let mut ids = vec![id.to_owned()];
    let mut index = 0;
    while index < ids.len() {
        for (answer, question) in &links {
            for (one, other) in [(answer, question), (question, answer)] {
                if *one == ids[index] && !ids.contains(other) {
                    ids.push(other.clone());
                }
            }
        }
        index += 1;
    }
    // The clocks of two machines differ, but an answer follows its question.
    let mut times: HashMap<String, u128> = ids.iter().map(|id| (id.clone(), sent_at(id))).collect();
    for _ in 0..ids.len() {
        for (answer, question) in &links {
            if let (Some(&before), Some(after)) = (times.get(question), times.get(answer))
                && *after <= before
            {
                times.insert(answer.clone(), before + 1);
            }
        }
    }
    ids.sort_by_key(|id| times[id]);
    let mut known = false;
    let mut report = String::new();
    for id in &ids {
        let copy = copies.iter().find(|(_, copy)| copy.id == *id);
        let (from, to, text) = if let Some((_, path, _)) = find(id)? {
            let text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
            let (from, to) = header(&text);
            (from.to_owned(), to.to_owned(), body(&text).to_owned())
        } else if let Some((machine, copy)) = copy {
            let to = format!("{}@{machine}", copy.to);
            (copy.from.clone(), to, copy.text.clone())
        } else if let Some(event) = events(id)?
            .into_iter()
            .find(|event| event.id == *id && !event.from.is_empty())
        {
            let text = "(The cleanup deleted this text.)".to_owned();
            (event.from, event.to, text)
        } else {
            report += &format!("{id}  (This message is not on this machine.)\n\n");
            continue;
        };
        known = true;
        report += &format!(
            "{id}  From: {from}  To: {to}  Sent: {}\n\n{text}\n\n",
            clock(sent_at(id))
        );
    }
    if !known {
        return Err(format!("No message {id} is on this machine.").into());
    }
    print!("{report}");
    Ok(())
}

/// Show when a message was sent, pointed at and read.
pub fn status(id: &str) -> Result<()> {
    mail::message_id(id)?;
    let show = |from: &str, to: &str, task: &str, state: &str, pointed: &str, read: &str| {
        println!("{id}  From: {from}  To: {to}  Task: {task}");
        println!("State:   {state}");
        println!("Sent:    {}", clock(sent_at(id)));
        println!("Pointed: {pointed}");
        println!("Read:    {read}");
    };
    if let Some((machine, message, state)) = bridge::sent(id)? {
        let time = |time: u128, missing: &str| match time {
            0 => missing.to_owned(),
            _ => clock(time),
        };
        let missing = if message.delivered > 0 {
            "no report yet"
        } else {
            "no"
        };
        show(
            &message.from,
            &format!("{}@{machine}", message.to),
            &message.task,
            &state,
            &time(message.pointed, missing),
            &time(message.read, missing),
        );
        if message.delivered > 0 {
            println!("Arrived: {}", clock(message.delivered));
        }
        return Ok(());
    }
    let mut events = events(id)?;
    events.retain(|event| event.id == id);
    let time = |name: &str| {
        events
            .iter()
            .find(|event| event.event == name)
            .map(|event| clock(event.at))
    };
    let file = find(id)?;
    let (from, to, task) = if let Some((task, path, _)) = &file {
        let text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
        let (from, to) = header(&text);
        (from.to_owned(), to.to_owned(), task.clone())
    } else if let Some(event) = events.iter().find(|event| !event.from.is_empty()) {
        (event.from.clone(), event.to.clone(), event.task.clone())
    } else {
        return Err(format!("No message {id} is on this machine.").into());
    };
    let was_read = file.as_ref().is_some_and(|(_, _, read)| *read);
    let recorded = time("sent").is_some();
    let read = time("read");
    let pointed = time("pointed");
    let state = if was_read || read.is_some() {
        "read"
    } else if file.is_none() {
        "deleted, and not read"
    } else if pointed.is_some() {
        "pointed"
    } else if recorded && mail::held() {
        "stored. Mail is held"
    } else {
        "stored"
    };
    // Mail of older versions has no log.
    let missing = if recorded { "no" } else { "not recorded" };
    show(
        &from,
        &to,
        &task,
        state,
        &pointed.unwrap_or_else(|| missing.into()),
        &read.unwrap_or_else(|| if was_read { "not recorded" } else { "no" }.into()),
    );
    Ok(())
}

/// Move the mailbox of an ended team away. Returns the new folder.
pub fn archive(task: &str) -> Result<Option<PathBuf>> {
    let state = state()?;
    let mailbox = mailbox(task)?;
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

/// The unread messages of a folder that `keep` selects by receiver: time and text.
fn unread_in(task: &str, folder: &Path, keep: impl Fn(&str) -> bool) -> Vec<(u128, String)> {
    let mut lines = Vec::new();
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let Some((id, false)) = message_file(&entry) else {
            continue;
        };
        let Ok(text) = fs::read(entry.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&text);
        let (from, to) = header(&text);
        if keep(to) {
            let time = sent_at(&id);
            let path = entry.path();
            let line = format!(
                "{id}  From: {from}  To: {to}  Task: {task}  Sent: {}\n    {}",
                ago(time),
                path.display()
            );
            lines.push((time, line));
        }
    }
    lines.sort();
    lines
}

pub fn mailbox(task: &str) -> Result<PathBuf> {
    cli::task_name(task)?;
    Ok(state()?.join("mail").join(task))
}

/// All unread messages in the mailbox of a task.
pub fn unread_of(task: &str) -> Result<Vec<String>> {
    let lines = unread_in(task, &mailbox(task)?, |_| true);
    Ok(lines.into_iter().map(|(_, line)| line).collect())
}

/// List unread mail that no live agent can receive.
pub fn unread() -> Result<()> {
    let agents = mail::agents()?;
    let closed = state()?.join("closed");
    let mut lines = Vec::new();
    for (task, folder) in mailboxes()? {
        // A new team can reuse the names, but not the closed mailbox.
        let ended = folder.starts_with(&closed);
        lines.extend(unread_in(&task, &folder, |to| {
            ended || !agents.iter().any(|agent| optional(agent, "name") == to)
        }));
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
                            reply_to: None,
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
    if !dry {
        for path in logs()? {
            // The only trace of deleted unread mail stays.
            if !path.ends_with("deleted.jsonl") && older(&path, KEEP_LOG) {
                let _ = fs::remove_file(path);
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
