use crate::{Result, cli::Options, optional, process, string};
use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    path::PathBuf,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const KEEP: Duration = Duration::from_secs(7 * 24 * 60 * 60);

fn folder(task: &str) -> Result<PathBuf> {
    crate::cli::task_name(task)?;
    Ok(process::home()?
        .join(".local/state/herdr-shepherd/mail")
        .join(task))
}

// ponytail: one file per message; add a sent list if bosses need delivery reports.
/// Open the mailbox and delete messages older than seven days.
fn mailbox(task: &str) -> Result<PathBuf> {
    let dir = folder(task)?;
    fs::create_dir_all(&dir)?;
    let now = SystemTime::now();
    for entry in fs::read_dir(&dir)?.flatten() {
        let stale = entry
            .metadata()
            .and_then(|data| data.modified())
            .is_ok_and(|modified| now.duration_since(modified).unwrap_or_default() > KEEP);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(dir)
}

/// Remove every message of a task. A new team starts with an empty mailbox.
pub fn clear(task: &str) -> Result<()> {
    let dir = folder(task)?;
    if dir.is_dir() {
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

fn agents() -> Result<Vec<Value>> {
    let response = process::herdr(&["agent", "list"])?;
    response["agents"]
        .as_array()
        .cloned()
        .ok_or_else(|| "The herdr agent list is missing.".into())
}

/// This process and its parents, from `ps`. Empty when `ps` fails.
fn ancestors() -> Vec<u64> {
    let Ok(output) = process::output(
        Command::new("ps").args(["-A", "-o", "pid=,ppid="]),
        Duration::from_secs(10),
    ) else {
        return Vec::new();
    };
    let parents: HashMap<u64, u64> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut ids = line.split_whitespace().map(|id| id.parse().ok());
            Some((ids.next()??, ids.next()??))
        })
        .collect();
    let mut pids = vec![u64::from(std::process::id())];
    while let Some(&parent) = parents.get(pids.last().unwrap_or(&0)) {
        if parent <= 1 || pids.contains(&parent) {
            break;
        }
        pids.push(parent);
    }
    pids
}

/// The registered name of the current pane, or `user` from a pane without a name.
fn sender(agents: &[Value]) -> Result<String> {
    let pane = env::var("HERDR_PANE_ID").unwrap_or_default();
    let name = |agent: &Value| crate::view::default(optional(agent, "name"), "user").to_owned();
    if pane.is_empty() {
        return Ok("user".into());
    }
    if let Some(agent) = agents
        .iter()
        .find(|agent| optional(agent, "pane_id") == pane)
    {
        return Ok(name(agent));
    }
    // A pane move changes the pane ID but not HERDR_PANE_ID.
    let parents = ancestors();
    for agent in agents
        .iter()
        .filter(|agent| !optional(agent, "name").is_empty())
    {
        let shell = process::herdr(&["pane", "process-info", "--pane", optional(agent, "pane_id")])
            .ok()
            .and_then(|info| info["process_info"]["shell_pid"].as_u64());
        if shell.is_some_and(|pid| parents.contains(&pid)) {
            return Ok(name(agent));
        }
    }
    if process::herdr(&["pane", "get", &pane]).is_ok() {
        return Ok("user".into());
    }
    Err(format!(
        "HERDR_PANE_ID {pane} names no herdr pane, and no agent pane runs this command. \
         Run the command from the agent pane."
    )
    .into())
}

/// Accept `boss`, `w1`, or a complete agent name.
fn member(task: &str, to: &str) -> String {
    let worker = to.len() > 1 && to.starts_with('w') && to[1..].bytes().all(|b| b.is_ascii_digit());
    if to == "boss" || worker {
        format!("{task}-{to}")
    } else {
        to.to_owned()
    }
}

fn message_id(value: &str) -> Result<()> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("The message ID accepts letters, digits and dash.".into());
    }
    Ok(())
}

pub fn send(options: &Options, to: &str, text: &str) -> Result<()> {
    let (id, name, path, held) = deliver(&options.task, to, text, options.dry)?;
    if options.dry {
        println!("Dry run. No message is stored.");
    } else if held {
        println!(
            "Held {id} for {name}: {}. Mail is held. {name} gets the message after herdr-shepherd --resume.",
            path.display()
        );
    } else {
        println!("Sent {id} to {name}: {}", path.display());
    }
    Ok(())
}

/// Store a message and point the agent at it. Returns the ID, target name, file,
/// and whether a global hold kept the pointer back.
/// `task` resolves `boss` and `wN`, and owns messages to agents outside a team.
pub fn deliver(
    task: &str,
    to: &str,
    text: &str,
    dry: bool,
) -> Result<(String, String, PathBuf, bool)> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The message is empty.".into());
    }
    let name = member(task, to);
    let agents = if dry { Vec::new() } else { agents()? };
    let pane = if dry {
        "<pane>".to_owned()
    } else {
        let target = agents
            .iter()
            .find(|agent| optional(agent, "name") == name)
            .ok_or_else(|| format!("No agent is named {name}."))?;
        string(target, "pane_id")?.to_owned()
    };
    let from = if dry { "user".into() } else { sender(&agents)? };
    let role = |name: &str| crate::view::team_name(name).map(|(_, role)| role.to_owned());
    if role(&from).as_deref() == Some("director")
        && !matches!(role(&name).as_deref(), Some("boss" | "director"))
    {
        return Err(format!("A director sends messages only to bosses, not to {name}.").into());
    }
    // The recipient team owns the message, so its --read list shows it.
    let task = crate::view::team_name(&name)
        .map(|(task, _)| task)
        .unwrap_or(task);
    let id = format!(
        "m{}-{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        std::process::id()
    );
    // The pointer stays short and plain, so the agent input receives it complete.
    let pointer = format!("Message {id} from {from}. Run: herdr-shepherd {task} --read {id}");
    // Agent names are untrusted; a newline would submit the pointer early.
    if pointer.chars().any(char::is_control) || name.chars().any(char::is_control) {
        return Err("An agent name contains a control character.".into());
    }
    let path = mailbox(task)?.join(format!("{id}.md"));
    if !dry {
        fs::write(&path, format!("From: {from}\nTo: {name}\n\n{text}\n"))?;
        if note_held(task, &name)? {
            return Ok((id, name, path, true));
        }
    }
    point(dry, &pane, &pointer)?;
    Ok((id, name, path, false))
}

