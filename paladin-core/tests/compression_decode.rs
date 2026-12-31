#[path = "support/fixture_path.rs"]
mod fixture_path;

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use paladin_core::compression::{
    compress, decompress, decompress_prefix, decompress_prefix_to, decompress_range_to,
    decompress_to, decompress_with_limit, expanded_size,
};

fn archive(method: u8, expanded: i64, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&i64::try_from(17 + payload.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&expanded.to_le_bytes());
    bytes.push(method);
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn stored_and_hand_packed_code_streams_decode_without_an_encoder() {
    // A, B, AB, ABA: the last code refers to the dictionary slot currently
    // being defined. The 8-bit variant packs four 9-bit codes across bytes.
    let seven = archive(2, 7, &[b'A', b'B', 128, 130]);
    let eight = archive(3, 7, &[255, 0, 0, 20, 8]);
    for (packed, plain) in [
        (archive(1, 3, b"A\0B"), &b"A\0B"[..]),
        (seven, &b"ABABABA"[..]),
        (eight, &[255, 0, 255, 0, 255, 0, 255][..]),
        (archive(1, 0, &[]), &[][..]),
    ] {
        assert_eq!(expanded_size(&packed).unwrap(), plain.len() as u64);
        assert_eq!(decompress(&packed).unwrap(), plain);
        let mut writer = Vec::new();
        decompress_to(&packed, &mut writer).unwrap();
        assert_eq!(writer, plain);
        for count in 0..=plain.len() + 1 {
            let mut prefix = Vec::new();
            let written = decompress_prefix_to(&packed, count as u64, &mut prefix).unwrap();
            assert_eq!(written, prefix.len() as u64);
            assert_eq!(prefix, &plain[..count.min(plain.len())]);
            assert_eq!(
                decompress_prefix(&packed, count).unwrap(),
                &plain[..count.min(plain.len())]
            );
            assert_eq!(
                decompress_with_limit(&packed, count).is_ok(),
                count >= plain.len()
            );
        }
    }
}

#[test]
fn final_matched_phrase_can_have_a_native_width_transition_padding_byte() {
    // The first 127 codes take eight bits each. ArcFinishCompression counts
    // the final matched phrase as nine bits because the next slot is 255.
    let mut payload: Vec<u8> = (0..126).collect();
    payload.extend_from_slice(&[128, 0]);
    let mut expected: Vec<u8> = (0..126).collect();
    expected.extend_from_slice(&[0, 1]);
    assert_eq!(decompress(&archive(2, 128, &payload)).unwrap(), expected);
    *payload.last_mut().unwrap() = 1;
    assert!(decompress(&archive(2, 128, &payload)).is_err());
}

#[test]
fn range_output_can_start_and_end_inside_a_compressed_phrase() {
    for (packed, plain) in [
        (archive(1, 7, b"0123456"), &b"0123456"[..]),
        (archive(2, 7, &[b'A', b'B', 128, 130]), &b"ABABABA"[..]),
        (
            archive(3, 7, &[255, 0, 0, 20, 8]),
            &[255, 0, 255, 0, 255, 0, 255][..],
        ),
        (archive(2, 0, &[]), &[][..]),
    ] {
        let size = plain.len() as u64;
        for skip in (0..=size + 1).chain([u64::MAX]) {
            for limit in (0..=size + 1).chain([u64::MAX]) {
                let mut out = Vec::new();
                let count = decompress_range_to(&packed, skip, limit, &mut out).unwrap();
                let start = usize::try_from(skip.min(size)).unwrap();
                let end = usize::try_from(skip.saturating_add(limit).min(size)).unwrap();
                assert_eq!(out, &plain[start..end]);
                assert_eq!(count, out.len() as u64);
            }
        }
    }
}

#[test]
fn invalid_headers_truncated_codes_and_wrong_lengths_return_errors() {
    let valid = archive(1, 3, b"abc");
    for len in 0..valid.len() {
        assert!(decompress(&valid[..len]).is_err());
    }
    let mut negative_packed_length = valid;
    negative_packed_length[..8].copy_from_slice(&(-1_i64).to_le_bytes());
    for invalid in [
        negative_packed_length,
        archive(0, 1, b"A"),
        archive(4, 1, b"A"),
        archive(1, -1, b"A"),
        archive(1, 3, b"A"),
        archive(2, i64::MAX, b"A"),
        archive(2, 1, &[128]),
        archive(2, 2, &[b'A', 129]),
        archive(2, 2, &[b'A', 128]),
        archive(2, 1, b"AA"),
        archive(3, 1, &[0xff]),
    ] {
        assert!(decompress(&invalid).is_err(), "{invalid:?}");
    }
    let invalid_tail = archive(2, 2, &[b'A', 254]);
    assert!(expanded_size(&archive(1, 4, b"abc")).is_err());
    assert_eq!(expanded_size(&invalid_tail).unwrap(), 2);
    assert_eq!(decompress_prefix(&invalid_tail, 1).unwrap(), b"A");
    assert!(decompress_prefix(&invalid_tail, 2).is_err());
    assert_eq!(
        decompress_range_to(&invalid_tail, 1, 0, &mut io::sink()).unwrap(),
        0
    );
    for (skip, limit) in [(1, 1), (2, 0), (u64::MAX, u64::MAX)] {
        assert!(decompress_range_to(&invalid_tail, skip, limit, &mut io::sink()).is_err());
    }
}

#[test]
fn output_failures_propagate() {
    struct Reject;
    impl Write for Reject {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("output error"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    assert!(decompress_to(&archive(2, 1, b"A"), &mut Reject).is_err());
}

#[test]
fn original_templeos_archives_match_in_both_directions() {
    let root = fixture_path::path("PALADIN_SRC_TERRY", "src-terry");
    if !fixture_path::available(&root, root.is_dir()) {
        eprintln!("TempleOS source fixtures unavailable; skipping native archive comparisons");
        return;
    }
    let archives = if fixture_path::required() {
        // Use the stock FAT32 extraction inventory so losing both members of a
        // pair cannot silently reduce the number of comparisons.
        let stock: Vec<_> = include_str!("support/stock-archive-pairs.txt")
            .lines()
            .map(|relative| root.join(relative))
            .collect();
        assert_eq!(stock.len(), 646, "2017-11-20 stock archive inventory");
        stock
    } else {
        available_pairs(root)
    };
    let mut counts = [0usize; 4];
    for path in archives {
        let plain_path = path.with_extension("");
        let compressed = fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let expected =
            fs::read(&plain_path).unwrap_or_else(|e| panic!("read {}: {e}", plain_path.display()));
        let actual = decompress(&compressed).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        assert!(
            actual == expected,
            "wrong decoded bytes for {}",
            path.display()
        );
        let repacked = compress(&expected).unwrap();
        assert!(
            repacked == compressed,
            "wrong archive for {}",
            path.display()
        );
        counts[usize::from(compressed[16])] += 1;
    }
    eprintln!(
        "Native archive comparisons: {} stored, {} seven-bit, {} eight-bit",
        counts[1], counts[2], counts[3]
    );
}

fn available_pairs(root: PathBuf) -> Vec<PathBuf> {
    let mut directories = vec![root];
    let mut archives = Vec::new();
    while let Some(dir) = directories.pop() {
        for child in fs::read_dir(dir).unwrap() {
            let child = child.unwrap();
            let path = child.path();
            if child.file_type().unwrap().is_dir() {
                directories.push(path);
            } else if path.extension().is_some_and(|extension| extension == "Z")
                && path.with_extension("").is_file()
            {
                archives.push(path);
            }
        }
    }
    archives
}
