# cyanox

Native Git client with a commit graph. It is a Rust application built on GPUI and libgit2.

## What it does

- Opens a repository and draws its commit graph
- Lists branches, tags, and uncommitted changes
- Stages files and commits from the source-control pane
- Opens a file as a view, an editable worktree buffer, or a diff
- Colors the open file from its extension, or from a language you pick in the status bar

## Build

cargo build --release
cargo run --release -- path\to\repo

## Tests

The default suite does not touch a machine-specific repository:

cargo test --offline

Ignored timing tests run only when CYANOX_HISTORY_REPO points at a Git repository. That path is not stored in the source.

## License

MIT. See LICENSE.