//! The command line.

use std::ffi::OsString;
use std::io::{self, Write};
use std::process::ExitCode;

use serde_json::json;
use unhoard_win::volume::{DriveKind, Volume, list_volumes};

const USAGE: &str = "\
Usage:
  unhoard volumes [--json]   list the drives and how full they are
  unhoard --help             show this help
  unhoard --version          show the version
";

enum Command {
    Help,
    Version,
    Volumes { json: bool },
}

pub fn run(args: impl Iterator<Item = OsString>) -> ExitCode {
    let command = match parse(args) {
        Ok(command) => command,
        Err(complaint) => {
            // Nothing is left to report to if standard error is gone.
            let _ = write!(io::stderr(), "unhoard: {complaint}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match execute(command, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        // The reader has all it wanted, as in `unhoard volumes | more`.
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            let _ = writeln!(io::stderr(), "unhoard: cannot write the output: {error}");
            ExitCode::FAILURE
        }
    }
}

fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Command, String> {
    let Some(first) = args.next() else {
        return Err("no command".to_string());
    };
    let mut command = match first.to_str() {
        Some("volumes") => Command::Volumes { json: false },
        Some("-h" | "--help") => Command::Help,
        Some("-V" | "--version") => Command::Version,
        _ => return Err(format!("unknown command '{}'", first.display())),
    };
    for arg in args {
        match (&mut command, arg.to_str()) {
            (_, Some("-h" | "--help")) => return Ok(Command::Help),
            (Command::Volumes { json }, Some("--json")) => *json = true,
            _ => return Err(format!("unexpected argument '{}'", arg.display())),
        }
    }
    Ok(command)
}

fn execute(command: Command, out: &mut impl Write) -> io::Result<()> {
    match command {
        Command::Help => out.write_all(USAGE.as_bytes()),
        Command::Version => writeln!(out, "unhoard {}", env!("CARGO_PKG_VERSION")),
        Command::Volumes { json: true } => write_json(&list_volumes(), out),
        Command::Volumes { json: false } => write_table(&list_volumes(), out),
    }
}

fn kind_name(kind: DriveKind) -> &'static str {
    match kind {
        DriveKind::Fixed => "fixed",
        DriveKind::Removable => "removable",
        DriveKind::Network => "network",
        DriveKind::Other => "other",
    }
}

fn write_json(volumes: &[Volume], out: &mut impl Write) -> io::Result<()> {
    let volumes: Vec<_> = volumes
        .iter()
        .map(|volume| {
            json!({
                "root": volume.root,
                "label": volume.label,
                "file_system": volume.file_system,
                // A string: JSON readers that use doubles would round a 64-bit number.
                "volume_id": format!("{:016x}", volume.volume_id),
                "total": volume.total,
                "free": volume.free,
                "kind": kind_name(volume.kind),
                "rotational": volume.rotational,
            })
        })
        .collect();
    serde_json::to_writer_pretty(&mut *out, &volumes)?;
    writeln!(out)
}

fn write_table(volumes: &[Volume], out: &mut impl Write) -> io::Result<()> {
    let header = [
        "ROOT",
        "LABEL",
        "FILE SYSTEM",
        "KIND",
        "DISK",
        "TOTAL",
        "FREE",
    ]
    .map(String::from);
    let rows: Vec<[String; 7]> = std::iter::once(header)
        .chain(volumes.iter().map(|volume| {
            let disk = match volume.rotational {
                Some(true) => "HDD",
                Some(false) => "SSD",
                None => "-",
            };
            [
                printable(&volume.root),
                printable(&volume.label),
                printable(&volume.file_system),
                kind_name(volume.kind).to_string(),
                disk.to_string(),
                size(volume.total),
                size(volume.free),
            ]
        }))
        .collect();

    let mut widths = [0; 7];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    for row in &rows {
        let [root, label, file_system, kind, disk, total, free] = row;
        let [w0, w1, w2, w3, w4, w5, w6] = widths;
        writeln!(
            out,
            "{root:w0$}  {label:w1$}  {file_system:w2$}  {kind:w3$}  {disk:w4$}  \
             {total:>w5$}  {free:>w6$}"
        )?;
    }
    Ok(())
}

/// Names come from the disk: control characters must not reach the terminal.
fn printable(text: &str) -> String {
    text.replace(char::is_control, "?")
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    // 1023.95 and more would print as "1024.0".
    while value >= 1023.95 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_use_binary_units() {
        for (bytes, text) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (1536, "1.5 KiB"),
            (1_048_575, "1.0 MiB"),
            (500 << 30, "500.0 GiB"),
            (u64::MAX, "16.0 EiB"),
        ] {
            assert_eq!(size(bytes), text, "{bytes}");
        }
    }

    #[test]
    fn control_characters_in_names_are_not_printed() {
        assert_eq!(printable("a\x1b[2Jb\r\n"), "a?[2Jb??");
        assert_eq!(printable("Dati é 東京"), "Dati é 東京");
    }
}
