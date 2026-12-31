use crate::{Result, cli::Options, optional, process, string, trace};
use serde_json::Value;
use std::{
    collections::HashMap,
    env,
    fs::{self, OpenOptions},
    io::{ErrorKind, Write},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn folder(task: &str) -> Result<PathBuf> {
    crate::cli::task_name(task)?;
    Ok(process::home()?
        .join(".local/state/herdr-shepherd/mail")
        .join(task))
}

fn mailbox(task: &str) -> Result<PathBuf> {
    let dir = folder(task)?;
    trace::first_use()?;
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

pub fn agents() -> Result<Vec<Value>> {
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

pub fn message_id(value: &str) -> Result<()> {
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
    deliver_and_report(&options.task, to, text, None, options.dry)
}

/// Answer the sender of a message.
pub fn reply(id: &str, text: &str, dry: bool) -> Result<()> {
    message_id(id)?;
    let Some((task, path, _)) = trace::find(id)? else {
        return Err(format!("No agent of this machine received the message {id}.").into());
    };
    let content = String::from_utf8_lossy(&fs::read(path)?).into_owned();
    let (from, _) = trace::header(&content);
    if from == "user" {
        return Err(format!(
            "The user sent {id} and has no mailbox. Write the answer in your own pane."
        )
        .into());
    }
    if from.starts_with("bridge@") {
        return Err(format!("{id} is a notice of the bridge. Nobody reads an answer.").into());
    }
    if !dry && sender(&agents()?)? == from {
        return Err(format!("You sent {id}. A reply goes to the sender of a message.").into());
    }
    deliver_and_report(&task, from, text, Some(id), dry)
}

fn deliver_and_report(
    task: &str,
    to: &str,
    text: &str,
    reply_to: Option<&str>,
    dry: bool,
) -> Result<()> {
    let (id, name, path, pointer) = deliver(task, to, text, reply_to, dry)?;
    if dry {
        println!("Dry run. No message is stored.");
    } else if let Pointer::Queued(warnings) = pointer {
        println!(
            "Queued {id} for {name}: {}. The bridge delivers it.",
            path.display()
        );
        for warning in warnings {
            println!("Warning: {warning}");
        }
    } else if pointer == Pointer::Held {
        println!(
            "Held {id} for {name}: {}. Mail is held. {name} gets the message after herdr-shepherd --resume.",
            path.display()
        );
    } else if pointer == Pointer::Waits {
        println!(
            "Stored {id} for {name}: {}. {name} shows a dialog, so its pointer waits and is typed when the dialog is gone.",
            path.display()
        );
    } else {
        println!("Sent {id} to {name}: {}", path.display());
    }
    Ok(())
}

/// What happened to the pointer of a stored message.
#[derive(Debug, PartialEq)]
pub enum Pointer {
    /// Typed into the pane of the recipient.
    Typed,
    /// Kept back by the global hold.
    Held,
    /// The pane shows a dialog; a background process types it when the dialog is gone.
    Waits,
    /// In the outbox for another machine, with warnings for the sender.
    Queued(Vec<String>),
}

/// Store a message and point the agent at it. Returns the ID, target name, file,
/// and what happened to the pointer.
/// `task` resolves `boss` and `wN`, and owns messages to agents outside a team.
pub fn deliver(
    task: &str,
    to: &str,
    text: &str,
    reply_to: Option<&str>,
    dry: bool,
) -> Result<(String, String, PathBuf, Pointer)> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The message is empty.".into());
    }
    if let Some((name, machine)) = to.split_once('@')
        && crate::bridge::configured()?
    {
        let name = member(task, name);
        let full = format!("{name}@{machine}");
        if dry {
            return Ok((
                String::new(),
                full,
                PathBuf::new(),
                Pointer::Queued(Vec::new()),
            ));
        }
        let from = sender(&agents()?)?;
        director_rule(&from, &name)?;
        let (id, path, warnings) =
            crate::bridge::queue(task, &from, &name, machine, text, reply_to)?;
        return Ok((id, full, path, Pointer::Queued(warnings)));
    }
    let name = member(task, to);
    let agents = if dry { Vec::new() } else { agents()? };
    let (pane, status) = if dry {
        ("<pane>".to_owned(), String::new())
    } else {
        target(&agents, &name)?
            .ok_or_else(|| format!("{} The message is not stored.", unknown(&name)))?
    };
    let from = if dry { "user".into() } else { sender(&agents)? };
    director_rule(&from, &name)?;
    let id = format!("m{}-{}", now()?, std::process::id());
    let (path, pointer) = place(task, &name, &pane, &status, &from, &id, text, reply_to, dry)?;
    Ok((id, name, path, pointer))
}

fn now() -> Result<u128> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis())
}

