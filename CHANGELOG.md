# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Usage of your subscriptions:** beside the timeline, how much of the limits of
  Claude Code, Codex and Antigravity is used, and when they start afresh. For
  Claude Code and Antigravity, run `armada hooks install` again: they only tell
  their status line, so Armada puts itself in front of the command that draws it.
  Yours is still drawn, and `armada hooks remove` puts it back.

### Changed

- The shell opens below the selected agent rather than in the timeline's place.

## [0.2.0] - 2026-12-25

### Added

- **Subagents:** the details of a Claude Code or Codex session list the
  subagents it has running or has just had, with what each is doing. The fleet
  and the header count those that are running. This has been tried with Claude
  Code, but not yet with a live Codex session.

## [0.1.0] - 2026-12-24

The first release: one terminal for every AI coding agent on your machine.

### Added

- **Fleet:** finds the Claude Code, Codex and Antigravity (`agy`) sessions on
  the machine, and shows what each is doing and which ones need you.
- **Live terminals:** see and type into sessions started from Armada or running
  in your own tmux, one at a time or all at once. Scroll back, and drag to copy.
- **Sessions that outlive the cockpit:** agents started from Armada run on a
  tmux server of its own, and are there when you open it again.
- **Git worktrees:** start a session in a worktree and branch of its own. When
  you dismiss it, Armada offers to remove them, if no work would be lost.
- **A shell of your own** below the fleet.
- **Details, changed files and a timeline:** model, tokens and tools, diffs of
  the session's repository, and what every agent did.
- **Notifications** when an agent asks something or finishes while you are away.
- **Optional hooks** for Claude Code, Codex and agy, which report activity at
  once and can never block a tool call.
- **Risk log** of commands such as a force-push or `rm -rf`.
- **Settings** for keys, colours, projects and notifications, applied live.

[Unreleased]: https://github.com/jcyrus/armada/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/jcyrus/armada/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/jcyrus/armada/releases/tag/v0.1.0
