use crate::{
    Result,
    cli::{self, Options},
    optional, package_root, process, string, view,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File, OpenOptions},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// What a new worker of a team uses when no option selects it.
#[derive(Serialize, Deserialize, Default)]
pub struct Worker {
    pub agent: String,
    pub model: String,
    pub effort: String,
}

fn record_path(task: &str) -> Result<PathBuf> {
    cli::task_name(task)?;
    Ok(process::home()?
        .join(".local/state/herdr-shepherd/teams")
        .join(format!("{task}.json")))
}

/// Keep the choices for the last worker of a new team.
pub fn record(options: &Options) -> Result<()> {
    let path = record_path(&options.task)?;
    let last = options.worker_agents.len().saturating_sub(1);
    let worker = Worker {
        agent: options.worker_agents.last().cloned().unwrap_or_default(),
        model: options.worker_model(last).to_owned(),
        effort: options.worker_effort(last).to_owned(),
    };
    fs::create_dir_all(path.parent().ok_or("The record path has no parent.")?)?;
    Ok(fs::write(path, serde_json::to_vec(&worker)?)?)
}

/// The recorded worker of a team. A team of an older version has no record,
/// so it uses the agent type of its last worker.
pub fn team_worker(task: &str, last: Option<&Value>) -> Worker {
    record_path(task)
        .ok()
        .and_then(|path| fs::read(path).ok())
        .and_then(|text| serde_json::from_slice::<Worker>(&text).ok())
        .filter(|worker| cli::agent(&worker.agent).is_ok())
        .unwrap_or_else(|| Worker {
            agent: last
                .map(|worker| optional(worker, "agent"))
                .filter(|agent| cli::AGENTS.contains(agent))
                .unwrap_or("claude")
                .to_owned(),
            ..Worker::default()
        })
}

/// Name the agent in a shell pane. herdr 0.8 knows an agent only after its process
/// starts, and exec replaces this process, so a detached shell retries the rename
/// once each second for 60 seconds. herdr exits 0 on an error, so the loop checks
/// the output. The shell receives the lock as its standard input. A copied file
/// descriptor shares the flock, so the next join waits until the rename ends.
fn rename_agent(pane: &str, name: &str, lock: &File) -> Result<()> {
    match process::herdr(&["agent", "rename", pane, name]) {
        Err(error) if error.to_string().contains("not found") => {}
        result => return result.map(drop),
    }
    let script = r#"for _ in $(seq 60); do
  sleep 1
  case $(herdr agent rename "$1" "$2" </dev/null 2>&1) in *'"error"'*) ;; *) exit 0 ;; esac
done"#;
    Command::new("/bin/sh")
        .args(["-c", script, "sh", pane, name])
        .stdin(Stdio::from(lock.try_clone()?))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn registration_lock(task: &str) -> Result<File> {
    let socket = env::var("HERDR_SOCKET_PATH").unwrap_or_default();
    let digest = Sha256::digest(format!("{socket}\0{task}").as_bytes());
    // Match the previous launcher's lock name so both versions serialize joins.
    let uid = unsafe { libc::getuid() };
    let path = env::temp_dir().join(format!("herd-join-{uid}-{digest:x}.lock"));
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = lock.metadata()?;
    if metadata.uid() != uid || !metadata.is_file() {
        return Err(
            "The worker registration lock has a different owner or is not a regular file.".into(),
        );
    }
    lock.lock()?;
    Ok(lock)
}

fn worker_number(name: &str, task: &str) -> Result<Option<u64>> {
    if let Some((subject, role)) = view::team_name(name)
        && subject == task
        && role.starts_with('w')
    {
        return Ok(Some(
            role[1..]
                .parse()
                .map_err(|_| "The worker number is too large.")?,
        ));
    }
    Ok(None)
}