/// The pane and status of a named agent.
fn target(agents: &[Value], name: &str) -> Result<Option<(String, String)>> {
    agents
        .iter()
        .find(|agent| optional(agent, "name") == name)
        .map(|agent| {
            Ok((
                string(agent, "pane_id")?.to_owned(),
                optional(agent, "agent_status").to_owned(),
            ))
        })
        .transpose()
}

fn unknown(name: &str) -> String {
    let full: Vec<_> = crate::bridge::known()
        .into_iter()
        .filter(|(agent, _)| agent == name)
        .map(|(agent, machine)| format!("{agent}@{machine}"))
        .collect();
    if full.is_empty() {
        format!("No agent is named {name}.")
    } else {
        format!(
            "No agent is named {name} on this machine. Use {}.",
            full.join(" or ")
        )
    }
}

/// Names can end in `@machine`, which is not part of the role.
fn director_rule(from: &str, to: &str) -> Result<()> {
    let role = |name: &str| {
        let local = name.split_once('@').map_or(name, |(local, _)| local);
        crate::view::team_name(local).map(|(_, role)| role.to_owned())
    };
    if role(from).as_deref() == Some("director")
        && !matches!(role(to).as_deref(), Some("boss" | "director"))
    {
        return Err(format!("A director sends messages only to bosses, not to {to}.").into());
    }
    Ok(())
}

/// The result for a message of another machine. An error means: try again.
pub enum Received {
    Stored,
    DirectorRule,
    NoSuchAgent,
}

/// Store and point a message of another machine with its ID.
pub fn receive(
    task: &str,
    name: &str,
    from: &str,
    id: &str,
    text: &str,
    reply_to: Option<&str>,
) -> Result<Received> {
    if director_rule(from, name).is_err() {
        return Ok(Received::DirectorRule);
    }
    let Some((pane, status)) = target(&agents()?, name)? else {
        return Ok(Received::NoSuchAgent);
    };
    place(task, name, &pane, &status, from, id, text, reply_to, false)?;
    Ok(Received::Stored)
}

/// Send a notice of the bridge to a local agent.
pub fn notify(task: &str, name: &str, from: &str, text: &str) -> Result<()> {
    if let Some((pane, status)) = target(&agents()?, name)? {
        let id = format!("m{}-{}", now()?, std::process::id());
        place(task, name, &pane, &status, from, &id, text, None, false)?;
    }
    Ok(())
}

/// Write the file and type the pointer.
#[allow(clippy::too_many_arguments)]
fn place(
    task: &str,
    name: &str,
    pane: &str,
    status: &str,
    from: &str,
    id: &str,
    text: &str,
    reply_to: Option<&str>,
    dry: bool,
) -> Result<(PathBuf, Pointer)> {
    // The recipient team owns the message, so its --read list shows it.
    let task = crate::view::team_name(name)
        .map(|(task, _)| task)
        .unwrap_or(task);
    // The pointer stays short and plain, so the agent input receives it complete.
    let pointer = format!("Message {id} from {from}. Run: herdr-shepherd {task} --read {id}");
    // Agent names are untrusted; a newline would submit the pointer early.
    if pointer.chars().any(char::is_control) || name.chars().any(char::is_control) {
        return Err("An agent name contains a control character.".into());
    }
    if !dry {
        // Old mail must not stop new mail.
        let _ = trace::clean_daily();
    }
    let path = mailbox(task)?.join(format!("{id}.md"));
    if !dry {
        // A repeated message that the agent read stays read.
        if path.with_extension("read.md").is_file() {
            return Ok((path, Pointer::Typed));
        }
        fs::write(&path, format!("From: {from}\nTo: {name}\n\n{text}\n"))?;
        trace::log("sent", id, task, from, name, reply_to);
        if note_held(task, name)? {
            return Ok((path, Pointer::Held));
        }
        if dialog_open(pane, status) {
            wait_and_point(pane, &pointer)?;
            return Ok((path, Pointer::Waits));
        }
    }
    point(dry, pane, &pointer)?;
    Ok((path, Pointer::Typed))
}

/// Text near the bottom of a pane while an agent shows a question or
/// permission dialog. A pointer typed then becomes the answer to the dialog.
const DIALOG_MARKS: [&str; 4] = [
    "Enter to select",
    "Esc to cancel",
    "Do you want to proceed",
    "↑/↓ to navigate",
];

/// Whether the last lines of a screen show a dialog. Only the bottom counts,
/// because the conversation above can quote the same words.
fn screen_shows_dialog(screen: &str) -> bool {
    let lines: Vec<&str> = screen.trim_end().lines().collect();
    lines[lines.len().saturating_sub(20)..]
        .iter()
        .any(|line| DIALOG_MARKS.iter().any(|mark| line.contains(mark)))
}

