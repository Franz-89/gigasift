use unhoard_app::host::LocalDateTime;
use unhoard_app::text::{Locale, TextKey, format_date, text};

#[test]
fn dates_and_labels_follow_the_window_language() {
    let local = Some(LocalDateTime {
        year: 2026,
        month: 12,
        day: 29,
        hour: 19,
        minute: 35,
    });

    assert_eq!(format_date(Locale::It, local), "29/12/2026 19:35");
    assert_eq!(format_date(Locale::En, local), "2026-12-29 19:35");
    assert_eq!(format_date(Locale::It, None), "—");
    assert_eq!(format_date(Locale::En, None), "—");
    assert_eq!(text(Locale::It, TextKey::Folders), "Cartelle");
    assert_eq!(text(Locale::En, TextKey::Folders), "Folders");
}
