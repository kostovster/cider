use std::fs;

use tempfile::TempDir;

use super::{COMPARE_CHUNK_BYTES, same_bytes_blocking};

#[tokio::test]
async fn the_byte_compare_handles_chunk_boundaries_and_lengths() {
    let dir = TempDir::new().expect("tempdir");
    let write_named = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        fs::write(&path, bytes).expect("write");
        path
    };
    let total_len = COMPARE_CHUNK_BYTES * 3 + 7;
    let base: Vec<u8> = (0..total_len)
        .map(|index| u8::try_from(index % 251).expect("mod 251"))
        .collect();
    let mut at_boundary = base.clone();
    at_boundary[COMPARE_CHUNK_BYTES] ^= 0xFF;
    let mut at_end = base.clone();
    *at_end.last_mut().expect("non-empty") ^= 0x01;
    let original = write_named("original", &base);
    let pairs = [
        (original.clone(), write_named("identical", &base)),
        (original.clone(), write_named("boundary", &at_boundary)),
        (original.clone(), write_named("end", &at_end)),
        (original, write_named("shorter", &base[..total_len - 1])),
        (write_named("empty_one", b""), write_named("empty_two", b"")),
    ];

    let same: Vec<bool> = pairs
        .iter()
        .map(|(left, right)| same_bytes_blocking(left, right).expect("compare"))
        .collect();

    assert_eq!(
        vec![true, false, false, false, true],
        same,
        "a byte differing at a chunk boundary or at the end, or a shorter file, is not the same",
    );
}
