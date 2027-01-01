//! `gigasift volumes`.

use std::io::{self, Write};
use std::path::Path;

use gigasift_win::volume::{DriveKind, SkipReason, SkippedVolume, Volume, survey_volumes};
use serde_json::{Value, json};

use crate::show::{disk, envelope, printable, size};

pub fn run(json: bool, out: &mut impl Write) -> io::Result<()> {
    let survey = survey_volumes();
    // The list is still worth printing if the warnings cannot be.
    let _ = write_warnings(&survey.skipped, &mut io::stderr().lock());
    if json {
        write_json(&survey.volumes, out)
    } else {
        write_table(&survey.volumes, out)
    }
}

fn write_warnings(skipped: &[SkippedVolume], out: &mut impl Write) -> io::Result<()> {
    for volume in skipped {
        let reason = match volume.reason {
            SkipReason::Locked => "locked",
            SkipReason::NotResponding => "not responding",
            SkipReason::Unreadable => "unreadable",
        };
        let root = printable(&disk(Path::new(&volume.root)));
        writeln!(out, "gigasift: warning: {root} left out: {reason}")?;
    }
    Ok(())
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
                "root": disk(Path::new(&volume.root)),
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
    let value = envelope("volumes", [("volumes", Value::Array(volumes))]);
    serde_json::to_writer_pretty(&mut *out, &value)?;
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
            let drive = match volume.rotational {
                Some(true) => "HDD",
                Some(false) => "SSD",
                None => "-",
            };
            [
                printable(&disk(Path::new(&volume.root))),
                printable(&volume.label),
                printable(&volume.file_system),
                kind_name(volume.kind).to_string(),
                drive.to_string(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_volume_left_out_gets_a_warning_line() {
        let skipped = [
            (r"D:\", SkipReason::Locked),
            ("Z:\\", SkipReason::NotResponding),
            ("C:\\mnt\\a\x1b\\", SkipReason::Unreadable),
        ]
        .map(|(root, reason)| SkippedVolume {
            root: root.to_string(),
            reason,
        });
        let mut out = Vec::new();

        write_warnings(&skipped, &mut out).unwrap();

        assert_eq!(
            String::from_utf8(out).unwrap(),
            "gigasift: warning: D:\\ left out: locked\n\
             gigasift: warning: Z:\\ left out: not responding\n\
             gigasift: warning: C:\\mnt\\a<U+001B>\\ left out: unreadable\n"
        );
    }
}
