# Command reference

[Back to the quick start](../README.md).

## Board

Run `herdr-shepherd` without arguments in a terminal to open the board.
The board shows every director, team, and agent on the herdr server, and it refreshes every two seconds.
Teams that start with `--under` appear under their director.
The right panel shows the screen and the unread messages of the selected agent.

| Key | Action |
| --- | --- |
| Up/Down or `j`/`k` | Select a row. |
| Left/Right or `h`/`l` | Fold or unfold a group. |
| Enter | Focus the herdr tab of the selected agent. |
| `n` | Open the launcher for a new team. |
| `d` | Open the launcher for a new director. |
| `a` | Add a worker to the selected team. |
| `m` | Write a message to the selected agent. |
| `r` | Open the oldest unread message of the selected agent and mark it read. |
| `p` | Hold all mail, or end the hold. The header shows `MAIL HELD` while the hold is on. |
| `q` or Esc | Quit. |

In the message box, Enter sends the message, and Ctrl+J or Alt+Enter starts a new line.
The board sends the message with the same mailbox as `--send`, so the agent receives a one-line pointer.
Only an agent in a team has a mailbox.

`a` splits a new pane below the team's last worker, or beside the boss when the team has no workers.
The new pane runs `herdr-shepherd <task> --add-worker` with the agent type of the last worker, or Claude Code.

## Launcher

The launcher is a card over the board.
It sets the kind (team or director), task name, folder, director, boss, and workers.
The command preview at the bottom of the card changes as you edit.
When the selected row belongs to a director, a new team reports to that director.

| Key | Action |
| --- | --- |
| Up/Down or Tab | Select a field. |
| Left/Right or Space | Change a choice: kind, director, agent, model, or worker count. |
| `+` and `-` | Change the worker count. |
| Type | Edit the name, the folder, or a model. Typing in a model field enters a custom model. |
| Tab in the folder field | Complete the folder name. |
| Enter | Start the team. |
| Esc or Ctrl+C | Close the launcher. |

Each worker has its own agent and model.
A model shown in grey is the default for that role.
The launcher shows at most eight workers; use command options for a larger team.
After the team starts, the board opens again and shows `Started <task>.`

To open the launcher alone, or to preview the commands without creating panes:

```sh
herdr-shepherd --interactive
herdr-shepherd --interactive --dry-run
```

`--interactive` accepts only `--dry-run` and help options.
Piped input and terminals with `TERM=dumb` use text prompts.
The text prompts accept blank answers for defaults and `n` to cancel at confirmation.
The text prompts accept the agent entries `claude`, `codex`, `pi`, `opencode`, `1` through `4`, and `AGENT:MODEL`, and a comma-separated worker list.
Use explicit command options in scripts.

## Command options

Start a Codex boss and one Codex worker:

```sh
herdr-shepherd my-task --cwd /path/to/project \
  --boss-agent codex --worker-agent codex --workers 1
```

Start a Codex boss with one Claude Code worker and one Codex worker:

```sh
herdr-shepherd my-task --cwd /path/to/project \
  --boss-agent codex --worker-agent claude --worker-agent codex
```

Start four Codex and Claude Code workers with a model for two of them:

```sh
herdr-shepherd my-task --cwd /path/to/project \
  --worker-agent codex:gpt-6.1-sol --worker-agent codex \
  --worker-agent codex --worker-agent claude:opus
```

`--boss-agent` and `--worker-agent` accept `AGENT[:MODEL]`.
One `--worker-agent` applies to the count selected by `--workers`.
Multiple entries define the worker order and count.
An explicit count must match a list with multiple entries.
The default count is three.
Use `--workers 0` to start only a boss.

herdr-shepherd opens the team tab in the focused herdr workspace.
Use `--workspace ID` to open it in another workspace.
Run `herdr workspace list` to find the workspace ID.
Add `--dry-run` to preview commands.
Use `herdr-shepherd -h` for all options.

Every session starts in the selected folder.
The boss receives the name `my-task-boss` and waits for your task.
Workers receive names such as `my-task-w1` and wait for the boss.
Each agent receives its role and the path to the skill.
Keep task names unique on the herdr server.
The command starts no team, and exits with code 2, in these cases:

- An agent of the task is live, also when only a worker is left.
- Standard input has text. Use `--send` to send text. `--interactive` still reads piped answers.

