#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> std::process::ExitCode {
    use std::process::ExitCode;

    #[cfg(windows)]
    {
        use unhoard_app::text::{Locale, TextKey, text};
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        match unhoard_ui::run(std::env::args_os().skip(1)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let message: Vec<_> = error.to_string().encode_utf16().chain([0]).collect();
                let title: Vec<_> = text(Locale::En, TextKey::AppName)
                    .encode_utf16()
                    .chain([0])
                    .collect();
                // SAFETY: Both strings are terminated and live until the message box returns.
                unsafe {
                    MessageBoxW(
                        std::ptr::null_mut(),
                        message.as_ptr(),
                        title.as_ptr(),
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
