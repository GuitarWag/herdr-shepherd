mod board;
mod bridge;
mod cli;
mod close;
mod compose;
mod install;
mod interactive;
mod join;
mod launcher;
mod mail;
mod process;
mod service;
mod template;
mod trace;
mod view;

use serde_json::Value;
use std::{
    env,
    io::{IsTerminal, Read},
    path::PathBuf,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("The herdr response has no string field: {key}").into())
}

fn optional<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn package_root() -> Result<PathBuf> {
    let executable = env::current_exe()?.canonicalize()?;
    for directory in executable
        .parent()
        .ok_or("The executable has no directory.")?
        .ancestors()
        .take(3)
    {
        if directory.join("skills/herdr-shepherd/SKILL.md").is_file() {
            return Ok(directory.to_owned());
        }
    }
    Err(
        "The bundled herdr-shepherd skill is missing. Keep the binary and skill in the package."
            .into(),
    )
}

/// Show a pane: its agent, or else its tab. herdr accepts a pane ID or an agent name.
fn focus(target: &str) -> Result<()> {
    if process::herdr(&["agent", "focus", target]).is_ok() {
        return Ok(());
    }
    let pane = process::herdr(&["pane", "get", target])
        .map_err(|_| format!("No herdr agent or pane is named {target}."))?;
    process::herdr(&["tab", "focus", string(&pane["pane"], "tab_id")?])?;
    Ok(())
}

fn run(args: &[String], viewer: bool) -> Result<()> {
    if viewer {
        return view::run(args);
    }
    if args.is_empty()
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && env::var("TERM").as_deref() != Ok("dumb")
    {
        let mut status = Ok(String::new());
        loop {
            match board::run(status)? {
                board::Action::Quit => return Ok(()),
                board::Action::Launch(options) => {
                    status = cli::create(&options)
                        .map(|()| format!("Started {}.", options.task))
                        .map_err(|error| error.to_string());
                }
            }
        }
    }
    if args.iter().any(|arg| arg == "--interactive") {
        if args
            .iter()
            .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
        {
            cli::parse(&["--help".into()])?;
            return Ok(());
        }
        if args
            .iter()
            .any(|arg| !matches!(arg.as_str(), "--interactive" | "--dry-run"))
        {
            return Err("usage: herdr-shepherd --interactive [--dry-run]".into());
        }
        return interactive::run(args.iter().any(|arg| arg == "--dry-run"));
    }
    if let Some(command @ ("--hold" | "--resume")) = args.first().map(String::as_str) {
        if args.len() > 1 {
            return Err(format!("usage: herdr-shepherd {command}").into());
        }
        let report = if command == "--hold" {
            mail::hold()?
        } else {
            mail::resume()?
        };
        println!("{report}");
        return Ok(());
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--thread", id] => return trace::thread(id),
        ["--thread"] => return Err("--thread requires a message ID".into()),
        ["--status", id] => return trace::status(id),
        ["--status"] => return Err("--status requires a message ID".into()),
        ["--unread"] => return trace::unread(),
        ["--clean"] => return trace::clean(false),
        ["--clean", "--dry-run"] => return trace::clean(true),
        ["--bridge"] => return bridge::run(false),
        ["--bridge", "--once"] => return bridge::run(true),
        ["--bridge-status"] => return bridge::status(),
        ["--bridge-service", command] => return service::run(command),
        ["--bridge-service"] => return service::run(""),
        // Internal: the other end of one SSH call.
        ["--bridge-serve"] => return bridge::serve(),
        _ => {}
    }
    // Internal: the background step of a pointer that waits for a dialog to close.
    if let [command, pane, pointer] = args
        && command == "--point"
    {
        return mail::point_when_free(pane, pointer);
    }
    // Two words only, so a team named focus still works.
    if let [command, target] = args
        && command == "focus"
        && !target.starts_with('-')
    {
        return focus(target);
    }
    if args.first().map(String::as_str) == Some("--close") {
        return close::run(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("--install") {
        return install::run(&args[1..]);
    }
    if let Some(mut options) = cli::parse(args)? {
        if options.task.is_empty() && options.operation != cli::Operation::Reply {
            options.task = view::infer_task(&options.cwd)?;
            // The agent list is untrusted input; keep the name safe for paths.
            cli::task_name(&options.task)?;
        }
        match options.operation {
            cli::Operation::Team => view::show(Some(&options.task), options.json),
            cli::Operation::Join => join::run(&options),
            cli::Operation::AddWorkers => join::add_workers(options),
            cli::Operation::Create => {
                if process::piped_text() {
                    return Err(format!(
                        "Standard input has text, but a new team takes none. No team started. \
                         To send the text, run: herdr-shepherd {} --send NAME",
                        options.task
                    )
                    .into());
                }
                cli::create(&options)
            }
            cli::Operation::Send | cli::Operation::Reply => {
                let text = match &options.message {
                    Some(text) => text.clone(),
                    None if std::io::stdin().is_terminal() => {
                        return Err(
                            "Pass --message TEXT or pipe the message on standard input.".into()
                        );
                    }
                    None => {
                        let mut text = String::new();
                        std::io::stdin().read_to_string(&mut text)?;
                        text
                    }
                };
                match &options.message_id {
                    Some(id) => mail::reply(id, &text, options.dry),
                    None => mail::send(&options, &options.to, &text),
                }
            }
            cli::Operation::Read => mail::read(&options, options.message_id.as_deref()),
        }
    } else {
        Ok(())
    }
}

fn main() {
    let arguments: std::result::Result<Vec<_>, _> =
        env::args_os().map(|arg| arg.into_string()).collect();
    let arguments = match arguments {
        Ok(arguments) => arguments,
        Err(_) => {
            eprintln!("herdr-shepherd: Command arguments must use UTF-8.");
            std::process::exit(2);
        }
    };
    let viewer = std::path::Path::new(&arguments[0])
        .file_name()
        .is_some_and(|name| name == "herd-view");
    let installing = arguments.get(1).map(String::as_str) == Some("--install");
    if let Err(error) = run(&arguments[1..], viewer) {
        eprintln!(
            "{}: {error}",
            if viewer {
                "herd-view"
            } else {
                "herdr-shepherd"
            }
        );
        std::process::exit(if viewer || installing { 1 } else { 2 });
    }
}
