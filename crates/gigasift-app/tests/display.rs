use gigasift_app::display::{display_name, printable, size, spell_name, unattributed};

#[test]
fn disk_names_are_spelled_without_invisible_controls() {
    let name = b"a\x1b\xe2\x80\xaetxt\xed\xa0\x80";

    assert_eq!(display_name(name), "a<U+001B><U+202E>txt<U+D800>");
    assert_eq!(spell_name(name), "a\x1b\u{202e}txt<U+D800>");
    assert_eq!(size(1536), "1.5 KiB");
    assert_eq!(unattributed(1000, 4096), -3096);
}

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
fn two_names_do_not_look_the_same_by_what_cannot_be_seen() {
    let unseen = [
        '\u{ad}',
        '\u{61c}',
        '\u{200b}',
        '\u{200d}',
        '\u{200e}',
        '\u{202a}',
        '\u{202b}',
        '\u{2060}',
        '\u{2066}',
        '\u{fe00}',
        '\u{feff}',
        '\u{e0061}',
    ];
    for c in unseen {
        let number = u32::from(c);
        assert_eq!(printable(&format!("a{c}b")), format!("a<U+{number:04X}>b"));
    }
    assert_eq!(printable("a b\u{3000}c"), "a b\u{3000}c");
}

#[test]
fn control_characters_in_names_are_not_printed() {
    assert_eq!(printable("a\x1b[2Jb\r\n"), "a<U+001B>[2Jb<U+000D><U+000A>");
    assert_eq!(printable("Dati é 東京"), "Dati é 東京");
    assert_eq!(
        printable("a\u{202e}txt.exe\u{2066}"),
        "a<U+202E>txt.exe<U+2066>"
    );
}

#[test]
fn what_a_copied_path_needs_is_printed_as_it_is() {
    let kept = [
        "10\u{a0}GB",
        "10\u{202f}GB",
        "\u{2764}\u{fe0f}",
        // A family and a rainbow flag: emoji held together.
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f466}",
        "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
        "\u{1f469}\u{1f3fd}\u{200d}\u{2695}\u{fe0f}",
    ];
    for name in kept {
        assert_eq!(printable(name), name);
    }
    // The joiner that no emoji needs hides between letters.
    for (name, shown) in [
        ("a\u{200d}b", "a<U+200D>b"),
        ("\u{1f468}\u{200d}b", "\u{1f468}<U+200D>b"),
        ("a\u{200d}\u{1f468}", "a<U+200D>\u{1f468}"),
        ("\u{200d}", "<U+200D>"),
        ("a\u{202e}b\u{fe0e}", "a<U+202E>b<U+FE0E>"),
    ] {
        assert_eq!(printable(name), shown);
    }
}