fn boss_of<'a>(agents: &'a [Value], task: &str) -> Result<&'a Value> {
    let name = format!("{task}-boss");
    let bosses: Vec<_> = agents
        .iter()
        .filter(|agent| optional(agent, "name") == name)
        .collect();
    if bosses.len() != 1 || !cli::AGENTS.contains(&optional(bosses[0], "agent")) {
        return Err(format!("Expected one running boss named {name}.").into());
    }
    Ok(bosses[0])
}

/// The highest worker number, or 0.
fn last_number(agents: &[Value], task: &str) -> Result<u64> {
    let mut maximum = 0;
    for agent in agents {
        maximum = maximum.max(worker_number(optional(agent, "name"), task)?.unwrap_or(0));
    }
    Ok(maximum)
}

/// Open more workers beside the boss of a running team.
pub fn add_workers(mut options: Options) -> Result<()> {
    package_root()?;
    let count = options.added;
    let task = options.task.clone();
    // A parallel join must not take the same numbers.
    let _lock = registration_lock(&task)?;
    let response = process::herdr(&["agent", "list"])?;
    let agents = response["agents"]
        .as_array()
        .ok_or("The herdr agent list is missing.")?;
    let boss = boss_of(agents, &task)?;
    let cwd = string(boss, "cwd")?;
    let first = last_number(agents, &task)?
        .checked_add(1)
        .filter(|first| first.checked_add(count as u64).is_some())
        .ok_or("The worker number is too large.")?;
    // A worker that joined from another tab is not beside the boss.
    let mut beside = None;
    for agent in agents {
        if let Some(number) = worker_number(optional(agent, "name"), &task)?
            && optional(agent, "tab_id") == optional(boss, "tab_id")
        {
            beside = beside.max(Some((number, string(agent, "pane_id")?)));
        }
    }
    if options.worker_agents.is_empty() {
        let last = agents.iter().find(|agent| {
            matches!(worker_number(optional(agent, "name"), &task), Ok(Some(n)) if n + 1 == first)
        });
        let team = team_worker(&task, last);
        options.worker_agents.push(team.agent);
        if options.worker_model.is_empty() {
            options.worker_model = team.model;
        }
        if options.worker_efforts.is_empty() {
            options.worker_efforts.push(team.effort);
        }
    }
    if options.worker_agents.len() == 1 {
        options.worker_agents = vec![options.worker_agents.remove(0); count];
        let model = options.worker_models.pop().unwrap_or_default();
        options.worker_models = vec![model; count];
    }
    options.expand_efforts()?;
    for agent in &options.worker_agents {
        if !options.dry && !process::available(agent) {
            return Err(format!("{agent} is not on PATH").into());
        }
    }
    let (root, splits) = match beside {
        None => (string(boss, "pane_id")?, cli::layout(count)),
        // shortcut: one column below the last worker; add columns when teams add over four.
        Some((_, pane)) => {
            let below = |index: usize| {
                let ratio = 1.0 / (count - index + 1) as f64;
                (index, index.checked_sub(1), "down", ratio)
            };
            (pane, (0..count).map(below).collect())
        }
    };
    let panes = cli::split_panes(root, &splits, cwd, options.dry)?;
    for (index, pane) in panes.iter().enumerate() {
        let number = first + index as u64;
        if let Err(error) = cli::start_worker(&options, index, pane, number) {
            for unused in &panes[index + 1..] {
                let _ = process::herdr(&["pane", "close", unused]);
            }
            return Err(format!(
                "{task}-w{number} did not start: {error} Its pane {pane} stays open. \
                 No later worker started."
            )
            .into());
        }
    }
    if options.dry {
        println!("Dry run. No panes are created.");
    } else {
        println!(
            "Added {count} worker(s) to {task}. Send work with: herdr-shepherd {task} --send w{first}"
        );
    }
    Ok(())
}

