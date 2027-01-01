//! Writes the notices of the libraries inside the programs, which their licenses ask for.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs, io,
    path::Path,
    process::{Command, ExitCode},
};

use serde_json::Value;

const PROGRAMS: [&str; 2] = ["gigasift", "gigasift-ui"];
const TARGETS: [&str; 2] = ["x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc"];
const START: &str = "Gigasift contains the libraries below, under their own licenses.\n\
    The licenses of the Rust standard library are in RUST-LICENSES.html.\n";

pub fn run(args: &[OsString]) -> ExitCode {
    let [file] = args else {
        eprintln!("Usage: cargo xtask notices <new file>");
        return ExitCode::from(2);
    };
    match notices().and_then(|text| fs::write(file, text)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("The notices were not written: {error}");
            ExitCode::FAILURE
        }
    }
}

fn notices() -> io::Result<String> {
    // What is linked can differ by processor, and one installer carries both.
    let mut libraries = BTreeMap::new();
    for target in TARGETS {
        linked(&metadata(target)?, &mut libraries)?;
    }
    written(&libraries)
}

fn metadata(target: &str) -> io::Result<Value> {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(["--filter-platform", target])
        .output()?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(said.into_owned()));
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

struct Library {
    license: String,
    texts: Vec<String>,
}

fn array(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

/// Adds what the programs are built from: not what builds or tests them, nor our own crates.
fn linked(metadata: &Value, libraries: &mut BTreeMap<String, Library>) -> io::Result<()> {
    let packages: BTreeMap<_, _> = array(&metadata["packages"])
        .filter_map(|package| Some((package["id"].as_str()?, package)))
        .collect();
    let nodes: BTreeMap<_, _> = array(&metadata["resolve"]["nodes"])
        .filter_map(|node| Some((node["id"].as_str()?, node)))
        .collect();
    let mut next: Vec<&str> = packages
        .iter()
        .filter(|(_, package)| {
            let name = package["name"].as_str();
            package["source"].is_null() && name.is_some_and(|name| PROGRAMS.contains(&name))
        })
        .map(|(id, _)| *id)
        .collect();
    if next.len() != PROGRAMS.len() {
        return Err(io::Error::other("the programs were not found"));
    }
    let mut seen = BTreeSet::new();
    while let Some(id) = next.pop() {
        if !seen.insert(id) {
            continue;
        }
        let package = packages[id];
        // A macro runs while the program is built: neither it nor what it needs is in there.
        let only_builds = array(&package["targets"])
            .any(|target| array(&target["kind"]).any(|kind| kind == "proc-macro"));
        if only_builds {
            continue;
        }
        let normal = |dep: &&Value| array(&dep["dep_kinds"]).any(|kind| kind["kind"].is_null());
        let deps = array(&nodes[id]["deps"]).filter(normal);
        next.extend(deps.filter_map(|dep| dep["pkg"].as_str()));
        if package["source"].is_null() {
            continue;
        }
        let said = |key: &str| package[key].as_str().unwrap_or_default();
        let name = format!("{} {}", said("name"), said("version"));
        let folder = Path::new(said("manifest_path")).parent();
        let texts = licenses(folder.expect("a manifest is in a folder"))?;
        if texts.is_empty() {
            return Err(io::Error::other(format!("{name} has no license file")));
        }
        let license = said("license").to_owned();
        libraries.insert(name, Library { license, texts });
    }
    Ok(())
}

fn licenses(folder: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let wanted = ["license", "licence", "copying", "copyright", "notice"];
        if entry.file_type()?.is_file() && wanted.iter().any(|start| name.starts_with(start)) {
            files.push(entry.path());
        }
    }
    files.sort();
    let text = |path| Ok(fs::read_to_string(path)?.replace("\r\n", "\n"));
    files.iter().map(text).collect()
}

/// Each text once, after the libraries it is of.
fn written(libraries: &BTreeMap<String, Library>) -> io::Result<String> {
    if libraries.is_empty() {
        return Err(io::Error::other("there are no libraries"));
    }
    let mut texts: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut all = format!("{START}\n");
    for (name, library) in libraries {
        all += &format!("{name}: {}\n", library.license);
        for text in &library.texts {
            texts.entry(text.trim()).or_default().push(name);
        }
    }
    let mut texts: Vec<_> = texts.into_iter().collect();
    texts.sort_by(|one, other| one.1.cmp(&other.1));
    for (text, names) in texts {
        let line = "-".repeat(80);
        all += &format!("\n{line}\n{}\n{line}\n\n{text}\n", names.join(", "));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_library_of_the_programs_has_its_license() {
        let text = notices().unwrap();
        for name in ["blake3 ", "windows-sys ", "zip ", "lexopt "] {
            let of = |line: &&str| line.starts_with(name) && line.contains(": ");
            assert_eq!(text.lines().filter(of).count(), 1, "{name}");
        }
        // Only for the tests, only for the build, and our own.
        for name in ["\ntempfile ", "\nembed-manifest ", "\nsyn ", "\ngigasift"] {
            assert!(!text.contains(name), "{name}");
        }
        assert!(text.contains("Permission is hereby granted"));
    }

    #[test]
    fn nothing_found_is_an_error() {
        assert!(written(&BTreeMap::new()).is_err());
        assert!(linked(&Value::Null, &mut BTreeMap::new()).is_err());
    }

    #[test]
    fn a_text_is_written_once() {
        let library = |license: &str| Library {
            license: license.to_owned(),
            texts: vec!["The same words\n".to_owned()],
        };
        let libraries = [("a 1", library("MIT")), ("b 2", library("ISC"))];
        let text = written(&libraries.map(|(name, of)| (name.to_owned(), of)).into()).unwrap();
        assert!(text.contains("a 1: MIT\nb 2: ISC\n"));
        assert!(text.contains("\na 1, b 2\n"));
        assert_eq!(text.matches("The same words").count(), 1);
    }
}
