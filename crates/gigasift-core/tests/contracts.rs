use std::io;

use gigasift_core::change::{OwnedLink, OwnedRecord};
use gigasift_core::record::Flags;
use gigasift_core::scan::{Progress, ScanError};

#[test]
fn io_errors_map_to_their_scan_variants() {
    let of = |kind| ScanError::from(io::Error::from(kind));
    assert!(matches!(
        of(io::ErrorKind::PermissionDenied),
        ScanError::AccessDenied
    ));
    assert!(matches!(of(io::ErrorKind::NotFound), ScanError::NotFound));
    match of(io::ErrorKind::UnexpectedEof) {
        ScanError::Io(error) => assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof),
        other => panic!("expected Io, got {other:?}"),
    }
}

#[test]
fn progress_counts_and_is_cancelled() {
    let progress = Progress::default();
    assert_eq!(
        (
            progress.items(),
            progress.bytes_done(),
            progress.bytes_total()
        ),
        (0, 0, 0)
    );
    assert!(!progress.is_cancelled());

    progress.add_items(2);
    progress.add_items(3);
    progress.add_bytes(10);
    progress.add_bytes(20);
    progress.set_bytes_total(100);
    progress.set_bytes_total(90);
    progress.cancel();

    assert_eq!(
        (
            progress.items(),
            progress.bytes_done(),
            progress.bytes_total()
        ),
        (5, 30, 90)
    );
    assert!(progress.is_cancelled());
}

#[test]
fn owned_record_is_lent_as_a_record_with_every_name() {
    let owned = OwnedRecord {
        file_id: 42,
        links: vec![
            OwnedLink {
                parent_id: 5,
                name: b"first".to_vec(),
            },
            OwnedLink {
                parent_id: 6,
                name: b"second".to_vec(),
            },
        ],
        logical: 100,
        allocated: 4096,
        modified: -7,
        flags: Flags::HIDDEN | Flags::COMPRESSED,
    };

    let links = owned.with_record(|record| {
        assert_eq!(record.file_id, 42);
        assert_eq!((record.logical, record.allocated), (100, 4096));
        assert_eq!(record.modified, -7);
        assert_eq!(record.flags, Flags::HIDDEN | Flags::COMPRESSED);
        record
            .links
            .iter()
            .map(|link| (link.parent_id, link.name.to_vec()))
            .collect::<Vec<_>>()
    });

    assert_eq!(links, [(5, b"first".to_vec()), (6, b"second".to_vec())]);
}