/// Whether a pointer typed into the pane now could answer a dialog. herdr
/// shows such a pane as blocked; the screen check covers a status that is
/// seconds old. A pane that cannot be read counts as free, as before.
fn dialog_open(pane: &str, status: &str) -> bool {
    if status == "blocked" {
        return true;
    }
    let read = process::output(
        Command::new("herdr").args([
            "pane", "read", pane, "--source", "visible", "--format", "text",
        ]),
        Duration::from_secs(10),
    );
    matches!(read, Ok(out) if out.status.success() && screen_shows_dialog(&String::from_utf8_lossy(&out.stdout)))
}

/// Start a detached process that types the pointer when the dialog is gone.
fn wait_and_point(pane: &str, pointer: &str) -> Result<()> {
    Command::new(env::current_exe()?)
        .args(["--point", pane, pointer])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()?;
    Ok(())
}

/// The background step of a pointer that waits: check the pane each 5 s, and
/// type the pointer when it shows no dialog. Stop after HERDR_SHEPHERD_POINT_WAIT
/// seconds (default 7200) or when the agent is gone; the message stays readable
/// with --read.
pub fn point_when_free(pane: &str, pointer: &str) -> Result<()> {
    if pointer.chars().any(char::is_control)
        || !pointer.starts_with("Message m") && !pointer.contains(" held message(s) for ")
    {
        return Err("--point takes only a pointer of herdr-shepherd.".into());
    }
    let wait = env::var("HERDR_SHEPHERD_POINT_WAIT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(7200u64);
    let deadline = std::time::Instant::now() + Duration::from_secs(wait);
    loop {
        let agents = agents()?;
        let Some(agent) = agents
            .iter()
            .find(|agent| optional(agent, "pane_id") == pane)
        else {
            return Ok(());
        };
        if !dialog_open(pane, optional(agent, "agent_status")) {
            return point(false, pane, pointer);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// Type a pointer into a pane and submit it.
fn point(dry: bool, pane: &str, pointer: &str) -> Result<()> {
    // herdr 0.8 has no `agent send`; `pane send-text` types the text and does not submit it.
    process::run(dry, &["pane", "send-text", pane, pointer])?;
    // Codex reads an Enter right after fast input as a pasted newline.
    if !dry {
        std::thread::sleep(Duration::from_millis(500));
    }
    process::run(dry, &["pane", "send-keys", pane, "Enter"])?;
    if !dry {
        log_pointer(pointer);
    }
    Ok(())
}

/// Record the messages that a typed pointer names.
fn log_pointer(pointer: &str) {
    let words: Vec<_> = pointer.split(' ').collect();
    match words[..] {
        ["Message", id, ..] => happened("pointed", id),
        // N held message(s) for NAME. Run: herdr-shepherd TASK --read
        [_, "held", _, _, name, _, _, task, ..] => {
            for (id, ..) in unread(task, name.trim_end_matches('.')).unwrap_or_default() {
                happened("pointed", &id);
            }
        }
        _ => {}
    }
}

/// Log an event of a message, and report it to the machine of the sender.
fn happened(event: &str, id: &str) {
    trace::log(event, id, "", "", "", None);
    let _ = crate::bridge::note(id, event);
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
            Some(agent)
                if dialog_open(optional(agent, "pane_id"), optional(agent, "agent_status")) =>
            {
                wait_and_point(optional(agent, "pane_id"), &pointer).map(|()| false)
            }
            Some(agent) => point(false, optional(agent, "pane_id"), &pointer).map(|()| true),
            None => Err(format!("No agent is named {name}.").into()),
        };
        report.push(match result {
            Ok(true) => format!("Pointed {name} at {count} held message(s)."),
            Ok(false) => format!(
                "{name} shows a dialog; its pointer to {count} held message(s) waits until the dialog is gone."
            ),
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
        // The seven days start when the agent reads it.
        let _ = fs::File::options()
            .append(true)
            .open(&unread)
            .and_then(|file| file.set_modified(SystemTime::now()));
        fs::rename(&unread, &read)?;
        happened("read", id);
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

#[cfg(test)]
mod tests {
    use super::screen_shows_dialog;

    #[test]
    fn a_dialog_counts_only_at_the_bottom_of_the_screen() {
        let dialog = "text\n\n Which lane?\n > 1. Light\n   2. Heavy\n\n Enter to select · ↑/↓ to navigate · Esc to cancel\n";
        assert!(screen_shows_dialog(dialog));
        let quoted = format!(
            "The marks are Enter to select and Esc to cancel.\n{}",
            "line\n".repeat(30)
        );
        assert!(!screen_shows_dialog(&quoted));
        assert!(!screen_shows_dialog(""));
        assert!(screen_shows_dialog(" Do you want to proceed?\n ❯ 1. Yes\n"));
    }
}
