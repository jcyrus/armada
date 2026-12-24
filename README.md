# Armada

One terminal for every AI coding agent running on your machine.

Armada shows each agent session, what it is doing, and which ones are waiting on you. It can
start sessions of its own, and it finds the ones you started elsewhere.

![The cockpit: the fleet grouped by who needs you, the selected agent's terminal, its details and changed files, and a timeline](docs/cockpit.svg)

> **Status: pre-alpha.** Usable day to day by its author, and changing quickly.

## What it does

- **Fleet:** Claude Code, Codex and Antigravity (`agy`) sessions anywhere on the machine, alongside
  the ones Armada started, with a count of how many need you.
- **Live terminals:** see a session in full colour and type into it without leaving Armada, both
  for sessions it started and for ones already in your tmux. Drag over one to copy text.
- **The whole picture:** full screen shows the fleet, the selected terminal, its details and changed
  files, and a timeline of what every agent did. `w` shows every terminal at once.
- **A shell of your own:** `s` opens one below the fleet, in the timeline's place. It stays put as you
  move between sessions.
- **Changed files:** what is modified in the session's repository, with diffs. Files the agent
  edited itself are marked `◆`; Git is read without taking its lock.
- **Activity:** tools, skills, MCP servers, model and token use, read from each agent's own
  transcripts, and how much of your Codex allowance is spent.
- **Risk log:** commands such as a force-push or `rm -rf` are highlighted and recorded.
- **Sessions outlive it.** Agents started from Armada keep running when it quits or crashes, and
  are there when you open it again.

## Finding your way around

| Key | |
|---|---|
| `Enter`, `z` | type into the selected session, or do so on the whole screen; `Ctrl-]` steps back out |
| `Ctrl-\` | while typing: go on to the next session that needs you |
| `g` | go to the next session that needs you |
| `w` `f` `t` `i` | every terminal, changed files, timeline, details |
| `s` `S` `Z` | type into your shell, put it away, or have it on the whole screen |
| `/`, `Ctrl-P` | filter the fleet, or find any session or command |
| `n` `N` `x` | start a session, start another in the same directory, stop one |
| `d` `D` | take a finished session off the list, or all of them |
| `q` `Q` | quit and leave sessions running, or stop them all first; both ask |
| `?` | all the keys |

The mouse works too: click to select, click a terminal to type into it, and use the wheel to scroll.
An agent that fills the screen, as Claude Code can, keeps its own history, so the wheel and `PgUp` are
passed on to it.

### Starting a session

Press `n`, or click `+ new session` under the fleet. Choose Claude Code, Codex, Antigravity or your
shell, then a directory: type part of its name, or a path starting with `/` or `~` for one that is
not listed, which `Tab` completes. The keyboard goes straight into the new session.

With `Ctrl-W`, or a click on `new worktree`, the session gets a Git worktree of its own, so that two
agents in one project do not edit the same files. Name its branch, or leave that empty for one like
`claude-1`. It starts from the last commit: changes you have not committed, and files Git ignores,
such as `.env` or `node_modules`, are not in it.

Worktrees are kept in `~/.armada/worktrees`. When you dismiss a finished session with `d`, Armada asks
whether to remove its worktree and branch too, but only if everything in it is committed and every
commit is also on another branch, a tag or a remote. Otherwise the worktree stays, and Armada says
what would have been lost. A branch that was squashed when it was merged counts as such: its commits
are nowhere else. To remove a worktree yourself, from the project itself:

```bash
git worktree remove ~/.armada/worktrees/armada-claude-1
git branch -d claude-1          # refuses if it has not been merged; -D insists
```

### Your shell

Press `s` for a shell in the timeline's place. It starts in the selected session's directory and there is
one for the whole cockpit. `Ctrl-]` steps back out, `S` brings the timeline back while the shell goes on
running, and `exit` ends it. It has six rows, so that opening it never disturbs an agent's screen; `Z`
gives it the whole one. Below 90 columns or 36 rows it always has that.

It runs on Armada's own tmux server and outlives the cockpit as agents do, but `tmux` typed in it means
your server, not Armada's. `Q` stops it along with the agents, after asking.

### Copying text

Drag over a terminal. The text is copied when you let go, while typing as well as from the fleet, and
never includes the panes beside it. To copy something older, scroll back to it first; a selection
covers one screen.

Over SSH the text is sent to your own terminal's clipboard (OSC 52), which your terminal has to
allow. If Armada itself runs in tmux there, that needs `set -g set-clipboard on`.

Press `m` to hand the mouse back to your terminal and use its own selection instead.

The layout follows the size of the window: below 90 columns one pane at a time, from 90 the fleet
beside a terminal, from 180 the details as well, and from 36 rows the timeline underneath. Colours
fall back to 256 where there is no truecolor, and `NO_COLOR` is respected.

Armada sits on your terminal's own background and fits its colours to it. Where that is light, or the
terminal does not say, it is navy; `background = "#08121f"` under `[theme]` makes it so everywhere.

![Every agent's terminal at once](docs/wall.svg)

## Settings

Everything works without a settings file. To change something:

```bash
armada config init      # write ~/.armada/config.toml, with every setting explained
armada config           # check it for mistakes
```

It covers where to look for projects, the agent offered first, notifications, keys and colours.
Open cockpits pick up changes as you save. A file with a mistake in it is reported on screen and
changes nothing.

```toml
agent = "codex"

