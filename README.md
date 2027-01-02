<p align="center"><img src="assets/gigasift.svg" width="96" alt=""></p>
<h1 align="center">Gigasift</h1>
<p align="center">Finds out what fills your disk, and helps you get the space back.<br>
Free and open source, for Windows 10 and 11.</p>
<p align="center"><a href="https://github.com/Franz-89/gigasift/releases/latest"><b>Download</b></a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/map-dark.png">
  <img src="docs/images/map-light.png" alt="The map of a folder: each file is as large as the space it takes">
</picture>

- **Fast.** As administrator it reads the file index of an NTFS drive instead of opening every
  folder. A system drive with 2.5 million entries took [about 10 seconds](docs/bench.md).
- **Says what can go, and why.** Temporary files, caches, old downloads, files that a project can
  build again. What is surely safe is kept apart from what only you can judge.
- **Careful.** It shows the whole list and asks before it touches anything. Things go to the Recycle
  Bin, and deleting for good is always a separate question.
- **Private.** It never connects to the internet: no account, no statistics, no advertising.

## What it does

| | |
|---|---|
| **Folders and map** | Browse, sort and search what takes up the space, as a list or as a map |
| **Suggestions** | What could be removed, zipped or made smaller, with the reason |
| **Duplicates** | Files and folders with the same content, wherever they are, whatever their name |
| **Programs** | What is installed, how much space it takes, when it was last used, and its uninstaller |
| **Compress** | Makes programs and games smaller where they are. They go on working as before |
| **Zip** | Zips a folder, checks the zip, and only then moves the folder to the Recycle Bin |

### Suggestions

Each one says why it is there and what happens when it goes. Nothing is removed until you confirm.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/suggestions-dark.png">
  <img src="docs/images/suggestions-light.png" alt="The suggestions, with the safe ones apart">
</picture>

### Duplicates

One copy of each group is proposed to stay, and the last one can never be selected.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/duplicates-dark.png">
  <img src="docs/images/duplicates-light.png" alt="A group of duplicates, with a preview and the copy proposed to stay">
</picture>

### Programs

What is large and has not been used for a while comes first.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/programs-dark.png">
  <img src="docs/images/programs-light.png" alt="The installed programs, with those that are little used first">
</picture>

## Install

Get a file from the [latest release](https://github.com/Franz-89/gigasift/releases/latest):

| File | For |
|---|---|
| `Gigasift-…-setup.exe` | Most people. It is right for every processor |
| `Gigasift-…-portable-x64.zip` | Running it without installing: unpack it and open `gigasift-ui.exe` |
| `Gigasift-…-portable-arm64.zip` | The same, for PCs with an ARM processor |

**Windows may say that it protected your PC.** The files are not signed, as a certificate costs money
every year, and Windows warns about programs it does not know. If you got the file from the page
above, choose `More info`, then `Run anyway`. When it asks for
administrator rights, Windows calls the publisher unknown, for the same reason. To be sure that it is the file published there, compare
what this prints in PowerShell with its line in `SHA256SUMS.txt`:

```powershell
Get-FileHash .\Gigasift-*-setup.exe
```

**To update**, download the new version and install it over the old one. Your settings stay.
Gigasift does not look for new versions: to hear of them, choose `Watch` > `Custom` > `Releases`
at the top of this page.

**To remove it**, use the settings of Windows. It asks whether to remove the saved scans and the
settings too. The log of what was removed from your disks stays.

## Administrator rights

Gigasift asks for them when it starts, because Windows gives the file index of a drive only to
administrators. If you say no it works all the same, but it goes folder by folder, which takes longer,
and sees only what your account can open. The settings have a switch to stop the question.

## What it never removes

Windows itself, installed programs (their own uninstaller does that), the folders of other users,
whole drives, and its own data. Folders such as Documents, Desktop and Downloads stay, while
what is in them may go. In a synced folder it warns you, because what you remove there
disappears from the cloud too. The full list is under [Safety](docs/command-line.md#safety).

Everything it does is written in a log, which you open with `Operations journal` on the first page.

## Command line

`gigasift` does the same from a terminal, and answers in JSON for scripts:

```text
> gigasift suggest C:\
> gigasift duplicates D:\photos
> gigasift delete D:\old --dry-run
```

See [the command line](docs/command-line.md) and [its JSON](docs/json.md).

## Good to know

- The languages are English and Italian. The window follows the language of Windows.
- It scans network folders and every kind of drive. The quick scan and compressing in place need an
  NTFS drive of this PC.
- It is a young program. The tests run on Windows Server 2022 and 2025 and on Windows 11 on ARM, and
  it was tried by hand on Windows 10. Nobody has yet tried by hand the window on Windows 11, a
  mechanical drive, or an account that is not an administrator. If something goes wrong, please
  [open an issue](https://github.com/Franz-89/gigasift/issues).

## Build it yourself

You need Windows, Rust, and the C++ build tools of Visual Studio with the Windows SDK. The version of
Rust is pinned in `rust-toolchain.toml`.

```sh
cargo run --release -p gigasift-ui
cargo build --release -p gigasift
```

To work on it:

```sh
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

CI runs the tests with [cargo-nextest](https://nexte.st/): `cargo nextest run --workspace`.

Once per clone, to refuse commits with unformatted Rust:

```sh
git config core.hooksPath .githooks
```

## Documents

- [docs/command-line.md](docs/command-line.md): every command, the rules it follows and its exit codes.
- [docs/json.md](docs/json.md): the JSON output, for scripts.
- [docs/bench.md](docs/bench.md): speed and memory.
- [docs/recycle-bin.md](docs/recycle-bin.md): how the Recycle Bin of Windows behaves.
- [docs/release.md](docs/release.md): how a version comes out.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