## Default agents and models

Both roles default to Claude Code.

| Agent | Boss model | Worker model |
| --- | --- | --- |
| Claude Code | `fable` | `opus` |
| Codex | `gpt-6-astra` | `gpt-6.1-sol` |
| pi | its configured default | its configured default |
| opencode | the `model` key in the opencode config | the `model` key in the opencode config |

Use `--boss-model` or `--worker-model` to change the model for that role.
Use `--model` to change both roles.
A worker model override applies to every worker type.
A model in an agent entry, such as `codex:gpt-6.1-sol`, overrides these options for that agent.
The agent command rejects a model that it does not support.
Select models that your account and each selected agent support.

### Effort level

```sh
herdr-shepherd my-task --boss-agent claude --boss-effort high \
  --worker-agent claude:opus --worker-agent codex --worker-agent pi \
  --worker-effort max --worker-effort low --worker-effort default
```

One `--worker-effort` applies to all workers. Repeat it to give one level to each worker, in order.
The word `default` keeps the level that the agent selects itself.
`AGENT:MODEL` has no part for the level.

| Agent | Levels | Option that herdr-shepherd gives to the agent |
| --- | --- | --- |
| Claude Code | `low`, `medium`, `high`, `xhigh`, `max` | `--effort` |
| Codex | `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`, `persistent` | `-c model_reasoning_effort=LEVEL` |
| pi | `off`, `minimal`, `low`, `medium`, `high`, `xhigh` | `--thinking` |
| opencode | none | herdr-shepherd refuses the level |

herdr-shepherd refuses an unknown level before it opens a pane.
Each model supports only some of these levels. Select a level that your model supports.
In a template, use `boss_effort: high` and `worker_efforts: [max, low]`.
herdr-shepherd 0.8.0 and older refuses a template file with these fields.

### Agent options

Codex starts with `--approve-for-me`.
This retains the workspace sandbox and uses automatic approval review.
opencode starts with `--auto`, which approves each permission that the configuration does not deny.
opencode 2 sends the first prompt through its shared background service, which uses the `model` key in `~/.config/opencode/opencode.json`.
Without that key, opencode selects a default from its configured providers, and that default can be a provider that you cannot use.
Set the key, for example `"model": "yld/glm-5.3-flash"`, and run `opencode service restart`.
With a model from an option, herdr-shepherd first creates the session with `opencode run -m MODEL`, and then opens it.
pi starts with `--name` and the session name.
Socket access can require approval from the agent's permission controls.

## Join and discover a team

From a shell in a herdr pane, turn the current terminal into a worker:

```sh
herdr-shepherd my-task --add-worker --worker-agent codex --cwd /path/to/project
```

The boss must exist, and the worker must use the boss folder.
You can omit the task name for `--add-worker` and `--team`.
The command then uses the one boss that runs in the current folder.
When no boss or more than one boss runs there, the command stops and asks for the name.
From a shell pane, `--worker-agent codex:MODEL` selects the agent and its model.
From an existing Claude Code, Codex, pi or opencode session, use `--add-worker` without model or folder options.
The command rejects a model in `--worker-agent` from a running session.
The command registers the session and prints its worker instructions.
It preserves the running session, model, and folder.
Registration requires a valid `HERDR_PANE_ID` from the target pane.
Repeat registration keeps the same worker name.

Add workers to a running team from any pane. The boss can run this command too:

```sh
herdr-shepherd my-task --add-workers 2
herdr-shepherd my-task --add-workers 2 --worker-agent codex:gpt-6.1-sol --worker-effort high
```

The command opens the panes beside the boss, below the last worker there. It starts and registers each agent.
The workers use the agent, the model and the effort level of the last worker that the team started with.
`--worker-agent`, `--worker-model` and `--worker-effort` override them, and repeat as for a new team.
With `--worker-agent AGENT` and no model, the new workers use the default model of that agent.
A team of version 0.8.0 or older has no record. Its new workers use the agent type of its last worker, and the default model.
`--dry-run` prints the herdr commands.
The key `a` on the board uses the same choices for one worker.

Discover members across tabs:

```sh
herdr-shepherd --team
herdr-shepherd my-task --team --json
```

JSON includes each member's name, role, agent type, status, pane ID, and folder.
Use `herd-view --watch` to inspect all registered sessions after a full installation.

