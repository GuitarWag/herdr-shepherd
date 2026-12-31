use crate::{Result, package_root, process, string, template};
use std::{
    env,
    path::PathBuf,
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const HELP: &str = "usage: herdr-shepherd [<task>] [options]
       herdr-shepherd
       herdr-shepherd --interactive [--dry-run]
       herdr-shepherd --install [check]
       herdr-shepherd --close TASK [--force] [--dry-run]
       herdr-shepherd --hold | --resume
       herdr-shepherd --reply ID [--message TEXT]
       herdr-shepherd --status ID | --thread ID
       herdr-shepherd --unread | --clean [--dry-run]
       herdr-shepherd --bridge [--once] | --bridge-status
       herdr-shepherd --bridge-service install|remove|status
       herdr-shepherd focus PANE|AGENT
       hs --template NAME [--branch-name BRANCH] [--destination PATH]
  -h, --help                     Show this help.
  --interactive                  Open the launcher. Piped input uses text prompts.
  --add-worker                   Use the current herdr pane as a worker.
  --add-workers N                Open N more workers beside the boss of a running team, with
                                 the worker agent, model and effort level of the team.
  --director                     Start a director that manages bosses, with no workers.
  --under NAME                   Report this boss to the director NAME-director.
  --team                         Show the team across tabs.
  --json                         Use JSON with --team.
  --send boss|wN|NAME[@MACHINE]  Store a message and point the agent at it.
  --reply ID                     Answer the sender of a message.
  --message TEXT                 The text for --send or --reply. Default: standard input.
  --read [ID]                    Print a message, or list unread messages for this pane.
  --boss-agent AGENT[:MODEL]     claude, codex, pi or opencode. Default: claude.
  --worker-agent AGENT[:MODEL]   Repeat for an ordered list of workers.
  --workers N                    0 through 9999. Default: 3, or the worker list length.
  --cwd PATH                     Default: the current directory.
  --workspace ID                 Open the team tab in this herdr workspace.
                                 Default: the focused workspace.
  --template NAME                Start the team from a template in
                                 ~/.config/herdr-shepherd/templates.yaml.
  --branch-name BRANCH           Start the team in a new git worktree on BRANCH.
  --destination PATH             The worktree folder. Default: <repo>-<branch>.
  --boss-model M                 Override the boss model.
  --worker-model M               Override every worker model.
  --model M                      Override all models.
  --boss-effort LEVEL            The effort level of the boss.
  --worker-effort LEVEL          The effort level of all workers. Repeat for one level for
                                 each worker, in order. default keeps the agent's own level.
                                 claude: low, medium, high, xhigh, max. pi: off, minimal, low,
                                 medium, high, xhigh. codex: minimal through persistent, by
                                 model. opencode has no effort level.
  --dry-run                      Print commands without creating panes.
  --version                      Print the package version.
  --install [check]              Install or check the command and skill links.
  --close TASK                   End a team: show its unread mail, keep its mailbox in
                                 closed/<task>/, and close its panes. Files, branches and
                                 worktrees stay. --force also closes agents that work.
  --hold                         Hold all mail: store messages and type no pointers.
  --resume                       End the hold and point each agent at its held mail.
  --status ID                    Show when a message was sent, pointed at and read.
  --thread ID                    Print a message with all its replies, in order.
  --unread                       List the unread mail of all tasks whose receiver is gone.
  --clean [--dry-run]            Delete old mail of all tasks. After the first run, a send
                                 starts the cleanup in the background once a day.
  focus PANE|AGENT               Show a pane such as w15:pG, or a named agent.
  --bridge [--once]              On the hub, move mail to and from other machines.
  --bridge-service install       Run the bridge as a service of this user (launchd or
                                 systemd). remove and status undo and check it.
  --bridge-status                Show each machine, waiting mail and refused mail.
                                 Config: ~/.config/herdr-shepherd/bridge.yaml.

One --worker-agent applies to all workers. Multiple entries define each worker.
A model in an agent entry overrides --boss-model, --worker-model, and --model.
No arguments opens the board when input and output use a terminal.
An explicit worker count must match a list with multiple entries.
--team accepts only --json. --add-worker and --add-workers reject boss options and --workers.
--team, --add-worker, --add-workers, --send and --read infer the task from the boss in the current folder.
Messages live in ~/.local/state/herdr-shepherd/mail/<task>/.
The cleanup deletes a message 7 days after it was read, and an unread message after 30 days.
An unread message that it deletes leaves a line in ~/.local/state/herdr-shepherd/log/deleted.jsonl.
A new team with the same task name starts with an empty mailbox. The old one moves to closed/<task>/.
A task with a live agent, or text on standard input without --send, starts no team.
--director uses --boss-agent and --boss-model and rejects worker options.
Running agents cannot change their model, folder, or agent type when they join.
Claude defaults: fable for the boss, opus for workers.
Codex defaults: gpt-6-astra for the boss, gpt-6.1-sol for workers.
pi uses its configured default model. opencode without a model uses its own default.
A template has repo, and optional base, boss, workers, boss_effort and worker_efforts.
Options override it. A level in a template applies only to the agents of the template.
--branch-name reuses a branch from local or origin, or makes it from the base.
The task name defaults to the branch name, and then to the template name.";

#[derive(Clone, Copy, PartialEq)]
pub enum Operation {
    Create,
    Join,
    AddWorkers,
    Team,
    Send,
    Reply,
    Read,
}

pub struct Options {
    pub task: String,
    pub cwd: PathBuf,
    pub operation: Operation,
    pub dry: bool,
    pub json: bool,
    pub boss_agent: String,
    pub worker_agents: Vec<String>,
    /// The --add-workers number.
    pub added: usize,
    /// The model from each --worker-agent entry. An empty string means no entry model.
    pub worker_models: Vec<String>,
    pub boss_model: String,
    pub worker_model: String,
    /// An empty effort level keeps the level of the agent.
    pub boss_effort: String,
    pub worker_efforts: Vec<String>,
    pub change_directory: bool,
    /// The --send target, and the message ID of --read or --reply.
    pub to: String,
    pub message: Option<String>,
    pub message_id: Option<String>,
    pub director: bool,
    /// The task of the director that this boss reports to.
    pub under: String,
    pub worktree: Option<template::Worktree>,
    /// The herdr workspace ID for the team tab. Empty means the focused workspace.
    pub workspace: String,
}

/// The agent commands that shepherd starts. herdr reports each agent under the same name.
pub const AGENTS: [&str; 4] = ["claude", "codex", "pi", "opencode"];

pub fn agent(value: &str) -> Result<()> {
    if AGENTS.contains(&value) {
        Ok(())
    } else {
        Err(format!("unsupported agent: {value}").into())
    }
}

/// Refuse a level that the agent does not know. Claude Code and Codex start
/// with a wrong level and give no error.
pub fn check_effort(agent: &str, level: &str) -> Result<()> {
    let levels: &[&str] = match agent {
        _ if level.is_empty() => return Ok(()),
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "codex" => &[
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
        ],
        "pi" => &["off", "minimal", "low", "medium", "high", "xhigh"],
        _ => {
            return Err(format!(
                "{agent} has no option for an effort level. Set the level in its own configuration."
            )
            .into());
        }
    };
    if !levels.contains(&level) {
        return Err(format!(
            "{agent} has no effort level {level}. Levels: {}",
            levels.join(", ")
        )
        .into());
    }
    Ok(())
}

/// The word `default` lets a list skip a worker.
fn effort(level: &str) -> String {
    if level == "default" { "" } else { level }.to_owned()
}

/// Split `AGENT[:MODEL]`. The agent rejects an unknown model itself.
pub fn agent_entry(value: &str) -> Result<(String, String)> {
    let (name, model) = value.split_once(':').unwrap_or((value, ""));
    agent(name)?;
    if value.contains(':') && model.is_empty() {
        return Err(format!("The agent entry {value} has no model after the colon.").into());
    }
    Ok((name.to_owned(), model.to_owned()))
}

pub fn task_name(value: &str) -> Result<()> {
    // A leading dot allows `..`, which leaves the mail folder.
    if !value.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(
            "The task name starts with a letter or digit and accepts dot, dash and underscore."
                .into(),
        );
    }
    Ok(())
}

