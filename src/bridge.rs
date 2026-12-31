//! Mail between machines. The hub starts each SSH call; the other machine
//! only answers. A message stays in an outbox until the receiver confirms it.

use crate::{
    Result, mail, process,
    trace::{ago, now, older},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File, OpenOptions},
    io::{IsTerminal, Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, UNIX_EPOCH},
};

const PROTOCOL: u32 = 1;
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Keeps one SSH call inside its time limit; each pointer takes 0.5 s.
const BATCH: usize = 10;
const MAX_TEXT: usize = 256 * 1024;
const MAX_NAME: usize = 100;
const MAX_REFUSED: usize = 100;
const MAX_NOTES: usize = 100;
/// JSON can write one byte of text as six.
const MAX_CALL: usize = BATCH * MAX_TEXT * 8;
const KEEP_MILLIS: u128 = 7 * 24 * 60 * 60 * 1000;
/// Receipts must outlive the messages that a sender can repeat.
const KEEP_RECORDS: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const SSH_LIMIT: Duration = Duration::from_secs(20);
const PAUSE: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    name: String,
    machines: BTreeMap<String, Machine>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct Machine {
    ssh: String,
    may_write_to: Option<Vec<String>>,
    command: Option<String>,
    /// A shell command on the hub. The bridge calls ssh only when it succeeds.
    only_if: Option<String>,
}

/// What the hub told this machine.
#[derive(Serialize, Deserialize)]
struct Peer {
    hub: String,
    machine: String,
    agents: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Message {
    pub id: String,
    /// Agent names without a machine part. The receiver adds the machine.
    pub from: String,
    pub to: String,
    pub task: String,
    pub text: String,
    #[serde(default)]
    created: u128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// The message that this message answers. Version 0.8.0 ignores it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Times that the sender keeps in its copy.
    #[serde(default)]
    pub delivered: u128,
    #[serde(default)]
    pub pointed: u128,
    #[serde(default)]
    pub read: u128,
}

/// What an agent on the other machine did with a message.
#[derive(Serialize, Deserialize)]
struct Note {
    id: String,
    event: String,
    at: u128,
}

impl Note {
    fn key(&self) -> String {
        format!("{}.{}", self.id, self.event)
    }
}

/// A code, because text of the other machine must not reach an agent.
#[derive(Serialize, Deserialize, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Refusal {
    WrongId,
    InvalidName,
    InvalidText,
    NotPermitted,
    DirectorRule,
    NoSuchAgent,
    #[serde(other)]
    Other,
}

impl Refusal {
    fn text(self) -> &'static str {
        match self {
            Self::WrongId => "The message ID does not name its machine.",
            Self::InvalidName => "A name in the message is not valid.",
            Self::InvalidText => "The message is empty or too long.",
            Self::NotPermitted => "The hub does not permit mail to this agent.",
            Self::DirectorRule => "A director sends messages only to bosses and directors.",
            Self::NoSuchAgent => "No agent with this name runs there.",
            Self::Other => "The machine refused the message.",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Verdict {
    id: String,
    refused: Option<Refusal>,
}

#[derive(Serialize, Deserialize)]
struct Request {
    protocol: u32,
    hub: String,
    machine: String,
    allowed: Vec<String>,
    messages: Vec<Message>,
    results: Vec<Verdict>,
    /// Version 0.8.0 does not send or confirm notes.
    #[serde(default)]
    notes: Vec<Note>,
    #[serde(default)]
    noted: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Response {
    protocol: u32,
    results: Vec<Verdict>,
    messages: Vec<Message>,
    waiting: usize,
    agents: Vec<String>,
    #[serde(default)]
    notes: Vec<Note>,
    #[serde(default)]
    noted: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct Status {
    #[serde(default)]
    off: bool,
    contact: u128,
    error: String,
    waiting: usize,
    agents: Vec<String>,
}

fn state() -> Result<PathBuf> {
    Ok(process::home()?.join(".local/state/herdr-shepherd"))
}

/// Machine names go into paths and message IDs.
fn machine_name(value: &str) -> Result<()> {
    if value.is_empty()
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("A machine name accepts letters, digits and dash.".into());
    }
    Ok(())
}

/// An agent name that may cross to another machine.
pub fn agent_name(value: &str) -> Result<()> {
    if value.len() > MAX_NAME || crate::cli::task_name(value).is_err() {
        return Err(
            "An agent name for another machine accepts 100 letters, digits, dot, dash or underscore."
                .into(),
        );
    }
    Ok(())
}

fn config_path() -> Result<PathBuf> {
    Ok(process::home()?.join(".config/herdr-shepherd/bridge.yaml"))
}

fn config() -> Result<Option<Config>> {
    let path = config_path()?;
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display()).into()),
    };
    let config: Config = serde_norway::from_str(&text)
        .map_err(|error| format!("Cannot parse {}: {error}", path.display()))?;
    machine_name(&config.name)?;
    for (name, machine) in &config.machines {
        machine_name(name)?;
        if *name == config.name {
            return Err(format!("The machine {name} has the name of the hub.").into());
        }
        if machine.ssh.is_empty() || machine.ssh.starts_with('-') {
            return Err(format!("The SSH target of {name} is empty or starts with a dash.").into());
        }
    }
    Ok(Some(config))
}

