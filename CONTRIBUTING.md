# Contributing

Bug reports, ideas and pull requests are welcome. For anything large, open an issue first, so that nobody
does work for nothing.

## Building

You need Rust 1.88 or later, and tmux, which the tests use.

```bash
git clone https://github.com/jcyrus/armada
cd armada
cargo build
cargo run --bin armada
```

To try a build without touching the agents or hooks of an Armada you use, give it a tmux server and a
socket directory of its own:

```bash
ARMADA_TMUX=armada-dev ARMADA_SOCKET_DIR=/tmp/armada-dev cargo run --bin armada
```

## Before opening a pull request

CI runs these on macOS and Linux:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
```

Tests compare what is drawn with the text files in `crates/armada-tui/src/ui/snapshots`, and with the
pictures in `docs/`. If you meant to change how something looks, write them anew and read the difference:

```bash
ARMADA_BLESS=1 cargo test -p armada-tui
```

`crates/armada-tui/tests/cockpit.rs` drives the real program on private tmux servers.

## Two rules

- **Armada never decides for an agent.** The hook must not answer, block or delay a tool call, whatever
  happens to the cockpit.
- **It leaves your tmux alone.** Panes there are looked at and typed into, never resized or rearranged.

## The crates

| Crate | |
|---|---|
| `armada-tui` | the cockpit, and the `armada` program |
| `armada-hook` | the small program that agents run to report to it |
| `armada-adapter` | finds sessions of each agent, and reads what they have done |
| `armada-tmux` | the private tmux server, and the view of panes elsewhere |
| `armada-pty` | runs a program in a terminal and keeps track of its screen |
| `armada-core` | types that the others share |
| `armada-run` | a development tool |

`armada-run` shows a single program through the terminal layer alone, which checks that layer from end to
end. `Ctrl-]` quits.

```bash
cargo run -p armada-run -- vim
```

Making a release is described in [RELEASING.md](RELEASING.md).