pub fn worker_count(value: &str) -> Result<usize> {
    if value.is_empty() || value.len() > 4 || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err("--workers accepts a whole number from 0 through 9999".into());
    }
    Ok(value.parse()?)
}

pub fn parse(args: &[String]) -> Result<Option<Options>> {
    let mut options = Options {
        task: String::new(),
        cwd: env::current_dir()?,
        operation: Operation::Create,
        dry: false,
        json: false,
        boss_agent: "claude".into(),
        worker_agents: Vec::new(),
        added: 0,
        worker_models: Vec::new(),
        boss_model: String::new(),
        worker_model: String::new(),
        boss_effort: String::new(),
        worker_efforts: Vec::new(),
        change_directory: false,
        to: String::new(),
        message: None,
        message_id: None,
        director: false,
        under: String::new(),
        worktree: None,
        workspace: String::new(),
    };
    let mut template_name = String::new();
    let mut branch = String::new();
    let mut destination = String::new();
    let mut workers: Option<String> = None;
    let mut boss_entry = String::new();
    let mut worker_entries = Vec::new();
    let mut create_options = false;
    let mut worker_options = false;
    let mut index = 0;
    while index < args.len() {
        let option = args[index].as_str();
        match option {
            "--workers" | "--cwd" | "--boss-agent" | "--worker-agent" | "--boss-model"
            | "--worker-model" | "--model" | "--under" | "--template" | "--branch-name"
            | "--destination" | "--workspace" | "--boss-effort" | "--worker-effort" => {
                index += 1;
                let value = args
                    .get(index)
                    .filter(|value| !value.is_empty() && !value.starts_with("--"))
                    .ok_or_else(|| format!("{option} requires a value"))?;
                match option {
                    "--workers" | "--boss-agent" | "--boss-model" | "--under" | "--template"
                    | "--branch-name" | "--destination" | "--workspace" | "--boss-effort" => {
                        create_options = true
                    }
                    "--cwd" => options.change_directory = true,
                    _ => worker_options = true,
                }
                match option {
                    "--workers" => workers = Some(value.clone()),
                    "--cwd" => options.cwd = value.into(),
                    "--boss-agent" => boss_entry = value.clone(),
                    "--worker-agent" => worker_entries.push(value.clone()),
                    "--boss-model" => options.boss_model = value.clone(),
                    "--worker-model" => options.worker_model = value.clone(),
                    "--boss-effort" => options.boss_effort = effort(value),
                    "--worker-effort" => options.worker_efforts.push(effort(value)),
                    "--under" => options.under = value.clone(),
                    "--template" => template_name = value.clone(),
                    "--branch-name" => branch = value.clone(),
                    "--destination" => destination = value.clone(),
                    "--workspace" => options.workspace = value.clone(),
                    _ => {
                        options.boss_model = value.clone();
                        options.worker_model = value.clone();
                    }
                }
            }
            "--team" | "--add-worker" | "--add-workers" | "--send" | "--reply" | "--read" => {
                if options.operation != Operation::Create {
                    return Err(
                        "select one of --add-worker, --add-workers, --team, --send, --reply and --read".into(),
                    );
                }
                options.operation = match option {
                    "--team" => Operation::Team,
                    "--add-worker" => Operation::Join,
                    "--add-workers" => {
                        index += 1;
                        options.added = args
                            .get(index)
                            .and_then(|value| worker_count(value).ok())
                            .filter(|count| *count > 0)
                            .ok_or("--add-workers requires a number from 1 through 9999")?;
                        Operation::AddWorkers
                    }
                    "--send" => {
                        index += 1;
                        options.to = args
                            .get(index)
                            .filter(|value| !value.is_empty() && !value.starts_with('-'))
                            .ok_or("--send requires a target: boss, wN or an agent name")?
                            .clone();
                        Operation::Send
                    }
                    "--reply" => {
                        index += 1;
                        let id = args.get(index).ok_or("--reply requires a message ID")?;
                        options.message_id = Some(id.clone());
                        Operation::Reply
                    }
                    _ => {
                        if let Some(value) = args
                            .get(index + 1)
                            .filter(|value| !value.is_empty() && !value.starts_with('-'))
                        {
                            index += 1;
                            options.message_id = Some(value.clone());
                        }
                        Operation::Read
                    }
                };
            }
            "--message" => {
                index += 1;
                let value = args.get(index).ok_or("--message requires a value")?;
                options.message = Some(value.clone());
            }
            "--director" => options.director = true,
            "--json" => options.json = true,
            "--dry-run" => options.dry = true,
            "--version" => {
                println!("herdr-shepherd {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{HELP}");
                return Ok(None);
            }
            value if value.starts_with('-') => {
                return Err(format!("unknown option: {value}").into());
            }
            value if options.task.is_empty() => options.task = value.into(),
            _ => return Err("supply one task name".into()),
        }
        index += 1;
    }
    let mut base = None;
    if !template_name.is_empty() {
        if options.change_directory {
            return Err("--template sets the folder. Do not pass --cwd.".into());
        }
        let template = template::load(&template_name)?;
        options.cwd = template::expand_home(&template.repo)?;
        base = template.base;
        // A level fits the agent that the template names, not another one.
        if boss_entry.is_empty() {
            boss_entry = template.boss.unwrap_or_default();
            if !args.iter().any(|arg| arg == "--boss-effort") {
                options.boss_effort = effort(&template.boss_effort.unwrap_or_default());
            }
        }
        if worker_entries.is_empty() && options.worker_efforts.is_empty() {
            let levels = template.worker_efforts.unwrap_or_default();
            options.worker_efforts = levels.iter().map(|level| effort(level)).collect();
        }
        if let Some(entries) = template.workers.filter(|_| worker_entries.is_empty()) {
            workers.get_or_insert(entries.len().to_string());
            worker_entries = entries;
        }
    }
    if !destination.is_empty() && branch.is_empty() {
        return Err("--destination requires --branch-name".into());
    }
    if options.task.is_empty() && options.operation == Operation::Create {
        options.task = if !branch.is_empty() {
            template::slug(&branch)
        } else {
            template_name.clone()
        };
        if options.task.is_empty() {
            return Err(HELP.into());
        }
    }
    if !options.task.is_empty() {
        task_name(&options.task)?;
    }
    if !boss_entry.is_empty() {
        let (name, model) = agent_entry(&boss_entry)?;
        options.boss_agent = name;
        if !model.is_empty() {
            options.boss_model = model;
        }
    }
    for entry in &worker_entries {
        let (name, model) = agent_entry(entry)?;
        options.worker_agents.push(name);
        options.worker_models.push(model);
    }
    if !options.cwd.is_dir() {
        return Err(format!("no such directory: {}", options.cwd.display()).into());
    }
    options.cwd = options.cwd.canonicalize()?;
    if !branch.is_empty() {
        let path = if destination.is_empty() {
            let name = options
                .cwd
                .file_name()
                .ok_or("The repo folder has no name.")?;
            options.cwd.with_file_name(format!(
                "{}-{}",
                name.to_string_lossy(),
                template::slug(&branch)
            ))
        } else {
            env::current_dir()?.join(template::expand_home(&destination)?)
        };
        options.worktree = Some(template::Worktree {
            repo: std::mem::replace(&mut options.cwd, path.clone()),
            base,
            branch,
            path,
        });
    }
    if options.json && options.operation != Operation::Team {
        return Err("--json requires --team".into());
    }
    if options.director && options.operation != Operation::Create {
        return Err("--director starts a new director".into());
    }
    if !options.under.is_empty() {
        task_name(&options.under)?;
        if options.under == options.task {
            return Err("--under names another task, not this team".into());
        }
        if options.director {
            return Err("--under requires a boss, not --director".into());
        }
    }
    if options.message.is_some() && !matches!(options.operation, Operation::Send | Operation::Reply)
    {
        return Err("--message requires --send or --reply".into());
    }
    match options.operation {
        Operation::Team
            if create_options || worker_options || options.change_directory || options.dry =>
        {
            return Err("--team accepts only --json".into());
        }
        Operation::Send | Operation::Reply | Operation::Read
            if create_options || worker_options =>
        {
            return Err(
                "--send, --reply and --read accept only --cwd, --message and --dry-run".into(),
            );
        }
        Operation::Join => {
            if create_options {
                return Err("--add-worker does not accept boss options or --workers".into());
            }
            if options.worker_agents.len() > 1 || options.worker_efforts.len() > 1 {
                return Err(
                    "--add-worker accepts one --worker-agent and one --worker-effort".into(),
                );
            }
        }
        Operation::AddWorkers => {
            if create_options {
                return Err("--add-workers does not accept boss options or --workers".into());
            }
            if options.worker_agents.len() > 1 && options.worker_agents.len() != options.added {
                return Err("--add-workers must match the number of --worker-agent entries".into());
            }
        }
        Operation::Create if options.director => {
            if workers.is_some() || worker_options {
                return Err("--director accepts no workers or worker options".into());
            }
            check_effort(&options.boss_agent, &options.boss_effort)?;
        }
        Operation::Create => {
            let count = if let Some(value) = workers {
                worker_count(&value)?
            } else if options.worker_agents.len() > 1 {
                options.worker_agents.len()
            } else {
                3
            };
            if count > 9999 {
                return Err("The worker count exceeds 9999.".into());
            }
            if options.worker_agents.len() > 1 && options.worker_agents.len() != count {
                return Err("--workers must match the number of --worker-agent entries".into());
            }
            if options.worker_agents.len() <= 1 {
                let selected = options
                    .worker_agents
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "claude".into());
                let model = options.worker_models.first().cloned().unwrap_or_default();
                options.worker_agents = vec![selected; count];
                options.worker_models = vec![model; count];
            }
            check_effort(&options.boss_agent, &options.boss_effort)?;
            options.expand_efforts()?;
        }
        _ => {}
    }
    Ok(Some(options))
}

