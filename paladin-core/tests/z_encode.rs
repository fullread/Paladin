use paladin_core::compression::{compress, decompress};

#[test]
fn encodes_native_codes_and_all_three_archive_types() {
    // AB, BA, and ABA acquire codes 128, 129, and 130. With binary
    // literals, these codes instead begin at 256 and are packed in 9 bits.
    for (input, mode, payload) in [
        (b"ABABABA".as_slice(), 2, &[65, 66, 128, 130][..]),
        (&[255, 0, 255, 0, 255, 0, 255], 3, &[255, 0, 0, 20, 8]),
        (&[], 1, &[]),
        (&[255], 1, &[255]),
        (b"x", 2, b"x"),
    ] {
        let archive = compress(input).unwrap();
        assert_eq!(archive[16], mode);
        assert_eq!(&archive[17..], payload);
        assert_eq!(
            i64::from_le_bytes(archive[..8].try_into().unwrap()),
            i64::try_from(archive.len()).unwrap()
        );
        assert_eq!(
            i64::from_le_bytes(archive[8..16].try_into().unwrap()),
            i64::try_from(input.len()).unwrap()
        );
    }
}

#[test]
fn longest_single_byte_phrases_round_trip_after_the_dictionary_fills() {
    // Unary data builds a single chain of progressively longer phrases.
    // Beyond eight million bytes, that chain exhausts the 12-bit dictionary.
    for byte in [b'A', 0xff] {
        let input = vec![byte; 9_000_000];
        let archive = compress(&input).unwrap();
        assert_ne!(archive[16], 1);
        assert!(decompress(&archive).unwrap() == input);
    }
}

#[test]
fn final_native_code_width_transition_can_exceed_the_stored_size_by_one() {
    // All 128 inputs are literals. The first 127 occupy eight bits each.
    // ArcFinishCompression has eight bits left and accepts the last code,
    // then advances by nine bits and rounds the result up to a byte.
    let input: Vec<u8> = (0..128).collect();
    let archive = compress(&input).unwrap();
    assert_eq!(archive[16], 2);
    assert_eq!(&archive[17..145], input);
    assert_eq!(&archive[145..], [0]);
    assert_eq!(decompress(&archive).unwrap(), input);
}