## Close a team

```sh
herdr-shepherd --close my-task --dry-run
herdr-shepherd --close my-task
```

The command does these steps in order:

1. It lists the unread mail of the team.
2. It prints the folder of the team. For a git worktree, it also prints the branch.
3. It moves the mailbox to `~/.local/state/herdr-shepherd/closed/<task>/<time>/`.
4. It closes the panes of the agents with a name of this team. Other panes in the tab stay open.

It never deletes a worktree, a branch or a file of yours. To remove a worktree, use `git worktree remove`.
The normal cleanup applies to the closed mailbox.

The command closes nothing, and exits with code 2, in these cases:

- An agent of the team works, or waits for an answer in a dialog. `--force` closes it.
- You run the command from a pane of the team. With `--force`, that pane closes last.
- Live teams still report to this director. Close those teams first. `--force` does not change this rule.

If herdr cannot close a pane, the mailbox goes back to its place for the agents that stay.

## Send messages between agents

```sh
herdr-shepherd --send w1 --message "Read src/auth.rs and list every caller."
herdr-shepherd --send boss <<'MESSAGE'
Result: ...
MESSAGE
herdr-shepherd --read m1761153600123-4242
herdr-shepherd --read
```

`--send` stores the message in `~/.local/state/herdr-shepherd/mail/<task>/<id>.md`.
It types a one-line pointer with the message ID into the target agent and submits it.
The target agent runs `--read <id>` to print the complete message.
`--read` without an ID lists the unread messages for the current pane.
A new team with the same task name starts with an empty mailbox.
The old mailbox moves to `~/.local/state/herdr-shepherd/closed/<task>/<time>/`.
Claude Code drops the start of a long typed burst, so the pointer keeps every message complete.

### Answer a message

```sh
herdr-shepherd --reply m1761153600123-4242 --message "Three callers: ..."
herdr-shepherd --thread m1761153600123-4242
```

`--reply` sends the text to the sender of the message, also on another machine, and records which message it answers.
It needs no task and no name. It takes the text from `--message` or from standard input, as `--send` does.
It refuses a message from `user` or from `bridge@<machine>`, because they have no mailbox.

`--thread` takes the ID of any message in an exchange, and prints the complete exchange in order.
A message with no recorded reply prints alone. This applies to all mail of version 0.8.0 and older.
When the cleanup deleted a text, its line stays with the sender, receiver and time.

### Follow a message

```sh
herdr-shepherd --status m1761153600123-4242
```

The command shows the state of the message and three times:

- `Sent`: the sender stored the message.
- `Pointed`: herdr-shepherd typed the pointer into the pane of the receiver.
- `Read`: the receiver opened the message with `--read` or on the board.

A message to another machine has the state `waits for the bridge` until the bridge delivers it.
The other machine reports the pointer and the read at the next pass. A machine with version 0.8.0 or older reports nothing.
The times are in `~/.local/state/herdr-shepherd/log/` for 90 days. Mail of an older version shows `not recorded`.
The sender keeps a copy of each message that it sent to another machine for 14 days.

### Mail without a receiver

`--send` to an agent that is not alive fails, and its text says that the message is not stored.
A message to an agent on another machine is stored. `--send` prints a warning when that machine did not have the agent at the last contact.

```sh
herdr-shepherd --unread
```

This command lists the unread mail of all tasks whose receiver is gone, the oldest first.
Each entry has the message ID, sender, receiver, task, age and file.
Unread mail in the mailbox of a closed team is always in the list.

### Clean up old mail

```sh
herdr-shepherd --clean --dry-run    # print the number of old messages, and delete nothing
herdr-shepherd --clean
```

The cleanup covers all tasks, also closed ones.
It deletes a message seven days after an agent read it, and an unread message after 30 days.
Each unread message that it deletes leaves one line in `~/.local/state/herdr-shepherd/log/deleted.jsonl`: the ID, the sender, the receiver, the task and the time.

After an update from version 0.8.0 or older, run `--clean` one time. Until then, herdr-shepherd deletes no old mail.
After that, one send each day starts the cleanup in the background. A send never waits for it.
A new installation has the daily cleanup from the start.

### A pane that shows a dialog