/// The opencode 2 terminal interface has no model option and ignores the
/// configured model. A session that `opencode run -m` creates keeps its model,
/// so this command creates the session before the interface opens it.
pub fn opencode_session(args: &[String], model: &str) -> Option<Vec<String>> {
    if args.first().map(String::as_str) != Some("opencode") || model.is_empty() {
        return None;
    }
    let session = args.iter().skip_while(|arg| *arg != "--session").nth(1)?;
    Some(
        [
            "opencode",
            "run",
            "--auto",
            "-m",
            model,
            "--session",
            session,
            "Reply with the word ready.",
        ]
        .map(String::from)
        .to_vec(),
    )
}

impl Options {
    /// Give each worker its effort level, and check it.
    pub fn expand_efforts(&mut self) -> Result<()> {
        let count = self.worker_agents.len();
        if self.worker_efforts.len() <= 1 {
            let level = self.worker_efforts.pop().unwrap_or_default();
            self.worker_efforts = vec![level; count];
        }
        if self.worker_efforts.len() != count {
            return Err(format!(
                "Give one effort level for all workers, or one for each of the {count} workers."
            )
            .into());
        }
        for (agent, level) in self.worker_agents.iter().zip(&self.worker_efforts) {
            check_effort(agent, level)?;
        }
        Ok(())
    }