/// Type a pointer into a pane and submit it.
fn point(dry: bool, pane: &str, pointer: &str) -> Result<()> {
    // herdr 0.8 has no `agent send`; `pane send-text` types the text and does not submit it.
    process::run(dry, &["pane", "send-text", pane, pointer])?;
    // Codex reads an Enter right after fast input as a pasted newline.
    if !dry {
        std::thread::sleep(Duration::from_millis(500));
    }
    process::run(dry, &["pane", "send-keys", pane, "Enter"])
}

/// The global hold. While it exists, messages are stored without a pointer,
/// and each held message adds one line: the task and the recipient.
fn hold_path() -> Result<PathBuf> {
    Ok(process::home()?.join(".local/state/herdr-shepherd/hold"))
}

pub fn held() -> bool {
    hold_path().is_ok_and(|path| path.exists())
}

pub fn hold() -> Result<String> {
    let path = hold_path()?;
    fs::create_dir_all(path.parent().ok_or("The hold path has no parent.")?)?;
    OpenOptions::new().create(true).append(true).open(&path)?;
    Ok(
        "Mail is held. Messages are stored, and no agent pane gets a pointer. \
        Run herdr-shepherd --resume to deliver them."
            .into(),
    )
}

/// Record a held message. False when no hold exists.
fn note_held(task: &str, name: &str) -> Result<bool> {
    // No create: a resume that removed the hold must not bring it back.
    match OpenOptions::new().append(true).open(hold_path()?) {
        Ok(mut file) => {
            file.write_all(format!("{task}\t{name}\n").as_bytes())?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// End the hold, then point each recipient at its held messages.
pub fn resume() -> Result<String> {
    let path = hold_path()?;
    if !path.exists() {
        return Ok("Mail is not held.".into());
    }
    let agents = agents()?;
    let taken = path.with_extension(format!("resume-{}", std::process::id()));
    fs::rename(&path, &taken)?;
    let mut held: Vec<(String, String, usize)> = Vec::new();
    for line in fs::read_to_string(&taken)?.lines() {
        let Some((task, name)) = line.split_once('\t') else {
            continue;
        };
        match held
            .iter_mut()
            .find(|entry| entry.0 == task && entry.1 == name)
        {
            Some(entry) => entry.2 += 1,
            None => held.push((task.to_owned(), name.to_owned(), 1)),
        }
    }
    let mut report = vec!["Mail is no longer held.".to_owned()];
    for (task, name, count) in held {
        let target = agents.iter().find(|agent| optional(agent, "name") == name);
        let pointer =
            format!("{count} held message(s) for {name}. Run: herdr-shepherd {task} --read");
        let result = match target {
            _ if crate::cli::task_name(&task).is_err() || pointer.chars().any(char::is_control) => {
                Err("The hold file has an invalid line.".into())
            }
            Some(agent) => point(false, optional(agent, "pane_id"), &pointer),
            None => Err(format!("No agent is named {name}.").into()),
        };
        report.push(match result {
            Ok(()) => format!("Pointed {name} at {count} held message(s)."),
            Err(error) => format!("{error} The messages for {name} stay in the {task} mailbox."),
        });
    }
    fs::remove_file(&taken)?;
    Ok(report.join("\n"))
}

/// The unread messages of a task for `me` as (ID, sender, first line).
/// The name `user` receives every message.
pub fn unread(task: &str, me: &str) -> Result<Vec<(String, String, String)>> {
    let dir = mailbox(task)?;
    let mut paths: Vec<_> = fs::read_dir(&dir)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            name.ends_with(".md") && !name.ends_with(".read.md")
        })
        .collect();
    paths.sort();
    let mut messages = Vec::new();
    for path in paths {
        let content = fs::read_to_string(&path)?;
        let mut lines = content.lines();
        let from = lines.next().unwrap_or("").trim_start_matches("From: ");
        let to = lines.next().unwrap_or("").trim_start_matches("To: ");
        if me != "user" && to != me {
            continue;
        }
        let first = lines.find(|line| !line.trim().is_empty()).unwrap_or("");
        let id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("");
        messages.push((id.to_owned(), from.to_owned(), first.to_owned()));
    }
    Ok(messages)
}

/// Return a message and mark it read.
pub fn open(task: &str, id: &str) -> Result<String> {
    let dir = mailbox(task)?;
    message_id(id)?;
    let unread = dir.join(format!("{id}.md"));
    let read = dir.join(format!("{id}.read.md"));
    if unread.is_file() {
        fs::rename(&unread, &read)?;
    } else if !read.is_file() {
        return Err(format!("No message {id} in {}.", dir.display()).into());
    }
    Ok(fs::read_to_string(read)?)
}

pub fn read(options: &Options, id: Option<&str>) -> Result<()> {
    if let Some(id) = id {
        print!("{}", open(&options.task, id)?);
        return Ok(());
    }
    let me = sender(&agents()?)?;
    let messages = unread(&options.task, &me)?;
    for (id, from, first) in &messages {
        println!("{id}  From: {from}  {first}");
    }
    if messages.is_empty() {
        println!("No unread messages for {me}.");
    }
    Ok(())
}
