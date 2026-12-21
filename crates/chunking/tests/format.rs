//! The chunk-list format and the FastCDC boundaries of format version 1 (ADR 0082).

use chunking::{Chunk, ChunkList, ListError, MAX_CHUNK, MIN_CHUNK, WHOLE_FILE_MAX};

/// The boundaries of [`pseudo_random`] over 32 MiB, computed from the gear table and the cut rule
/// apart from this crate's code. A change here is a change of format.
const LENGTHS: [u32; 14] = [
    532_150, 3_450_386, 604_807, 3_505_714, 5_544_227, 2_389_069, 721_798, 1_282_640, 2_381_630,
    4_748_739, 2_200_325, 3_122_617, 2_307_653, 762_677,
];

/// `length` bytes of the xorshift64 stream (13, 7, 17), each word little-endian.
fn pseudo_random(length: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut bytes = Vec::with_capacity(length + 8);
    while bytes.len() < length {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    bytes.truncate(length);
    bytes
}

fn chunk(length: u32) -> Chunk {
    Chunk {
        length,
        digest: [7; 32],
    }
}

#[test]
fn cuts_a_fixed_input_at_the_fixed_boundaries() {
    let list = ChunkList::of(pseudo_random(32 * 1024 * 1024).as_slice()).expect("a large input");

    let lengths: Vec<u32> = list.chunks().iter().map(|chunk| chunk.length).collect();
    assert_eq!(lengths, LENGTHS);
}

#[test]
fn reads_back_the_list_it_encodes() {
    let list = ChunkList::new(vec![chunk(MAX_CHUNK), chunk(1)]).expect("a valid list");
    let bytes = list.encode();

    assert_eq!(bytes.get(..10), Some(&[1, 4, 0, 0, 0, 0, 0, 128, 0, 1][..]));
    assert_eq!(ChunkList::decode(&bytes), Ok(list));
}

#[test]
fn refuses_each_broken_rule() {
    assert_eq!(
        ChunkList::new(vec![chunk(MAX_CHUNK + 1)]),
        Err(ListError::ChunkTooLarge)
    );
    assert_eq!(
        ChunkList::new(vec![chunk(MAX_CHUNK), chunk(MIN_CHUNK - 1), chunk(1)]),
        Err(ListError::ChunkTooSmall)
    );
    assert_eq!(
        ChunkList::new(vec![chunk(u32::try_from(WHOLE_FILE_MAX).expect("fits"))]),
        Err(ListError::NotLarge)
    );

    let mut bytes = ChunkList::new(vec![chunk(MAX_CHUNK), chunk(1)])
        .expect("a valid list")
        .encode();
    bytes.push(0);
    assert_eq!(ChunkList::decode(&bytes), Err(ListError::Malformed));
    bytes.pop();
    // The size is the eight bytes after the header.
    if let Some(low) = bytes.get_mut(9) {
        *low += 1;
    }
    assert_eq!(ChunkList::decode(&bytes), Err(ListError::SizeMismatch));
}
