//! End a team: keep its mail, then close its panes.

use crate::{Result, cli, join, mail, optional, process, string, trace, view};
use serde_json::Value;
use std::{collections::BTreeSet, fs, process::Command, time::Duration};

/// The live teams that report to a director.
fn reporting(agents: &[Value], director: &str) -> BTreeSet<String> {
    agents
        .iter()
        .filter_map(|agent| view::team_name(optional(agent, "name")))
        .map(|(task, _)| task)
        .filter(|task| *task != director && view::director_of(task) == director)
        .map(str::to_owned)
        .collect()
}

/// Name a folder of the team. This command never deletes it.
fn folder_line(cwd: &str) -> String {
    let git = |args: &[&str]| {
        process::output(
            Command::new("git").args(["-C", cwd]).args(args),
            Duration::from_secs(10),
        )
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    let folders = git(&[
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ])
    .unwrap_or_default();
    match folders.lines().collect::<Vec<_>>()[..] {
        [top, own, common] if own != common => {
            let branch = git(&["branch", "--show-current"]).unwrap_or_default();
            let branch = view::default(&branch, "none");
            format!("The git worktree stays: {top} (branch: {branch})")
        }
        _ => format!("The folder stays: {cwd}"),
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let usage = "usage: herdr-shepherd --close TASK [--force] [--dry-run]";
    let (mut task, mut force, mut dry) = ("", false, false);
    for arg in args {
        match arg.as_str() {
            "--force" => force = true,
            "--dry-run" => dry = true,
            value if task.is_empty() && !value.starts_with('-') => task = value,
            _ => return Err(usage.into()),
        }
    }
    if task.is_empty() {
        return Err(usage.into());
    }
    cli::task_name(task)?;
    // No worker may join while the team ends.
    let _lock = join::registration_lock(task)?;
    let agents = mail::agents()?;
    let mut members: Vec<&Value> = agents
        .iter()
        .filter(|agent| {
            view::team_name(optional(agent, "name")).is_some_and(|(owner, _)| owner == task)
        })
        .collect();
    if members.is_empty() {
        return Err(format!("No agent of {task} is live. Nothing is closed.").into());
    }
    let teams = reporting(&agents, task);
    let director = format!("{task}-director");
    if !teams.is_empty() && members.iter().any(|m| optional(m, "name") == director) {
        return Err(format!(
            "Teams still report to {director}: {}. Close them first. Nothing is closed.",
            teams.into_iter().collect::<Vec<_>>().join(", ")
        )
        .into());
    }
    // A blocked agent waits for an answer in the middle of its work.
    let busy: Vec<_> = members
        .iter()
        .filter(|m| matches!(optional(m, "agent_status"), "working" | "blocked"))
        .map(|m| format!("{} ({})", optional(m, "name"), optional(m, "agent_status")))
        .collect();
    if !busy.is_empty() && !force {
        return Err(format!(
            "These agents still work: {}. Nothing is closed. Use --force to close them.",
            busy.join(", ")
        )
        .into());
    }
    let me = mail::sender(&agents)?;
    let inside = members.iter().any(|m| optional(m, "name") == me);
    if inside && !force {
        return Err(format!(
            "{me} is in the team {task}, so this command closes your own pane. \
             Nothing is closed. Use --force to close it last."
        )
        .into());
    }
    members.sort_by_key(|m| optional(m, "name") == me);
    let panes = members
        .iter()
        .map(|m| Ok((string(m, "pane_id")?, optional(m, "name"))))
        .collect::<Result<Vec<_>>>()?;

    let unread = trace::unread_of(task)?;
    println!("Unread mail of {task}: {}", unread.len());
    for line in unread {
        println!("{line}");
    }
    let folders: BTreeSet<_> = members.iter().map(|m| optional(m, "cwd")).collect();
    for cwd in folders.into_iter().filter(|cwd| !cwd.is_empty()) {
        println!("{}", folder_line(cwd));
    }
    if dry {
        println!("Dry run. The mailbox would move to closed/{task}/, and these panes would close:");
        for (pane, name) in panes {
            println!("  {name}  {pane}");
        }
        return Ok(());
    }
    let copy = trace::archive(task)?;
    if let Some(copy) = &copy {
        println!("The mailbox is in {}", copy.display());
    }
    for (index, (pane, name)) in panes.iter().enumerate() {
        if index + 1 == panes.len() {
            // The last pane can be the one of this process.
            println!("Closing {name}, the last agent of {task}.");
        }
        if let Err(error) = process::herdr(&["pane", "close", pane]) {
            // The agents that stay alive need their mail.
            let mailbox = trace::mailbox(task)?;
            let restored = copy
                .as_ref()
                .is_some_and(|copy| !mailbox.exists() && fs::rename(copy, &mailbox).is_ok());
            return Err(format!(
                "{name} did not close: {error} {} pane(s) stay open.{}",
                panes.len() - index,
                if restored {
                    " The mailbox is back in its place."
                } else {
                    ""
                }
            )
            .into());
        }
        println!("Closed {name}.");
    }
    Ok(())
}
