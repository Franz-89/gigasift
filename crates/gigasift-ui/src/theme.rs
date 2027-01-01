use gigasift_app::settings;
use std::{mem::size_of, ptr::null_mut, sync::OnceLock};
use windows_sys::{
    Win32::{
        Foundation::{ERROR_SUCCESS, FreeLibrary, HWND},
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor},
        },
        System::{
            LibraryLoader::{
                GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
            },
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
        },
        UI::{
            Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
            WindowsAndMessaging::{
                DefWindowProcW, GetForegroundWindow, IsWindowVisible, SPI_GETHIGHCONTRAST,
                SystemParametersInfoW, WM_NCACTIVATE,
            },
        },
    },
    core::PCWSTR,
    w,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Color(pub(crate) u32);

impl Color {
    pub(crate) const fn rgb(rgb: u32) -> Self {
        Self((rgb << 8) | 0xff)
    }

    pub(crate) fn channels(self) -> [f32; 4] {
        self.0.to_be_bytes().map(|value| f32::from(value) / 255.0)
    }

    pub(crate) fn colorref(self) -> u32 {
        let [red, green, blue, _] = self.0.to_be_bytes();
        u32::from_le_bytes([red, green, blue, 0])
    }

    pub(crate) fn luminance(self) -> f32 {
        let [r, g, b, _] = self.channels().map(|c| {
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        r * 0.2126 + g * 0.7152 + b * 0.0722
    }

    pub(crate) fn contrast(self, other: Self) -> f32 {
        let a = self.luminance() + 0.05;
        let b = other.luminance() + 0.05;
        a.max(b) / a.min(b)
    }

    pub(crate) fn mix(self, overlay: Self, fraction: f32) -> Self {
        let base = self.0.to_be_bytes();
        let overlay = overlay.0.to_be_bytes();
        Self(u32::from_be_bytes(std::array::from_fn(|i| {
            (f32::from(base[i]) + (f32::from(overlay[i]) - f32::from(base[i])) * fraction).round()
                as u8
        })))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Theme {
    pub(crate) dark: bool,
    pub(crate) transparent: bool,
    pub(crate) high_contrast: bool,
    pub(crate) background: Color,
    pub(crate) surface: Color,
    pub(crate) border: Color,
    pub(crate) text: Color,
    pub(crate) secondary: Color,
    pub(crate) accent: Color,
}

const PERSONALIZE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");

impl Theme {
    /// That of the system, but for what the user chose. High contrast comes first.
    pub(crate) fn current(chosen: settings::Theme) -> Self {
        let dark = match chosen {
            settings::Theme::System => {
                registry_dword(PERSONALIZE, w!("AppsUseLightTheme")) == Some(0)
            }
            settings::Theme::Light => false,
            settings::Theme::Dark => true,
        };
        let accent = registry_dword(w!("Software\\Microsoft\\Windows\\DWM"), w!("AccentColor"))
            .map_or(Color::rgb(0x0067c0), |abgr| Color::rgb(from_colorref(abgr)));
        let transparent = registry_dword(PERSONALIZE, w!("EnableTransparency")) != Some(0);
        let mut hc = HIGHCONTRASTW {
            cbSize: size_of::<HIGHCONTRASTW>() as u32,
            ..Default::default()
        };
        // SAFETY: SPI writes a HIGHCONTRASTW into the supplied buffer.
        let queried = unsafe {
            SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, (&raw mut hc).cast(), 0)
        };
        let high_contrast = (queried != 0 && hc.dwFlags & HCF_HIGHCONTRASTON != 0).then(|| {
            [COLOR_WINDOW, COLOR_WINDOWTEXT, COLOR_HIGHLIGHT].map(|index| {
                // SAFETY: Each index names a system color.
                Color::rgb(from_colorref(unsafe { GetSysColor(index) }))
            })
        });
        Self::build(dark, accent, transparent, high_contrast)
    }

    pub(crate) fn build(
        dark: bool,
        accent: Color,
        transparent: bool,
        high_contrast: Option<[Color; 3]>,
    ) -> Self {
        if let Some([background, text, accent]) = high_contrast {
            return Self {
                dark: background.luminance() < text.luminance(),
                transparent: false,
                high_contrast: true,
                background,
                surface: background,
                border: text,
                text,
                secondary: text,
                accent,
            };
        }
        let [background, surface, border, text, secondary] = if dark {
            [0x1b1c1f, 0x26282d, 0x3c3f46, 0xf3f4f6, 0xb9bec9]
        } else {
            [0xf4f6fa, 0xffffff, 0xdce1e9, 0x191c23, 0x4c5360]
        }
        .map(Color::rgb);
        Self {
            dark,
            transparent,
            high_contrast: false,
            background,
            surface,
            border,
            text,
            secondary,
            accent,
        }
    }

    pub(crate) fn apply_window(self, window: HWND) {
        let enabled = i32::from(self.dark && !self.high_contrast);
        // SAFETY: DWM consumes the BOOL synchronously. Both attributes take a BOOL. The window
        // belongs to this thread.
        unsafe {
            if DwmSetWindowAttribute(
                window,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&raw const enabled).cast(),
                size_of::<i32>() as u32,
            ) < 0
            {
                DwmSetWindowAttribute(
                    window,
                    19,
                    (&raw const enabled).cast(),
                    size_of::<i32>() as u32,
                );
            }
            // Windows 10 repaints the title bar only when the window becomes active or stops being.
            if IsWindowVisible(window) != 0 {
                let active = usize::from(GetForegroundWindow() == window);
                DefWindowProcW(window, WM_NCACTIVATE, 1 - active, 0);
                DefWindowProcW(window, WM_NCACTIVATE, active, 0);
            }
        }
        if let Some((set, flush)) = *menu_api() {
            // SAFETY: The pointers come from the build-gated system menu API.
            unsafe {
                set(menu_app_mode(self.dark, self.high_contrast));
                flush();
            }
        }
    }
}

fn from_colorref(value: u32) -> u32 {
    let [red, green, blue, _] = value.to_le_bytes();
    u32::from_be_bytes([0, red, green, blue])
}

type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemes = unsafe extern "system" fn();

/// First Windows 10 build (1903) where uxtheme ordinals 135 and 136 are SetPreferredAppMode
/// and FlushMenuThemes; older builds export other functions there.
const MENU_API_MIN_BUILD: u32 = 18362;

/// The uxtheme menu functions, resolved once; `None` below `MENU_API_MIN_BUILD` or on failure.
fn menu_api() -> &'static Option<(SetPreferredAppMode, FlushMenuThemes)> {
    static API: OnceLock<Option<(SetPreferredAppMode, FlushMenuThemes)>> = OnceLock::new();
    API.get_or_init(|| {
        if !menu_api_supported(windows_build()?) {
            return None;
        }
        // SAFETY: uxtheme.dll is a system DLL; the transmutes match the signatures that the
        // checked Windows builds export at these ordinals.
        unsafe {
            let module =
                LoadLibraryExW(w!("uxtheme.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            let (Some(set), Some(flush)) = (
                GetProcAddress(module, 135 as *const u8),
                GetProcAddress(module, 136 as *const u8),
            ) else {
                FreeLibrary(module);
                return None;
            };
            Some((
                std::mem::transmute::<unsafe extern "system" fn() -> isize, SetPreferredAppMode>(
                    set,
                ),
                std::mem::transmute::<unsafe extern "system" fn() -> isize, FlushMenuThemes>(flush),
            ))
        }
    })
}

/// Read the Windows build directly from ntdll.
fn windows_build() -> Option<u32> {
    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }
    type RtlGetVersion = unsafe extern "system" fn(*mut VersionInfo) -> i32;
    // SAFETY: ntdll.dll is always loaded; RtlGetVersion fills the RTL_OSVERSIONINFOW we pass.
    unsafe {
        let module = GetModuleHandleW(w!("ntdll.dll"));
        if module.is_null() {
            return None;
        }
        let function = GetProcAddress(module, c"RtlGetVersion".as_ptr().cast())?;
        let function =
            std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersion>(function);
        let mut info = VersionInfo {
            size: size_of::<VersionInfo>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        (function(&mut info) >= 0).then_some(info.build)
    }
}

fn registry_dword(path: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Both strings are static and NUL terminated, and the DWORD buffer is writable.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            path,
            name,
            RRF_RT_REG_DWORD,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (status == ERROR_SUCCESS && size == size_of::<u32>() as u32).then_some(value)
}

fn menu_api_supported(build: u32) -> bool {
    build >= MENU_API_MIN_BUILD
}

fn menu_app_mode(dark: bool, high_contrast: bool) -> i32 {
    if dark && !high_contrast { 2 } else { 0 }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_and_dark_use_the_design_palette() {
        let accent = Color::rgb(0x0067c0);
        for (dark, colors) in [
            (false, [0xf4f6fa, 0xffffff, 0xdce1e9, 0x191c23, 0x4c5360]),
            (true, [0x1b1c1f, 0x26282d, 0x3c3f46, 0xf3f4f6, 0xb9bec9]),
        ] {
            let theme = Theme::build(dark, accent, true, None);
            assert_eq!(
                [
                    theme.background,
                    theme.surface,
                    theme.border,
                    theme.text,
                    theme.secondary
                ],
                colors.map(Color::rgb)
            );
            assert_eq!(theme.accent, accent);
        }
    }

    #[test]
    fn light_and_dark_text_meet_contrast() {
        for dark in [false, true] {
            let theme = Theme::build(dark, Color::rgb(0x0067c0), true, None);
            assert!(theme.text.contrast(theme.surface) >= 4.5);
            assert!(theme.secondary.contrast(theme.surface) >= 4.5);
        }
    }

    #[test]
    fn high_contrast_wins_over_system_app_theme() {
        let [bg, fg, highlight] = [0x101010, 0xffff00, 0x00ff00].map(Color::rgb);
        let theme = Theme::build(false, Color::rgb(0x0067c0), true, Some([bg, fg, highlight]));
        assert!(theme.high_contrast && theme.dark && !theme.transparent);
        assert_eq!(
            [
                theme.background,
                theme.surface,
                theme.border,
                theme.text,
                theme.secondary,
                theme.accent
            ],
            [bg, bg, fg, fg, fg, highlight]
        );
    }

    #[test]
    fn menu_mode_is_force_dark_only_for_plain_dark() {
        assert_eq!(menu_app_mode(true, false), 2);
        assert_eq!(menu_app_mode(false, false), 0);
        assert_eq!(menu_app_mode(true, true), 0);
    }

    #[test]
    fn menu_ordinals_start_at_windows_1903() {
        assert!(!menu_api_supported(17763));
        assert!(!menu_api_supported(18361));
        assert!(menu_api_supported(18362));
        assert!(menu_api_supported(19045));
    }
}