pub fn run(options: &Options) -> Result<()> {
    package_root()?;
    let pane = env::var("HERDR_PANE_ID")
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or("Run --add-worker from the target herdr pane.")?;
    let lock = registration_lock(&options.task)?;
    let response = process::herdr(&["agent", "list"])?;
    let agents = response["agents"]
        .as_array()
        .ok_or("The herdr agent list is missing.")?;
    let boss_name = format!("{}-boss", options.task);
    let boss = boss_of(agents, &options.task)?;
    if string(boss, "pane_id")? == pane {
        return Err("The boss pane cannot join as its own worker.".into());
    }
    let boss_cwd = optional(boss, "cwd");
    if boss_cwd.is_empty() || Path::new(boss_cwd).canonicalize()? != options.cwd {
        return Err(format!("The worker folder must match the boss folder: {boss_cwd}").into());
    }
    let current = process::herdr(&["pane", "get", &pane])?;
    let current = &current["pane"];
    if string(current, "pane_id")? != pane {
        return Err("The current pane ID differs from HERDR_PANE_ID.".into());
    }
    let current_agent = optional(current, "agent");
    let requested = options
        .worker_agents
        .first()
        .map(String::as_str)
        .unwrap_or("");
    if !current_agent.is_empty() {
        let cwd = optional(current, "cwd");
        if cwd.is_empty() || Path::new(cwd).canonicalize()? != options.cwd {
            return Err(format!("The running worker must use the boss folder: {boss_cwd}").into());
        }
        cli::agent(current_agent)?;
        if !requested.is_empty() && requested != current_agent {
            return Err(format!("The current pane already runs {current_agent}.").into());
        }
        if !options.worker_model(0).is_empty()
            || !options.worker_effort(0).is_empty()
            || options.change_directory
        {
            return Err("Model, effort and directory options require a shell pane.".into());
        }
    }
    let selected = if !current_agent.is_empty() {
        current_agent
    } else if !requested.is_empty() {
        requested
    } else {
        "claude"
    };
    if current_agent.is_empty() && !options.dry && !process::available(selected) {
        return Err(format!("{selected} is not on PATH").into());
    }
    let registered = agents
        .iter()
        .find(|agent| optional(agent, "pane_id") == pane)
        .map(|agent| optional(agent, "name"))
        .unwrap_or("");
    let current_name = if registered.is_empty() {
        optional(current, "name")
    } else {
        registered
    };
    let name = if worker_number(current_name, &options.task)?.is_some() {
        current_name.to_owned()
    } else {
        if view::team_name(current_name).is_some() {
            return Err(format!(
                "The current pane already belongs to another team: {current_name}"
            )
            .into());
        }
        format!(
            "{}-w{}",
            options.task,
            last_number(agents, &options.task)?
                .checked_add(1)
                .ok_or("The worker number is too large.")?
        )
    };
    if agents
        .iter()
        .any(|agent| optional(agent, "name") == name && optional(agent, "pane_id") != pane)
    {
        return Err(format!("The worker name is not unique: {name}").into());
    }
    let argv = cli::launch_args(
        options,
        selected,
        &name,
        options.worker_model(0),
        options.worker_effort(0),
    )?;
    if !options.dry {
        rename_agent(&pane, &name, &lock)?;
        process::herdr(&["pane", "rename", &pane, &name])?;
    }
    drop(lock);
    if options.dry {
        println!("Dry run. The current pane becomes {name}.");
    } else {
        println!("Worker {name} uses the current pane {pane}. Boss: {boss_name}.");
    }
    if !current_agent.is_empty() {
        println!("{}", argv.last().ok_or("The startup prompt is missing.")?);
    } else if options.dry {
        println!("  {}", process::shell_command(&argv));
    } else {
        if let Some(session) = cli::opencode_session(&argv, options.worker_model(0)) {
            let created = Command::new(&session[0])
                .args(&session[1..])
                .current_dir(&options.cwd)
                .status()?;
            if !created.success() {
                return Err("opencode could not create the session with the model.".into());
            }
        }
        return Err(Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(&options.cwd)
            .exec()
            .into());
    }
    Ok(())
}
