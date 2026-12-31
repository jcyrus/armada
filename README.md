# Armada

One terminal for every AI coding agent running on your machine.

Armada shows each agent session, what it is doing, and which ones are waiting on you. It can
start sessions of its own, and it finds the ones you started elsewhere.

![The cockpit: the fleet grouped by who needs you, the selected agent's terminal, its details and changed files, a timeline, and how much of each subscription is used](docs/cockpit.svg)

It works with **Claude Code**, **Codex** and **Antigravity** (`agy`), on **macOS and Linux**. Windows is
not supported.

> **Status: early.** Used day to day by its author, and changing quickly.

## Getting started

**1. Install it**, with [Homebrew](https://brew.sh):

```bash
brew install jcyrus/tap/armada
```

**2. Let your agents report to it.** This is optional. Claude Code sessions started from Armada already
do; for Codex, and for Claude Code started elsewhere, it is how Armada learns the moment one asks for
permission:

```bash
armada hooks install          # undo with: armada hooks remove
```

It adds hooks to the settings of each agent it finds, and backs those files up first. In Codex, run
`/hooks` afterwards and approve the `armada-hook` entries.

**3. Run it:**

```bash
armada
```

Agents that are already running appear by themselves. Press `n` to start one, `Enter` to type into the
selected one, `Ctrl-]` to step back out, and `?` for all the keys.

<details>
<summary>Installing without Homebrew</summary>

Unpack the archive for your machine from the [releases](https://github.com/jcyrus/armada/releases), and put
`armada` and `armada-hook` in the same directory on your `PATH`. `SHA256SUMS` lists each archive's checksum.

Or build it, with Rust 1.88 or later:

```bash
cargo install --locked --git https://github.com/jcyrus/armada armada-tui armada-hook
```

Install [tmux](https://github.com/tmux/tmux) too, which Homebrew does for you. Without it, Armada cannot
show agents you started elsewhere, and those it starts stop when it quits.

</details>

## What it does

- **Who needs you:** every session on the machine, grouped by whether it is waiting, working or idle,
  with a desktop notification when you are away.
- **Live terminals:** see a session in full colour and type into it, whether Armada started it or it is
  in your own tmux. `w` shows them all at once.
- **Sessions outlive it:** agents started from Armada keep running when it quits or crashes, and are
  there when you open it again.
- **Git worktrees:** give a session a worktree and branch of its own, so that two agents in one project
  do not edit the same files.
- **Changed files and activity:** diffs of the session's repository, its model, tokens and tools, and a
  timeline of what every agent did.
- **Subagents:** which ones a Claude Code or Codex session has running, what each was asked to do and
  what it is doing now.
- **Usage:** how much of your Claude, Codex and Antigravity subscriptions is spent, and when each limit
  starts afresh.
- **A shell of your own** below the selected agent, for a quick command.
- **Risk log:** commands such as a force-push or `rm -rf` are highlighted and recorded.

![Every agent's terminal at once](docs/wall.svg)

## Keys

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

The mouse works too: click to select, click a terminal to type into it, drag to copy, and use the wheel
to scroll. Keys, colours and more can be changed: `armada config init` writes a settings file that
explains each of them.

The [guide](docs/guide.md) covers all of this in detail.

## Your data stays on your machine

Armada has no telemetry and no code that connects to the network. Your agents go on talking to their own
services, as they do without it.

To show what it shows, it reads your agents' session files and transcripts in `~/.claude`, `~/.codex` and
`~/.gemini`, the screens of agents in your tmux, and the Git state of the directories they work in. It
keeps this in `~/.armada`:

- **`gates.jsonl`**, the risk log: commands that matched a rule, readable only by you. Values that look like
  credentials are removed first, but that is best effort, so treat the file as private.
- **`recent`**, the directories you last started sessions in.
- **`config.toml` and `rules.toml`**, if you ask for them.
- **`worktrees/`**, if you start sessions in one.
- **`tmux.conf`**, and on macOS **`Armada.app`**, which gives notifications their name and icon.

## Armada cannot block anything

**It is not a guardrail.** Armada observes; it never approves, denies or delays a tool call. Your
agent's own permission prompt does that job. If you need enforcement, use your agent's permission
settings or a sandbox. A crashed or frozen cockpit does not hold up an agent.

## Supported agents

| Agent | Found automatically | Working or idle | Tells you when it is asking permission | Activity and tokens |
|---|---|---|---|---|
| Claude Code | yes | yes | with hooks | yes, with usage limits once hooks are installed |
| Codex | yes | yes | with hooks | yes, with usage limits |
| Antigravity (`agy`) | yes | yes | guessed from its screen | yes, with usage limits once hooks are installed |
| Anything else you start from Armada | – | guessed from its output | no | no |

States Armada has guessed are drawn dimmer than those it was told. The
[guide](docs/guide.md#agents) explains the limits of each agent. Those outside tmux are listed, but only
their own terminal can show them.

## Uninstalling

```bash
armada hooks remove
tmux -L armada kill-server    # stops every agent started from Armada, and its shell
brew uninstall armada
```

Then delete `~/.armada`. Look in `~/.armada/worktrees` first: work in there that you have not committed is
nowhere else.

## Problems and contributions

Report a problem or suggest something in the [issues](https://github.com/jcyrus/armada/issues). Say which
agent, terminal and operating system you use, and what `armada --version` prints. To work on Armada
itself, see [CONTRIBUTING.md](CONTRIBUTING.md).

Armada is an independent project. It is not affiliated with or endorsed by Anthropic, OpenAI or Google.

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
