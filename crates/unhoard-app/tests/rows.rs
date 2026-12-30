use unhoard_app::parent_share;

#[test]
fn shares_and_sizes_are_made_from_allocated_bytes() {
    assert_eq!(parent_share(4096, 16384), Some(2500));
    assert_eq!(parent_share(0, 0), None);
    assert_eq!(parent_share(u64::MAX, u64::MAX), Some(10000));
    assert_eq!(parent_share(1, 3), Some(3333));
    assert_eq!(parent_share(u64::MAX, 1), Some(u16::MAX));
}