fn peer() -> Option<Peer> {
    let text = fs::read(state().ok()?.join("bridge/peer.json")).ok()?;
    let peer: Peer = serde_json::from_slice(&text).ok()?;
    (machine_name(&peer.hub).is_ok() && machine_name(&peer.machine).is_ok()).then_some(peer)
}

fn write_atomic(path: &Path, value: &impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().ok_or("The path has no parent.")?)?;
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&temporary, serde_json::to_vec(value)?)?;
    Ok(fs::rename(temporary, path)?)
}

fn outbox(machine: &str) -> Result<PathBuf> {
    Ok(state()?.join("outbox").join(machine))
}

fn files(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut paths: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(suffix))
        .collect();
    paths.sort();
    paths
}

fn load(path: &Path) -> Option<Message> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn pending(machine: &str) -> Vec<(PathBuf, Message)> {
    let Ok(dir) = outbox(machine) else {
        return Vec::new();
    };
    files(&dir, ".json")
        .into_iter()
        .filter(|path| !path.to_string_lossy().ends_with(".failed.json"))
        .filter_map(|path| load(&path).map(|message| (path, message)))
        .collect()
}

/// Untrusted text that goes into one line.
fn one_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// Keep the message as failed, and tell its sender.
fn fail(machine: &str, path: &Path, mut message: Message, reason: &str) -> Result<()> {
    message.reason = Some(one_line(reason));
    write_atomic(&path.with_extension("failed.json"), &message)?;
    fs::remove_file(path)?;
    let notice = format!(
        "Your message {} to {}@{machine} was not delivered: {}",
        message.id,
        message.to,
        message.reason.as_deref().unwrap_or("")
    );
    // A sender that left gets no mail; --bridge-status still shows it.
    let _ = mail::notify(
        &message.task,
        &message.from,
        &format!("bridge@{machine}"),
        &notice,
    );
    Ok(())
}

