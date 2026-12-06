# Contributing

Open an issue or discussion before a large change. Keep changes focused, include regression coverage, and preserve the safety boundary between dry-run inspection and window-moving restore actions.

Before opening a pull request, run:

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
sh tests/install-unix.sh /path/to/scratch /path/to/release-assets
```

Run graphical restore tests only in an isolated compositor with disposable profiles and a separate state directory. Never test a mutating restore against a real desktop unless its owner explicitly authorizes it.
