#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    #[cfg(windows)]
    {
        use windows_sys::{
            Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW},
            w,
        };

        match unhoard_ui::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let message: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
                // SAFETY: Both strings are terminated and live until the message box returns.
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        message.as_ptr(),
                        w!("Unhoard"),
                        MB_OK | MB_ICONERROR,
                    );
                }
                ExitCode::FAILURE
            }
        }
    }

    #[cfg(not(windows))]
    {
        eprintln!("Unhoard UI requires Windows.");
        ExitCode::FAILURE
    }
}