    pub fn worker_effort(&self, index: usize) -> &str {
        self.worker_efforts.get(index).map_or("", String::as_str)
    }

    /// The entry model wins over --worker-model and --model.
    pub fn worker_model(&self, index: usize) -> &str {
        match self.worker_models.get(index) {
            Some(model) if !model.is_empty() => model,
            _ => &self.worker_model,
        }
    }
}

/// The model for an agent role when no option selects one.
/// An empty string lets the agent use its own configured default.
pub fn default_model(agent: &str, lead: bool) -> &'static str {
    match (agent, lead) {
        ("claude", true) => "fable",
        ("claude", false) => "opus",
        ("codex", true) => "gpt-6-astra",
        ("codex", false) => "gpt-6.1-sol",
        _ => "",
    }
}

pub fn launch_args(
    options: &Options,
    agent: &str,
    name: &str,
    model: &str,
    effort: &str,
) -> Result<Vec<String>> {
    check_effort(agent, effort)?;
    let director = options.director;
    let boss = director || name == format!("{}-boss", options.task);
    let skill = package_root()?.join("skills/herdr-shepherd/SKILL.md");
    let mut prompt = format!(
        "Read the herdr-shepherd skill at {}. You are {name}.",
        skill.display()
    );
    if director {
        prompt += &format!(
            " You are the director for {task}. You manage bosses, not workers. \
Start a team with: herdr-shepherd TASK --cwd PATH --under {task}. \
Send decisions with: herdr-shepherd {task} --send TASK-boss. \
Do not wait for a boss to finish. Do not send messages to workers. \
List your messages with: herdr-shepherd {task} --read. Wait for the user's task.",
            task = options.task
        );
    } else if boss {
        prompt += &format!(
            " You are the boss for {} with {} workers named {}-wN. Wait for the user's task.",
            options.task,
            options.worker_agents.len(),
            options.task
        );
        if !options.under.is_empty() {
            prompt += &format!(
                " Your director is {under}-director. \
Send milestones, blockers and results with: herdr-shepherd {task} --send {under}-director. \
Run herdr-shepherd {task} --read between worker rounds.",
                under = options.under,
                task = options.task
            );
        }
    } else {
        prompt += &format!(
            " Your boss is {task}-boss. End your turn now. The boss sends your task as input in this pane. \
Do not poll for messages and do not run wait loops. \
Report each result with: herdr-shepherd {task} --send boss --message \"RESULT\".",
            task = options.task
        );
    }
    let model = if model.is_empty() {
        default_model(agent, boss)
    } else {
        model
    };
    let mut args = Vec::new();
    args.push(agent.to_owned());
    match agent {
        "claude" | "pi" => args.extend(["--name".into(), name.into()]),
        "codex" => args.push("--approve-for-me".into()),
        _ => args.push("--auto".into()),
    }
    if agent == "opencode" {
        if !model.is_empty() {
            let millis = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
            let label: String = name.chars().filter(char::is_ascii_alphanumeric).collect();
            args.extend(["--session".into(), format!("ses_{label}{millis}")]);
        }
        args.push("--prompt".into());
    } else if !model.is_empty() {
        args.extend(["--model".into(), model.into()]);
    }
    match agent {
        _ if effort.is_empty() => {}
        "claude" => args.extend(["--effort".into(), effort.into()]),
        "pi" => args.extend(["--thinking".into(), effort.into()]),
        _ => args.extend(["-c".into(), format!("model_reasoning_effort={effort}")]),
    }
    args.push(prompt);
    Ok(args)
}

