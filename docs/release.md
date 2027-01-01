# How a version comes out

The files people download are built by GitHub, never on a PC. They are not signed, and the program
does not look for new versions: who wants one downloads it and installs it over the old one.

## What a version contains

| File | For |
|---|---|
| `Gigasift-<version>-setup.exe` | Everyone. One installer for x64 and ARM64, in English and Italian |
| `Gigasift-<version>-portable-x64.zip`, `…-arm64.zip` | Who does not want to install |
| `SHA256SUMS.txt` | Checking that a file is the one published |

The installer puts the programs in `Program Files`. The window restarts itself as administrator, so
it must be where no other program can replace it. It adds the folder to the `PATH` of the PC unless
that box is cleared, and takes it away again when it is removed.

## Steps

1. In a pull request, raise `version` in `Cargo.toml`, run `cargo check` so that `Cargo.lock`
   follows, and add the section `## <version>` to `CHANGELOG.md`.
2. Merge it, then tag that commit: `git tag v<version>` and `git push origin v<version>`.
3. The `Release` workflow runs all the checks, builds the packages, installs, updates and removes
   them on a clean machine, and prepares a **draft**. It stops if the tag and `Cargo.toml` differ, if
   the version is already published, or if the changelog says nothing of it.
4. Try the files of the draft by hand, then publish it: `gh release edit v<version> --draft=false`.

Starting the workflow by hand prepares the same draft without a tag. Delete it after a trial with
`gh release delete v<version>`.

## Building the packages on a PC

`packaging/build.ps1` needs Inno Setup 6 and the C++ build tools for x64 and ARM64, and writes in
`target\package`. `packaging/test-install.ps1` runs only on GitHub, because it changes the `PATH` and
the programs of the PC.

## The pictures of the README

`docs/images` holds pictures of the demo data, never of a real disk. When the window changes, make them
again with
`cargo test -p gigasift-ui --lib -- --ignored --exact model::fixture::pictures`, which writes in
`target\gigasift-ui-pictures`, and convert `map`, `suggestions`, `duplicates` and `programs`, in
English, light and dark, at 144 dpi, to PNG.
