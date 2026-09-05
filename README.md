# Armada

A local-first supervisor for concurrent AI coding agents.

Armada runs your agent sessions — *vessels* — as supervised PTY processes, streams what they
are doing in real time, tracks the files they touch, and stops them at *gates*: the operations
you want to approve yourself before they happen.

> **Status: pre-alpha.** Milestone M0 is in progress. Nothing here is usable yet.

## What it is

- **`armadad`** — a low-overhead Rust daemon that owns the vessels, maintains a terminal
  emulator per session, and brokers approval gates.
- **`armada`** — a keyboard-first ratatui cockpit for local orchestration, live output, PTY
  takeover, and in-terminal diff review.
- **A companion PWA** — served by the daemon over Tailscale, for triaging and approving from
  your phone while the agents keep working.

## Gates, honestly

Gates are **cooperative**. They work through Claude Code's `PreToolUse` hooks and an MCP proxy,
which is enough to genuinely block a destructive `bash` command, a `git push`, or a schema
migration before it runs.

They are **not a sandbox**. An adversarial or badly confused agent could route around them.
Armada therefore declares a *fidelity* level per vessel and shows it in the UI — a vessel whose
gates are merely advisory never looks like one where they are enforced. Presenting a guess as a
guarantee is the one thing this project will not do.

Real enforcement (`sandbox-exec`, Landlock + seccomp) is a later conversation.

## Supported agents

| Agent | Fidelity |
|---|---|
| Claude Code | Enforcing — real gates via hooks, real tool telemetry |
| Any other PTY process | Observe-only — live output, attach, kill, file diffs; no gates |

## Building

Requires Rust 1.85+ (edition 2024).

```bash
cargo build --release
cargo test --workspace
```

Run a single vessel and mirror it to your terminal — the M0 development harness:

```bash
cargo run -p armada-run -- vim      # or: top, claude, sh
```

It renders through the keyframe/delta codec rather than piping the PTY straight
to stdout, so it doubles as an end-to-end check that the frame stream can drive
a real terminal. `Ctrl-]` quits, terminating the vessel and its process group.

## Seeing sessions Armada did not start

The cockpit discovers Claude Code and `agy` sessions running anywhere on the
machine and lists them alongside its own vessels. That needs no configuration:
both agents already publish enough to find them.

Discovered sessions are **observe-only** — Armada cannot attach to a terminal it
did not create, and does not pretend otherwise. To give them real states,
activity and gates, install the hook:

```bash
armada hooks install    # every Claude Code session reports to the cockpit
armada hooks status
armada hooks remove     # undo
```

This edits `~/.claude/settings.json`, which is why it is a command you run
rather than something the cockpit arranges on first start. It **merges** with
hooks you already have, backs the file up first, and removing it restores the
file exactly. The hook no-ops when the cockpit is not running.

## License

Dual-licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without
any additional terms or conditions.