type Split = (usize, Option<usize>, &'static str, f64);

/// The most worker rows in one column. More workers add columns.
const COLUMN_ROWS: usize = 4;

/// The splits for `count` worker panes, in creation order, as
/// (worker index, parent worker or None for the boss, direction, ratio).
/// herdr gives the parent pane `ratio` of the space. Workers fill the columns
/// in order, and each column and each row gets an equal share.
pub fn layout(count: usize) -> Vec<Split> {
    let columns = count.div_ceil(COLUMN_ROWS);
    // The first `count % columns` columns hold one more worker.
    let rows = |column: usize| count / columns + usize::from(column < count % columns);
    let first = |column: usize| (0..column).map(rows).sum::<usize>();
    let mut splits = Vec::new();
    for column in 0..columns {
        let (parent, ratio) = match column {
            0 => (None, 0.35),
            _ => (Some(first(column - 1)), 1.0 / (columns - column + 1) as f64),
        };
        splits.push((first(column), parent, "right", ratio));
    }
    for column in 0..columns {
        let top = first(column);
        for row in 1..rows(column) {
            let ratio = 1.0 / (rows(column) - row + 1) as f64;
            splits.push((top + row, Some(top + row - 1), "down", ratio));
        }
    }
    splits
}

/// Open the panes of `splits`. A split without a parent divides `root`.
pub fn split_panes(root: &str, splits: &[Split], cwd: &str, dry: bool) -> Result<Vec<String>> {
    let mut panes = vec![String::new(); splits.len()];
    for (index, parent, direction, ratio) in splits {
        let source = parent.map_or(root, |parent| panes[parent].as_str());
        let ratio = format!("{ratio:.4}");
        let split = [
            "pane",
            "split",
            source,
            "--direction",
            direction,
            "--ratio",
            &ratio,
            "--cwd",
            cwd,
            "--no-focus",
        ];
        panes[*index] = if dry {
            process::run(true, &split)?;
            format!("<w{}>", index + 1)
        } else {
            string(&process::herdr(&split)?["pane"], "pane_id")?.to_owned()
        };
    }
    Ok(panes)
}

/// Start the worker `index` of the options in a pane, and register it.
pub fn start_worker(options: &Options, index: usize, pane: &str, number: u64) -> Result<()> {
    let agent = &options.worker_agents[index];
    let name = format!("{}-w{number}", options.task);
    process::run(options.dry, &["pane", "rename", pane, &name])?;
    launch(
        options,
        pane,
        agent,
        &name,
        options.worker_model(index),
        options.worker_effort(index),
    )?;
    rename_agent(options, pane, &name)?;
    println!("w{number}    {pane}  {agent}");
    Ok(())
}

/// The shell discards input that arrives before its line editor starts.
/// A rendered prompt shows that the line editor is ready.
pub fn wait_for_prompt(pane: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = process::output(
            Command::new("herdr").args(["pane", "read", pane, "--source", "visible"]),
            Duration::from_secs(10),
        )?;
        if screen.status.success() && !screen.stdout.iter().all(u8::is_ascii_whitespace) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            eprintln!("warning: the pane {pane} shows no shell prompt after 15 seconds.");
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn launch(
    options: &Options,
    pane: &str,
    agent: &str,
    name: &str,
    model: &str,
    effort: &str,
) -> Result<()> {
    let args = launch_args(options, agent, name, model, effort)?;
    let mut command = process::shell_command(&args);
    if let Some(session) = opencode_session(&args, model) {
        command = format!("{} && {command}", process::shell_command(&session));
    }
    if !options.dry {
        wait_for_prompt(pane)?;
    }
    process::run(options.dry, &["pane", "send-text", pane, &command])?;
    process::run(options.dry, &["pane", "send-keys", pane, "Enter"])
}

/// Name the agent in a pane after it starts.
/// herdr knows an agent only once its process runs, so the first tries can fail with "not found".
fn rename_agent(options: &Options, pane: &str, name: &str) -> Result<()> {
    let args = ["agent", "rename", pane, name];
    if options.dry {
        return process::run(true, &args);
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match process::run(false, &args) {
            Err(error) if error.to_string().contains("not found") && Instant::now() < deadline => {
                thread::sleep(Duration::from_secs(1));
            }
            result => return result,
        }
    }
}

pub fn create(options: &Options) -> Result<()> {
    package_root()?;
    if !options.dry {
        for program in std::iter::once("herdr")
            .chain(std::iter::once(options.boss_agent.as_str()))
            .chain(options.worker_agents.iter().map(String::as_str))
            .chain(options.worktree.as_ref().map(|_| "git"))
        {
            if !process::available(program) {
                return Err(format!("{program} is not on PATH").into());
            }
        }
    }
    if !options.dry {
        // Fail before the worktree exists.
        if !options.workspace.is_empty() {
            process::herdr(&["workspace", "get", &options.workspace])?;
        }
        // Every team of one task shares a mailbox, and launch moves it away.
        let agents = process::herdr(&["agent", "list"])?;
        let live = agents["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|agent| crate::optional(agent, "name"))
            .find(|name| {
                crate::view::team_name(name).is_some_and(|(task, _)| task == options.task)
            });
        if let Some(other) = live {
            return Err(format!(
                "{other} already uses the task {task}. Choose another task name, or use the \
                 live team: herdr-shepherd {task} --send NAME, --team or --add-worker.",
                task = options.task
            )
            .into());
        }
    }
    if let Some(worktree) = &options.worktree {
        worktree.create(options.dry)?;
    }
    let cwd = options
        .cwd
        .to_str()
        .ok_or("The folder path must use UTF-8.")?;
    let mut tab_args = vec!["tab", "create"];
    if !options.workspace.is_empty() {
        tab_args.extend(["--workspace", &options.workspace]);
    }
    tab_args.extend(["--label", &options.task, "--cwd", cwd, "--focus"]);
    let boss = if options.dry {
        println!("Dry run. No panes are created.");
        process::run(true, &tab_args)?;
        "<boss>".to_owned()
    } else {
        string(&process::herdr(&tab_args)?["root_pane"], "pane_id")?.to_owned()
    };
    if !options.dry {
        crate::trace::archive(&options.task)?;
        crate::view::set_director(&options.task, &options.under)?;
        crate::join::record(options)?;
    }
    let role = if options.director { "director" } else { "boss" };
    let name = format!("{}-{role}", options.task);
    process::run(options.dry, &["pane", "rename", &boss, &name])?;
    launch(
        options,
        &boss,
        &options.boss_agent,
        &name,
        &options.boss_model,
        &options.boss_effort,
    )?;
    rename_agent(options, &boss, &name)?;
    println!("{role}  {boss}  {}", options.boss_agent);
    // Create every pane first, then start the agents in worker order.
    let splits = layout(options.worker_agents.len());
    let panes = split_panes(&boss, &splits, cwd, options.dry)?;
    for (index, pane) in panes.iter().enumerate() {
        start_worker(options, index, pane, index as u64 + 1)?;
    }
    // w1 is in the first column, so its left neighbor is the boss.
    let previous = panes.first().cloned().unwrap_or(boss);
    if !options.dry {
        let _ = process::herdr(&["pane", "focus", "--direction", "left", "--pane", &previous]);
        if options.director {
            println!("The director runs {}.", options.boss_agent);
        } else if options.worker_agents.is_empty() {
            println!("No workers. The boss runs {}.", options.boss_agent);
        } else {
            println!(
                "Workers: {}-w1 through {}-w{}. Use the herdr-shepherd skill to send work.",
                options.task,
                options.task,
                options.worker_agents.len()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::layout;

    #[test]
    fn layout_gives_columns_of_equal_rows() {
        assert!(layout(0).is_empty());
        let three = layout(3);
        assert_eq!(three[0], (0, None, "right", 0.35));
        assert_eq!(three[1], (1, Some(0), "down", 1.0 / 3.0));
        assert_eq!(three[2], (2, Some(1), "down", 0.5));
        let eight = layout(8);
        assert_eq!(
            eight[..2],
            [(0, None, "right", 0.35), (4, Some(0), "right", 0.5)]
        );
        assert_eq!(eight[2], (1, Some(0), "down", 0.25));
        assert_eq!(eight[5], (5, Some(4), "down", 0.25));
        assert_eq!(eight.len(), 8);
        // Nine workers use three columns of three rows.
        let tops: Vec<_> = layout(9)
            .iter()
            .filter(|s| s.2 == "right")
            .map(|s| s.0)
            .collect();
        assert_eq!(tops, [0, 3, 6]);
    }
}