/// Fail what waited too long, and drop old records.
fn expire(machine: &str) -> Result<()> {
    for (path, message) in pending(machine) {
        if now().saturating_sub(message.created) > KEEP_MILLIS {
            fail(
                machine,
                &path,
                message,
                "It was not delivered in seven days.",
            )?;
        }
    }
    let state = state()?;
    // The bridge comes here each 3 s, and the records are many.
    let marker = state.join("bridge/expired").join(machine);
    if marker.exists() && !older(&marker, Duration::from_secs(60 * 60)) {
        return Ok(());
    }
    write_atomic(&marker, &"")?;
    for path in files(&outbox(machine)?, ".failed.json")
        .into_iter()
        .chain(files(&state.join("bridge/seen").join(machine), ""))
        .chain(files(&state.join("bridge/refused").join(machine), ".json"))
        .chain(files(&state.join("bridge/notes").join(machine), ".json"))
        .chain(files(&state.join("sent").join(machine), ".json"))
    {
        if older(&path, KEEP_RECORDS) {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

/// Keep a report for the machine that sent the message. Its name ends the ID.
pub fn note(id: &str, event: &str) -> Result<()> {
    let Some(machine) = id.splitn(3, '-').nth(2) else {
        return Ok(());
    };
    machine_name(machine)?;
    let note = Note {
        id: id.into(),
        event: event.into(),
        at: now(),
    };
    let folder = state()?.join("bridge/notes").join(machine);
    write_atomic(&folder.join(format!("{}.json", note.key())), &note)
}

fn notes(machine: &str) -> Result<Vec<Note>> {
    Ok(files(&state()?.join("bridge/notes").join(machine), ".json")
        .iter()
        .take(MAX_NOTES)
        .filter_map(|path| serde_json::from_slice(&fs::read(path).ok()?).ok())
        .collect())
}

/// Delete the reports that the other machine confirmed.
fn confirm(machine: &str, noted: &[String]) -> Result<()> {
    for path in files(&state()?.join("bridge/notes").join(machine), ".json") {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        if noted.iter().any(|key| *key == name) {
            let _ = fs::remove_file(&path);
        }
    }
    Ok(())
}

/// Write the reports of the other machine into the sent copies.
fn apply(machine: &str, notes: &[Note]) -> Result<Vec<String>> {
    let mut noted = Vec::new();
    for note in notes.iter().take(MAX_NOTES) {
        noted.push(note.key());
        if mail::message_id(&note.id).is_err() || note.id.len() > MAX_NAME {
            continue;
        }
        let path = state()?
            .join("sent")
            .join(machine)
            .join(format!("{}.json", note.id));
        let Some(mut message) = load(&path) else {
            continue;
        };
        let time = match note.event.as_str() {
            "pointed" => &mut message.pointed,
            "read" => &mut message.read,
            _ => continue,
        };
        if *time == 0 {
            *time = note.at.min(now());
            write_atomic(&path, &message)?;
        }
    }
    Ok(noted)
}

/// The kept messages to other machines, with the machine.
pub fn copies() -> Result<Vec<(String, Message)>> {
    let state = state()?;
    let mut found = Vec::new();
    for folder in ["outbox", "sent"] {
        for entry in fs::read_dir(state.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let machine = entry.file_name().to_string_lossy().into_owned();
            let messages = files(&entry.path(), ".json");
            found.extend(
                messages
                    .iter()
                    .filter_map(|path| Some((machine.clone(), load(path)?))),
            );
        }
    }
    Ok(found)
}

/// A message to another machine: the machine, the message and its state.
pub fn sent(id: &str) -> Result<Option<(String, Message, String)>> {
    let state = state()?;
    for (folder, end) in [
        ("outbox", "json"),
        ("outbox", "failed.json"),
        ("sent", "json"),
    ] {
        for entry in fs::read_dir(state.join(folder))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Some(message) = load(&entry.path().join(format!("{id}.{end}"))) else {
                continue;
            };
            let text = if let Some(reason) = &message.reason {
                format!("not delivered: {reason}")
            } else if message.read > 0 {
                "read".into()
            } else if message.pointed > 0 {
                "pointed".into()
            } else if message.delivered > 0 {
                "delivered".into()
            } else {
                "waits for the bridge".into()
            };
            let machine = entry.file_name().to_string_lossy().into_owned();
            return Ok(Some((machine, message, text)));
        }
    }
    Ok(None)
}

/// The agents that this machine knows on other machines.
pub fn known() -> Vec<(String, String)> {
    let mut known = Vec::new();
    if let Ok(Some(config)) = config() {
        for machine in config.machines.keys() {
            let agents = status_of(machine).agents;
            known.extend(agents.into_iter().map(|agent| (agent, machine.clone())));
        }
    } else if let Some(peer) = peer() {
        known.extend(
            peer.agents
                .into_iter()
                .map(|agent| (agent, peer.hub.clone())),
        );
    }
    known
}

pub fn is_hub() -> Result<bool> {
    Ok(config()?.is_some())
}

/// The output of the service on macOS.
pub fn log_path() -> Result<PathBuf> {
    Ok(state()?.join("bridge/service.log"))
}

/// Whether a bridge process holds the lock now.
pub fn runs() -> Result<bool> {
    Ok(lock("lock")?.is_none())
}

/// Whether a file that each pass writes is recent. Covers `--once` in a loop.
fn recent(path: Result<PathBuf>) -> bool {
    path.and_then(|path| Ok(path.metadata()?.modified()?))
        .is_ok_and(|time| time.elapsed().unwrap_or_default() < Duration::from_secs(60))
}

/// Whether this machine has a hub or is one.
pub fn configured() -> Result<bool> {
    Ok(config()?.is_some() || peer().is_some())
}

/// Put a message for another machine in its outbox. Returns the ID, the file
/// and the warnings for the sender.
pub fn queue(
    task: &str,
    from: &str,
    to: &str,
    machine: &str,
    text: &str,
    reply_to: Option<&str>,
) -> Result<(String, PathBuf, Vec<String>)> {
    machine_name(machine)?;
    agent_name(to)?;
    agent_name(from)?;
    if text.len() > MAX_TEXT {
        return Err("A message for another machine holds 256 KiB at most.".into());
    }
    let mut warnings = Vec::new();
    let own = if let Some(config) = config()? {
        let Some(target) = config.machines.get(machine) else {
            let names: Vec<_> = config.machines.keys().map(String::as_str).collect();
            return Err(format!(
                "No machine is named {machine}. Machines: {}",
                names.join(", ")
            )
            .into());
        };
        let allowed = target.may_write_to.as_deref().unwrap_or_default();
        if from != "user" && !allowed.iter().any(|name| name == from) {
            warnings.push(format!(
                "{to}@{machine} cannot answer: {from} is not in may_write_to of {machine}."
            ));
        }
        let status = status_of(machine);
        if status.contact > 0 && !status.agents.iter().any(|name| name == to) {
            warnings.push(format!(
                "{machine} had no agent {to} at the last contact, {}. The message is stored. \
                 You get a notice if the agent is still gone at the delivery.",
                ago(status.contact)
            ));
        }
        if !runs()? && !recent(status_path(machine)) {
            warnings.push(
                "The bridge does not run, so the message waits. \
                 Start it with: herdr-shepherd --bridge-service install"
                    .into(),
            );
        }
        config.name
    } else {
        let peer = peer().ok_or("No bridge contacted this machine. Run the bridge on the hub.")?;
        if machine != peer.hub {
            return Err(format!("No machine is named {machine}. The hub is {}.", peer.hub).into());
        }
        if !peer.agents.iter().any(|name| name == to) {
            return Err(format!(
                "{machine} does not permit mail to {to}. Permitted: {}",
                peer.agents.join(", ")
            )
            .into());
        }
        if !recent(state().map(|state| state.join("bridge/peer.json"))) {
            warnings.push(format!(
                "The bridge on {machine} did not call for a minute, so the message waits."
            ));
        }
        peer.machine
    };
    expire(machine)?;
    let id = format!("m{}-{}-{own}", now(), std::process::id());
    let path = outbox(machine)?.join(format!("{id}.json"));
    write_atomic(
        &path,
        &Message {
            id: id.clone(),
            from: from.into(),
            to: to.into(),
            task: task.into(),
            text: text.into(),
            created: now(),
            reason: None,
            reply_to: reply_to.map(str::to_owned),
            delivered: 0,
            pointed: 0,
            read: 0,
        },
    )?;
    Ok((id, path, warnings))
}

/// Check and store a message of another machine. `None` means: try again later.
fn accept(source: &str, message: &Message, allowed: Option<&[String]>) -> Option<Verdict> {
    let id = &message.id;
    // An ID that cannot be a file name cannot get a result.
    mail::message_id(id).ok()?;
    if id.len() > MAX_NAME {
        return None;
    }
    let verdict = |refused: Option<Refusal>| {
        Some(Verdict {
            id: id.clone(),
            refused,
        })
    };
    if !id.ends_with(&format!("-{source}")) {
        return verdict(Some(Refusal::WrongId));
    }
    for name in [&message.from, &message.to, &message.task] {
        if agent_name(name).is_err() {
            return verdict(Some(Refusal::InvalidName));
        }
    }
    // Escape sequences could act on the terminal that prints the message.
    let text: String = message
        .text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let text = text.trim();
    if text.is_empty() || message.text.len() > MAX_TEXT {
        return verdict(Some(Refusal::InvalidText));
    }
    let receipt = state().ok()?.join("bridge/seen").join(source).join(id);
    if receipt.exists() {
        return verdict(None);
    }
    if let Some(allowed) = allowed
        && !allowed.contains(&message.to)
    {
        return verdict(Some(Refusal::NotPermitted));
    }
    let from = format!("{}@{source}", message.from);
    let reply_to = message
        .reply_to
        .as_deref()
        .filter(|id| id.len() <= MAX_NAME && mail::message_id(id).is_ok());
    match mail::receive(&message.task, &message.to, &from, id, text, reply_to) {
        Ok(mail::Received::Stored) => {
            fs::create_dir_all(receipt.parent()?).ok()?;
            File::create(receipt).ok()?;
            verdict(None)
        }
        Ok(mail::Received::DirectorRule) => verdict(Some(Refusal::DirectorRule)),
        Ok(mail::Received::NoSuchAgent) => verdict(Some(Refusal::NoSuchAgent)),
        Err(error) => {
            eprintln!("herdr-shepherd: {id} waits: {error}");
            None
        }
    }
}

/// Move confirmed messages to the sent copies and fail refused ones.
fn settle(machine: &str, results: &[Verdict]) -> Result<()> {
    let sent = state()?.join("sent").join(machine);
    for (path, mut message) in pending(machine) {
        if let Some(result) = results.iter().find(|result| result.id == message.id) {
            match &result.refused {
                None => {
                    message.delivered = now();
                    write_atomic(&sent.join(format!("{}.json", message.id)), &message)?;
                    fs::remove_file(path)?;
                }
                Some(reason) => fail(machine, &path, message, reason.text())?,
            }
        }
    }
    Ok(())
}

fn lock(name: &str) -> Result<Option<File>> {
    let path = state()?.join("bridge").join(name);
    fs::create_dir_all(path.parent().ok_or("The lock path has no parent.")?)?;
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: the descriptor stays open for the call.
    let locked = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    Ok(locked.then_some(file))
}

fn agent_names() -> Result<Vec<String>> {
    Ok(mail::agents()?
        .iter()
        .map(|agent| crate::optional(agent, "name"))
        .filter(|name| agent_name(name).is_ok())
        .map(str::to_owned)
        .collect())
}

/// The other end of one SSH call: read a request, write a response.
pub fn serve() -> Result<()> {
    // An agent has a pane or types in a terminal; the bridge has neither.
    if env::var_os("HERDR_PANE_ID").is_some() || std::io::stdin().is_terminal() {
        return Err("--bridge-serve is only for the bridge of the hub.".into());
    }
    if config()?.is_some() {
        return Err("This machine is a hub. --bridge-serve runs on the other machine.".into());
    }
    let mut input = Vec::new();
    std::io::stdin()
        .take(MAX_CALL as u64)
        .read_to_end(&mut input)?;
    let request: Request = serde_json::from_slice(&input)?;
    if request.protocol != PROTOCOL {
        return Err("The hub runs a different version of herdr-shepherd.".into());
    }
    machine_name(&request.hub)?;
    machine_name(&request.machine)?;
    let _lock = lock("serve.lock")?.ok_or("Another bridge call still runs.")?;
    write_atomic(
        &state()?.join("bridge/peer.json"),
        &Peer {
            hub: request.hub.clone(),
            machine: request.machine.clone(),
            agents: request
                .allowed
                .into_iter()
                .filter(|name| agent_name(name).is_ok())
                .collect(),
        },
    )?;
    settle(&request.hub, &request.results)?;
    confirm(&request.hub, &request.noted)?;
    let noted = apply(&request.hub, &request.notes)?;
    expire(&request.hub)?;
    let results = request
        .messages
        .iter()
        .take(BATCH)
        .filter_map(|message| accept(&request.hub, message, None))
        .collect();
    let mine = pending(&request.hub);
    let response = Response {
        protocol: PROTOCOL,
        results,
        waiting: mine.len(),
        messages: mine
            .into_iter()
            .take(BATCH)
            .map(|(_, message)| message)
            .collect(),
        agents: agent_names().unwrap_or_default(),
        notes: notes(&request.hub)?,
        noted,
    };
    println!("{}", serde_json::to_string(&response)?);
    Ok(())
}

fn call(machine: &Machine, request: &Request) -> Result<Response> {
    let program = machine
        .command
        .as_deref()
        .map_or_else(|| "herdr-shepherd".to_owned(), process::quote);
    // A non-interactive SSH shell can have a short PATH.
    let remote = format!(
        "PATH=\"$PATH:$HOME/.local/bin:$HOME/.cargo/bin:/usr/local/bin\" {program} --bridge-serve"
    );
    let output = process::output_with_input(
        Command::new("ssh").args([
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=5",
            "--",
            &machine.ssh,
            &remote,
        ]),
        serde_json::to_vec(request)?,
        SSH_LIMIT,
        MAX_CALL,
    )?;
    if !output.status.success() {
        let detail = one_line(&String::from_utf8_lossy(&output.stderr).replace('\n', " "));
        // An empty error text means success in the status file.
        return Err(format!("ssh failed with {}. {detail}", output.status).into());
    }
    let response: Response = serde_json::from_slice(&output.stdout)
        .map_err(|_| "The answer of the machine is not valid.")?;
    if response.protocol != PROTOCOL {
        return Err("The machine runs a different version of herdr-shepherd.".into());
    }
    Ok(response)
}

/// Move mail in both directions. A second call confirms what the first fetched.
fn pass(hub: &str, name: &str, machine: &Machine, status: &mut Status) -> Result<()> {
    let allowed = machine.may_write_to.clone().unwrap_or_default();
    expire(name)?;
    let mut results = Vec::new();
    let mut noted = Vec::new();
    for round in 0..2 {
        let request = Request {
            protocol: PROTOCOL,
            hub: hub.into(),
            machine: name.into(),
            allowed: allowed.clone(),
            // The second call only confirms.
            messages: if round == 0 {
                pending(name)
                    .into_iter()
                    .take(BATCH)
                    .map(|(_, message)| message)
                    .collect()
            } else {
                Vec::new()
            },
            results,
            notes: notes(name)?,
            noted,
        };
        let response = call(machine, &request)?;
        status.contact = now();
        status.waiting = response.waiting;
        status.agents = response
            .agents
            .into_iter()
            .filter(|agent| agent_name(agent).is_ok())
            .collect();
        settle(name, &response.results)?;
        confirm(name, &response.noted)?;
        noted = apply(name, &response.notes)?;
        results = Vec::new();
        if round == 1 {
            break;
        }
        for message in response.messages.iter().take(BATCH) {
            let Some(verdict) = accept(name, message, Some(&allowed)) else {
                continue;
            };
            if let Some(reason) = verdict.refused {
                record_refused(name, message, reason)?;
            }
            results.push(verdict);
        }
        if results.is_empty() && noted.is_empty() {
            break;
        }
    }
    Ok(())
}

/// Keep the headers for --bridge-status. A machine cannot fill the disk.
fn record_refused(machine: &str, message: &Message, reason: Refusal) -> Result<()> {
    let folder = state()?.join("bridge/refused").join(machine);
    if files(&folder, ".json").len() >= MAX_REFUSED {
        return Ok(());
    }
    write_atomic(
        &folder.join(format!("{}.json", message.id)),
        &Message {
            id: message.id.clone(),
            from: one_line(&message.from),
            to: one_line(&message.to),
            task: one_line(&message.task),
            text: String::new(),
            created: now(),
            reason: Some(reason.text().into()),
            reply_to: None,
            delivered: 0,
            pointed: 0,
            read: 0,
        },
    )
}

fn status_path(machine: &str) -> Result<PathBuf> {
    Ok(state()?.join(format!("bridge/status/{machine}.json")))
}

fn status_of(machine: &str) -> Status {
    status_path(machine)
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|text| serde_json::from_slice(&text).ok())
        .unwrap_or_default()
}

/// Whether ssh may call the machine. A call can start a machine that is off.
fn is_on(machine: &Machine) -> Result<bool> {
    let Some(check) = &machine.only_if else {
        return Ok(true);
    };
    let output = process::output(Command::new("/bin/sh").args(["-c", check]), SSH_LIMIT)
        .map_err(|error| format!("only_if failed. {error}"))?;
    Ok(output.status.success())
}

/// One pass for one machine. Records the result and returns the error.
fn visit(hub: &str, name: &str, machine: &Machine) -> String {
    let mut status = status_of(name);
    let before = (status.off, status.error.clone());
    let result = is_on(machine).and_then(|on| {
        status.off = !on;
        if on {
            pass(hub, name, machine, &mut status)
        } else {
            expire(name)
        }
    });
    status.error = result
        .err()
        .map(|error| one_line(&error.to_string()))
        .unwrap_or_default();
    if (status.off, &status.error) != (before.0, &before.1) {
        match status.error.as_str() {
            "" if status.off => println!("{name}: off."),
            "" => println!("{name}: connected again."),
            error => println!("{name}: {error}"),
        }
    }
    // The service appends to its log without an end.
    if let Ok(log) = log_path().and_then(|path| Ok(OpenOptions::new().append(true).open(path)?))
        && log.metadata().is_ok_and(|data| data.len() > 1024 * 1024)
    {
        let _ = log.set_len(0);
    }
    if let Err(error) = status_path(name).and_then(|path| write_atomic(&path, &status)) {
        eprintln!("herdr-shepherd: {error}");
    }
    status.error
}

pub fn run(once: bool) -> Result<()> {
    let config = config()?.ok_or_else(|| {
        format!(
            "The bridge needs {}.",
            config_path().unwrap_or_default().display()
        )
    })?;
    let mut lock = lock("lock")?.ok_or("A bridge already runs.")?;
    lock.set_len(0)?;
    lock.write_all(VERSION.as_bytes())?;
    if !once {
        println!(
            "The bridge runs for {}. Ctrl+C stops it.",
            config
                .machines
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    // One thread per machine, so a silent machine delays no other.
    let failed = thread::scope(|scope| {
        let threads: Vec<_> = config
            .machines
            .iter()
            .map(|(name, machine)| {
                let hub = &config.name;
                scope.spawn(move || {
                    loop {
                        let error = visit(hub, name, machine);
                        if once {
                            return !error.is_empty();
                        }
                        thread::sleep(PAUSE);
                    }
                })
            })
            .collect();
        threads
            .into_iter()
            .filter_map(|thread| thread.join().ok())
            .filter(|failed| *failed)
            .count()
    });
    if failed > 0 {
        return Err(format!("{failed} machine(s) did not answer correctly.").into());
    }
    Ok(())
}

fn refusals(machine: &str) -> Result<()> {
    let state = state()?;
    let out = files(&outbox(machine)?, ".failed.json")
        .into_iter()
        .map(|path| ("to", path));
    let into = files(&state.join("bridge/refused").join(machine), ".json")
        .into_iter()
        .map(|path| ("from", path));
    for (direction, path) in out.chain(into) {
        if let Some(message) = load(&path) {
            println!(
                "  refused {direction} {machine}: {} {} -> {}: {}",
                one_line(&message.id),
                one_line(&message.from),
                one_line(&message.to),
                one_line(message.reason.as_deref().unwrap_or(""))
            );
        }
    }
    Ok(())
}

pub fn status() -> Result<()> {
    if let Some(config) = config()? {
        let runs = runs()?;
        println!("The bridge {}.", if runs { "runs" } else { "does not run" });
        // An update replaces the file, but not the process.
        let version = fs::read_to_string(state()?.join("bridge/lock")).unwrap_or_default();
        if runs && version != VERSION {
            println!("It runs another version than {VERSION}. Restart it to use the update.");
        }
        for name in config.machines.keys() {
            expire(name)?;
            let status = status_of(name);
            let reach = match status.error.as_str() {
                "" if status.off => "off".to_owned(),
                "" if status.contact > 0 => "reachable".to_owned(),
                "" => "not contacted".to_owned(),
                error => format!("unreachable: {error}"),
            };
            println!(
                "{name}: {reach}. Last contact: {}. Waiting: {} to {name}, {} from {name}.",
                ago(status.contact),
                pending(name).len(),
                status.waiting
            );
            refusals(name)?;
        }
    } else if let Some(peer) = peer() {
        expire(&peer.hub)?;
        let contact = state()?
            .join("bridge/peer.json")
            .metadata()?
            .modified()?
            .duration_since(UNIX_EPOCH)?
            .as_millis();
        println!(
            "{}: hub. Last contact: {}. Waiting: {} to {}.",
            peer.hub,
            ago(contact),
            pending(&peer.hub).len(),
            peer.hub
        );
        refusals(&peer.hub)?;
    } else {
        println!("No bridge is configured.");
    }
    Ok(())
}