[notify]
after = 120             # seconds without typing before you count as away
mute = ["agy"]

[keys]
wall = "v"

[theme]
accent = "#6cb6ff"
```

## Notifications

When you have not typed into Armada for 30 seconds, a desktop notification tells you which agent
asks something or has finished, in which project, and what it said. Anything that looks like a
credential is removed first.

Run `armada notify` once to try it. On macOS that puts together a small app, `~/.armada/Armada.app`,
so that notifications carry Armada's name and icon, and macOS asks whether to allow them. On Linux
this needs `notify-send`.

## How it uses tmux

Agents you start from Armada run on a tmux server of its own (`tmux -L armada`), separate from
yours and with its own configuration. Your tmux settings are never read or changed.

For agents already running in *your* tmux, Armada takes pictures of the pane and sends your
keystrokes to it. It never resizes those panes. `x` stops an agent there only after you confirm, by
asking it to exit; the pane and its shell stay. Sessions outside tmux are listed, but only
their own terminal can show them.

Without tmux, Armada still works, but agents it starts stop when it quits. It says so on screen,
and again when you quit.

## Armada cannot block anything

**It is not a guardrail.** Armada observes; it never approves, denies or delays a tool call. Your
agent's own permission prompt does that job, in the window where you are already working. If you
need enforcement, use your agent's permission settings or a sandbox.

By design there is no code path that could answer a hook with a refusal, and a crashed or frozen
cockpit does not hold up an agent.

## Supported agents

| Agent | Found automatically | Working or idle | Tells you when it is asking permission | Activity and tokens |
|---|---|---|---|---|
| Claude Code | yes | yes | with hooks | yes |
| Codex | yes | yes | with hooks | yes, with usage limits |
| Antigravity (`agy`) | yes | yes | guessed from its screen | yes |
| Anything else you start from Armada | – | guessed from its output | no | no |

- **agy** offers no safe way to watch for permission requests: a hook that merely observes counts as
  permission. Armada leaves that hook alone, so agy's commands are not in the risk log either.
  Instead, when an agent that should be working falls silent, Armada looks at its screen for a list
  of choices, and says that it *seems* to ask. This needs tmux. It also covers Codex without hooks.
- **Codex** does not record which terminal a session is in. If you open several in one folder and
  they cannot be told apart, they are listed without activity.
- When you answer a Codex request in its own terminal, Armada goes on saying it needs you until the
  command finishes. Answering from inside Armada clears it at once.

States Armada has guessed are drawn dimmer than those it was told.

## Building

Requires Rust 1.88+. tmux is strongly recommended to run it, and required for the tests.

```bash
cargo build --release
cargo test --workspace
```

Start the cockpit with `cargo run --release --bin armada`; press `?` inside it, or run
`armada --help`, for the keys.

To run a single program through the terminal layer alone, for development:

```bash
cargo run -p armada-run -- vim      # or: top, claude, sh
```

It renders through the keyframe/delta codec rather than piping the PTY straight
to stdout, so it doubles as an end-to-end check that the frame stream can drive
a real terminal. `Ctrl-]` quits, terminating the vessel and its process group.

## Hooks

Finding sessions needs no setup. To learn the moment one starts a tool, asks permission or stops to
wait for you, install the hooks:

```bash
armada hooks install          # every agent found here; or name one: claude, codex, agy
armada hooks status
armada hooks remove           # undo
```

This edits `~/.claude/settings.json`, `~/.codex/hooks.json` and `~/.gemini/config/hooks.json`, so it
is a command you run rather than something the cockpit does by itself. It merges with hooks you
already have and backs each file up first. The hooks do nothing when no cockpit is running.

Codex skips new hooks until you trust them: run `/hooks` in Codex and approve the `armada-hook`
entries.

If you open a second cockpit, it takes over the hooks and the first one says so. The first gets
them back when the second closes.

## Risk log

Commands matching a rule are appended to `~/.armada/gates.jsonl`, readable only by you. An entry
means the command was about to run, not that anyone approved it. Values that look like credentials
are removed first; that is best effort, so treat the file as private anyway.

```bash
armada rules            # which rules are loaded, and from where
armada rules init       # write ~/.armada/rules.toml to edit; changes apply live
```

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
