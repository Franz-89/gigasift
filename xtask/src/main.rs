//! Chores of the repository: `cargo xtask <chore>`.

#[cfg(windows)]
mod bench;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.split_first() {
        Some((chore, rest)) if chore == "bench" => bench::run(rest),
        _ => {
            eprintln!("Usage: cargo xtask bench <drive> [--rounds N]");
            std::process::ExitCode::from(2)
        }
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("the chores run only on Windows for now");
    std::process::ExitCode::FAILURE
}
