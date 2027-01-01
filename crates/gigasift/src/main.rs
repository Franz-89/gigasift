#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod show;
#[cfg(windows)]
mod terminal;
#[cfg(windows)]
mod words;

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let _running = gigasift_win::running::announce();
    cli::run(std::env::args_os().skip(1))
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("gigasift runs only on Windows for now");
    std::process::ExitCode::FAILURE
}
