# Releasing

1. On a branch, set the version in `Cargo.toml` and run `cargo check` to update
   `Cargo.lock`. In `CHANGELOG.md`, rename `## [Unreleased]` to the version and
   date, and start an empty `## [Unreleased]` above it. That section becomes the
   release notes. The pull request builds and tries every archive.
2. Once it is merged, tag it from `main`:

   ```bash
   git switch main && git pull --ff-only
   git tag v0.1.0 && git push origin v0.1.0
   ```

3. `release.yml` runs CI on the tag, builds and tries every binary, and creates
   a **draft** release. It stops if the tag, `Cargo.toml` and `CHANGELOG.md`
   disagree.
4. Read the draft on GitHub and publish it. `homebrew.yml` then asks
   [the tap](https://github.com/jcyrus/homebrew-tap) to update its formula,
   unless it is a pre-release.

If a run fails, nothing has been released. Delete the tag, and the draft if there
is one, fix it, and start again.

## Before the first release

- The repository has to be public: Homebrew cannot download from a private one.
- The repository needs a `TAP_UPDATE_TOKEN` secret: a fine-grained token that may
  write the contents of `jcyrus/homebrew-tap`.
- The tap only updates formulae it already has. Add `Formula/armada.rb` there
  before publishing, with the checksums from the draft's `SHA256SUMS`. It has to
  install both `armada` and `armada-hook`, and depend on `tmux`.
