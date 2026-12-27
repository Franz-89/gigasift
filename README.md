# Unhoard

A fast disk space analyzer: it shows what fills a disk and helps you get the space back.
Windows first, macOS later.

**Status: in development.** There is nothing to install yet. So far the repository holds
the platform-independent file tree (`crates/unhoard-core`).

## Build and test

The Rust version is pinned in `rust-toolchain.toml`.

```sh
cargo build --release --workspace
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

CI runs the tests with [cargo-nextest](https://nexte.st/): `cargo nextest run --workspace`.

Once per clone, to refuse commits with unformatted Rust:

```sh
git config core.hooksPath .githooks
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
