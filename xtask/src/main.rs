//! Chores of the repository: `cargo xtask <chore>`.

#[cfg(windows)]
mod bench;
#[cfg(windows)]
mod notices;
#[cfg(windows)]
mod try_actions;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.split_first() {
        Some((chore, rest)) if chore == "bench" => bench::run(rest),
        Some((chore, rest)) if chore == "notices" => notices::run(rest),
        Some((chore, rest)) if chore == "try-actions" => try_actions::run(rest),
        Some((chore, rest)) if chore == "look-at" => try_actions::look_at(rest),
        _ => {
            eprintln!("Usage: cargo xtask bench <drive> [--rounds N]");
            eprintln!("       cargo xtask notices <new file>");
            eprintln!("       cargo xtask try-actions <new folder>");
            eprintln!("       cargo xtask look-at <existing folder>");
            eprintln!(
                "For try-actions a folder outside OneDrive is better: a sync program may touch \
                 the files meanwhile."
            );
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("the chores run only on Windows for now");
    std::process::ExitCode::FAILURE
}