A pointer typed while the target agent shows a question or permission dialog becomes the answer to that dialog.
So `--send` checks the target first: herdr reports the agent as `blocked`, or the last 20 lines of its screen show a dialog mark such as `Enter to select` or `Do you want to proceed`.
In that case `--send` stores the message, types nothing, and reports `Stored` and `its pointer waits`.
A background `herdr-shepherd --point <pane> <pointer>` checks the pane every 5 seconds and types the pointer when the dialog is gone.
It stops after two hours (`HERDR_SHEPHERD_POINT_WAIT`, in seconds) or when the agent is gone; the message stays readable with `--read`.
`--resume` checks each recipient in the same way.

### Hold the mail

A pointer that arrives while you type in an agent pane mixes into your input.
Hold the mail before you type, and resume it after:

```sh
herdr-shepherd --hold
herdr-shepherd --resume
```

The hold applies to all teams and agents.
While the hold is on, `--send` stores each message and types no pointer, and it reports `Held` and not `Sent`.
`--resume` ends the hold and types one pointer to each recipient with held messages, for example `2 held message(s) for auth-w1. Run: herdr-shepherd auth --read`.
The hold also stops the messages between agents, so the team waits until you resume.
The hold is the file `~/.local/state/herdr-shepherd/hold`. Other tools can check that the file exists before they type into a pane.

## Send mail to another machine

A bridge moves mail between agents on two or more machines.
One machine is the hub. The hub reaches each other machine with `ssh`.
The other machine never connects to the hub, and herdr-shepherd opens no port.
Install the same herdr-shepherd version on each machine.

Write `~/.config/herdr-shepherd/bridge.yaml` on the hub only:

```yaml
name: mac
machines:
  vm:
    ssh: agent-vm
    may_write_to: [builder-boss]
    # command: /opt/tools/herdr-shepherd
    # only_if: my-vm-tool list --running | grep -qx vm
```

| Key | Meaning |
| --- | --- |
| `name` | The machine name of the hub. |
| `ssh` | The SSH target of the machine. It does not start with `-`. |
| `may_write_to` | The hub agents that the machine may write to. An empty or missing list permits none. |
| `command` | The herdr-shepherd path on the machine, when it is not on `PATH`, in `~/.local/bin` or in `~/.cargo/bin`. |
| `only_if` | A shell command on the hub. When it fails, the machine is off, and the bridge does not call `ssh`. |

Some virtual machine tools start a machine when `ssh` calls it.
Set `only_if` for such a machine, so the bridge does not start it.

Machine names use letters, digits and dash.
The hub may write to every agent on a machine.

```sh
herdr-shepherd --bridge           # in the foreground, one pass each 3 seconds
herdr-shepherd --bridge --once    # one pass, then exit
herdr-shepherd --bridge-status    # contact, waiting mail and refused mail
```

Restart the bridge after you change the config or update herdr-shepherd.

Run the bridge as a service of your user:

```sh
herdr-shepherd --bridge-service install    # also restarts it, after an update or a config change
herdr-shepherd --bridge-service status     # exit code 2 when it does not run
herdr-shepherd --bridge-service remove
```

The service uses launchd on macOS and `systemd --user` on Linux.
It starts at each login, and again 10 seconds after a crash.
On Linux, it stops at the logout, unless you run `loginctl enable-linger`.
`install` records `PATH`, `HERDR_SOCKET_PATH` and `SSH_AUTH_SOCK` from your shell, because the service does not read your shell files.
It does not record an SSH agent socket in a temporary folder, because that path changes.
On macOS, the service then uses the SSH agent of the login. In other cases, set `IdentityAgent` or a key file in `~/.ssh/config`.

When the bridge does not run, `--send NAME@MACHINE` stores the message and prints a warning.
The bridge runs `ssh` with `BatchMode=yes`, so the key must work with no prompt.
A key that asks for a touch or a password for each use stops the bridge.

Send to `NAME@MACHINE`:

```sh
herdr-shepherd my-task --send builder-boss@vm --message "Run the tests."
```

The recipient sees `From: <agent>@<machine>`, and sends the answer to that address.
The hub sets the machine part of each sender, and checks `may_write_to`.
A director writes only to bosses and directors, also on another machine.
On a machine other than the hub, `--send` fails at once for a hub agent that is not permitted.
That list arrives with the first pass of the bridge.

