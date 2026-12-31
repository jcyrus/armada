# Guide

The details behind the [README](../README.md). Inside Armada, `?` lists every key.

- [What is on screen](#what-is-on-screen)
- [Starting a session](#starting-a-session)
- [Your shell](#your-shell)
- [Scrolling and copying](#scrolling-and-copying)
- [Layout and colours](#layout-and-colours)
- [Settings](#settings)
- [Notifications](#notifications)
- [Hooks](#hooks)
- [Agents](#agents)
- [How it uses tmux](#how-it-uses-tmux)
- [Risk log](#risk-log)

## What is on screen

- **Fleet:** every session, grouped by whether it needs you, is working, is idle or has ended.
- **Terminal:** the selected session's own screen. `w` shows every session's at once.
- **Details:** its model, context, tokens, tools, skills and MCP servers, read from the agent's own
  transcripts, and how much of your Codex allowance is spent.
- **Subagents:** those the session has had in the last 30 minutes, if any: what each was asked to do,
  for how long, its current tool and the tokens it has written. `⑂2` in the fleet means that two are
  running. One that has written nothing for five minutes is called quiet and not counted, since one
  that dies with its session never says so. In a narrower window, `i` shows them.
- **Changed files:** what is modified in its repository; `f` shows the diffs. Files the agent edited
  itself are marked `◆`. Git is read without taking its lock.
- **Timeline:** what every agent did. `t` shows all of it.
- **Usage:** how much of each subscription is used, for the account rather than one session. A pie
  shows the limit nearest to being used up, and beside it are the first two with the time until they
  start afresh. In a narrower window there are only the numbers. Claude Code and Antigravity tell of
  this through [their status line](#hooks).

## Starting a session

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

## Your shell

Press `s` for a shell below the selected agent. It starts in the selected session's directory and there
is one for the whole cockpit. `Ctrl-]` steps back out, `S` puts it away while it goes on running, and
`exit` ends it. `Z` gives it the whole screen, which it always has below 90 columns, in a low window, or
when opened from the wall.

It takes the lower third of the agent's place. Agents started from Armada are resized to what is left.
Those in your own tmux never are, so the bottom of their screen is cut off until you put the shell away.

It runs on Armada's own tmux server and outlives the cockpit as agents do, but `tmux` typed in it means
your server, not Armada's. `Q` stops it along with the agents, after asking.

## Scrolling and copying

The wheel scrolls the terminal it is over. `PgUp` and `PgDn` scroll the selected session, with `Shift`
while you type into it. An agent that fills the screen, as Claude Code can, keeps its own history, so
the wheel and `PgUp` are passed on to it.

Armada starts and resumes Codex with `--no-alt-screen` so tmux can keep scrollback.
For Codex started elsewhere, add the same flag when launching it. In an existing session
with no scrollback, press `Enter` to focus Codex, then `Ctrl-T` to open its transcript.
Use `PgUp` and `PgDn` without Shift there, and `q` to close it.

From the fleet, select a Codex session and press `T` to read its recent messages in Armada.
This also works for a discovered session once Armada has matched it to a Codex rollout.
Scroll with the wheel, arrows, or page keys. `Home` and `End` jump to either end.
Press `Esc` to close and reopen to refresh. The snapshot reads completed text messages
from the last 16 MiB of the rollout and omits tool output and images.

To copy, drag over a terminal. The text is copied when you let go, while typing as well as from the fleet, and
never includes the panes beside it. To copy something older, scroll back to it first; a selection
covers one screen.

Over SSH the text is sent to your own terminal's clipboard (OSC 52), which your terminal has to
allow. If Armada itself runs in tmux there, that needs `set -g set-clipboard on`.

Press `m` to hand the mouse back to your terminal and use its own selection instead.

## Layout and colours

The layout follows the size of the window: below 90 columns one pane at a time, from 90 the fleet
beside a terminal, from 180 the details as well, and from 36 rows the timeline underneath, with the usage of
your subscriptions beside it from 90 columns. Colours
fall back to 256 where there is no truecolor, and `NO_COLOR` is respected.

Armada sits on your terminal's own background and fits its colours to it. Where that is light, or the
terminal does not say, it is navy; `background = "#08121f"` under `[theme]` makes it so everywhere.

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

## Hooks

Finding sessions needs no setup, and Claude Code sessions started from Armada report to it by
themselves. For every other one to say the moment it starts a tool, asks permission or stops to wait
for you, install the hooks:

```bash
armada hooks install          # every agent found here; or name one: claude, codex, agy
armada hooks status
armada hooks remove           # undo
```

This edits `~/.claude/settings.json`, `~/.codex/hooks.json` and `~/.gemini/config/hooks.json`, so it
is a command you run rather than something the cockpit does by itself. It merges with hooks you
already have and backs each file up first. The hooks do nothing when no cockpit is running.

Claude Code and Antigravity tell how much of your subscription is used only to the command that draws
their status line. So for these, installing also changes `statusLine`, in `~/.claude/settings.json` and
`~/.gemini/antigravity-cli/settings.json`: Armada's command passes the limits on to the cockpit, and
nothing else, and then runs yours, whose output is shown as before. Where you have none, Antigravity
keeps its built-in line. One that you have turned off is left alone, and its limits stay unknown.
`armada hooks remove` puts back what was there. Codex needs none of this.

The limits last heard are kept in `~/.armada/limits.json`, for the next time you open Armada. They are
as recent as the agent's last reply, so use on another machine shows once you use the agent here.

Codex skips new hooks until you trust them: run `/hooks` in Codex and approve the `armada-hook`
entries.

If you open a second cockpit, it takes over the hooks and the first one says so. The first gets
them back when the second closes.

## Agents

- **agy** offers no safe way to watch for permission requests: a hook that merely observes counts as
  permission. Armada leaves that hook alone, so agy's commands are not in the risk log either.
  Instead, when an agent that should be working falls silent, Armada looks at its screen for a list
  of choices, and says that it *seems* to ask. This needs tmux. It also covers Codex without hooks.
- **Codex** does not record which terminal a session is in. If you open several in one folder and
  they cannot be told apart, they are listed without activity.
- **Subagents** are shown for Claude Code and Codex, but not yet for agy. Codex ones are shown for as
  long as Codex keeps them open.
- When you answer a Codex request in its own terminal, Armada goes on saying it needs you until the
  command finishes. Answering from inside Armada clears it at once.

States Armada has guessed are drawn dimmer than those it was told.

## How it uses tmux

Agents you start from Armada run on a tmux server of its own (`tmux -L armada`), separate from
yours and with its own configuration. Your tmux settings are never read or changed.

For agents already running in *your* tmux, Armada takes pictures of the pane and sends your
keystrokes to it. It never resizes those panes. `x` stops an agent there only after you confirm, by
asking it to exit; the pane and its shell stay. Sessions outside tmux are listed, but only
their own terminal can show them.

Without tmux, Armada still works, but agents it starts stop when it quits. It says so on screen,
and again when you quit.

## Risk log

Commands matching a rule are appended to `~/.armada/gates.jsonl`, readable only by you. An entry
means the command was about to run, not that anyone approved it. Values that look like credentials
are removed first; that is best effort, so treat the file as private anyway.

```bash
armada rules            # which rules are loaded, and from where
armada rules init       # write ~/.armada/rules.toml to edit; changes apply live
```