`--send` reports `Queued`. The message stays in the outbox until the other machine confirms that it stored it.
The same message gives one file and one pointer, also when the bridge sends it again.
A crash between the pointer and its receipt can give a second pointer for the same file.
When the other machine refuses a message, the sender gets mail from `bridge@<machine>`.
The same occurs when a message is not delivered in seven days.
`--hold` on the recipient's machine holds the pointer, as for local mail.
A new team with the same task name does not clear the outbox, so it can get a late answer for the old team.

An agent name that crosses machines uses letters, digits, dot, dash and underscore.
One message holds 256 KiB at most.
Each machine has one hub, and the bridge uses the default herdr session.

The state is in `~/.local/state/herdr-shepherd/`:

| Path | Content |
| --- | --- |
| `outbox/<machine>/` | Waiting messages, and `.failed.json` files with the reason. |
| `sent/<machine>/` | Copies of delivered messages with their times, for 14 days. |
| `bridge/notes/<machine>/` | Reports of pointed and read messages that wait for the bridge. |
| `bridge/seen/<machine>/` | Receipts that stop duplicates. |
| `bridge/refused/<machine>/` | Messages that the hub refused. |
| `bridge/status/<machine>.json` | Last contact and last error, on the hub. |
| `bridge/peer.json` | The hub name and the permitted agents, on the other machine. |

## Direct several teams

A director manages several bosses from one pane.
It does not send messages to workers.

```sh
herdr-shepherd org --director --cwd /path/to/project
herdr-shepherd auth --cwd /path/to/project --under org --workers 2
herdr-shepherd org --send auth-boss --message "Use the existing token cache."
herdr-shepherd auth --send org-director --message "Result: ..."
```

The first command opens `org-director` in a new tab with no workers.
The director runs the second command to start a team whose boss reports to it.
Each message goes to the mailbox of the recipient's team.
A director and a team cannot share a task name.
An agent name that ends in `-director` is reserved for a director.

## Installation details

The compiled commands require herdr and the selected agent commands.
They do not require the Rust toolchain at runtime.
Git is optional; the viewer uses it to display repository names.
The package does not create or manage Git worktrees.

A full installation creates these links:

| Path | Purpose |
| --- | --- |
| `~/.local/bin/herdr-shepherd` | Open, join, or inspect a team. |
| `~/.local/bin/herd-boss` | Use the previous launcher name. |
| `~/.local/bin/herd-view` | Show registered sessions. |
| `~/.claude/skills/herdr-shepherd` | Register the Claude Code skill. |
| `~/.agents/skills/herdr-shepherd` | Register the Codex skill. |

The installer preserves existing files and conflicting links.
It does not download dependencies, start herdr, or change shell configuration.
Keep the checkout at its installed location because the links point to it.
Start a new agent session to discover the installed skill.

Check a full installation or install an existing build without Cargo:

```sh
./bin/herdr-shepherd --install check
./bin/herdr-shepherd --install
```

### Keep existing command aliases

If `herd-boss` or `herd-view` already belongs to another setup, link only the new command.
From the repository folder:

```sh
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/bin/herdr-shepherd" "$HOME/.local/bin/herdr-shepherd"
export PATH="$HOME/.local/bin:$PATH"
herdr-shepherd --version
```

This keeps the existing aliases and does not register global skill links.
New teams still receive the bundled skill's exact path.
The link command refuses to replace an existing command.
To keep the command available in new terminals, add the PATH line to your shell configuration if necessary.

## Development and validation

The project targets macOS and Linux.
GitHub Actions runs the automated tests on macOS and Linux for every push.
Live-agent workflows are validated on macOS Apple Silicon; Linux live runs still need a report.
The tests use temporary folders and agent stubs.
The unit tests, integration tests, fake commands, and terminal supervisor all use Rust.
Run `cargo test` to check the complete suite.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
cargo build --release --locked
```

Build the binary before running `./bin/herdr-shepherd` from a source checkout.
For a compiled package, keep the binary at `bin/herdr-shepherd` and the skill under `skills/herdr-shepherd`.
Keep the alias links beside the binary.
Build a separate binary for each operating system and processor architecture.

A tag `vX.Y.Z` that matches the `version` in `Cargo.toml` builds four packages and publishes a release:

```sh
git tag vX.Y.Z
git push origin vX.Y.Z
```

## License

[MIT](../LICENSE).
