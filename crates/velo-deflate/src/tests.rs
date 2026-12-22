use super::*;

const TEXT: &[u8] = b"hello hello hello hello";

/// `TEXT` compressed (16 bytes), then four bytes that are not part of the stream.
const PACKED: [u8; 20] = [
    0x78, 0xda, 0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x57, 0xc8, 0x40, 0x27, 0x01, 0x68, 0x03, 0x08, 0xb1,
    0x00, 0x00, 0x00, 0x00,
];

const BAD_DATA: Error = Error(1);
const NO_ROOM: Error = Error(3);

/// Runs both entry points, which must agree, and checks that nothing past the result is touched.
fn unpack(input: &[u8], space_left: usize) -> Result<Vec<u8>, Error> {
    let mut decompressor = Decompressor::new().unwrap();
    let mut filled = vec![0xa5; space_left];
    let plain = decompressor.zlib(input, &mut filled);

    let mut spare = Vec::with_capacity(space_left);
    let uninit = decompressor.zlib_uninit(input, &mut spare.spare_capacity_mut()[..space_left]);
    assert_eq!(plain, uninit);

    let length = uninit?;
    // SAFETY: `Ok(len)` says that many bytes are written.
    unsafe { spare.set_len(length) };
    assert!(filled[length..].iter().all(|&byte| byte == 0xa5));
    filled.truncate(length);
    assert_eq!(filled, spare);
    Ok(spare)
}

#[test]
fn unpacks_a_stream_with_exact_or_extra_room() {
    assert_eq!(unpack(&PACKED, TEXT.len()).unwrap(), TEXT);
    assert_eq!(unpack(&PACKED[..16], 64).unwrap(), TEXT);
}

#[test]
fn refuses_damaged_cut_and_oversized_streams() {
    let flipped = |location: usize| {
        let mut raw_bytes = PACKED;
        raw_bytes[location] ^= 1;
        raw_bytes
    };
    assert_eq!(unpack(&flipped(1), 64), Err(BAD_DATA), "header");
    assert_eq!(unpack(&flipped(15), 64), Err(BAD_DATA), "checksum");
    assert_eq!(unpack(&PACKED[..15], 64), Err(BAD_DATA), "cut short");
    assert_eq!(unpack(&[], 64), Err(BAD_DATA), "empty");
    assert_eq!(unpack(&PACKED, TEXT.len() - 1), Err(NO_ROOM));
}

#[test]
fn unpacks_a_stream_of_many_blocks() {
    let raw_bytes: Vec<u8> = (0..300_000u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 27) as u8)
        .collect();
    assert_eq!(
        unpack(&stored(&raw_bytes), raw_bytes.len()).unwrap(),
        raw_bytes
    );
}

/// `data` as a zlib stream of uncompressed blocks.
fn stored(raw_bytes: &[u8]) -> Vec<u8> {
    let mut stream = vec![0x78, 0x01];
    let mut blocks = raw_bytes.chunks(usize::from(u16::MAX)).peekable();
    while let Some(block) = blocks.next() {
        let length = block.len() as u16;
        stream.push(blocks.peek().is_none().into());
        stream.extend(length.to_le_bytes());
        stream.extend((!length).to_le_bytes());
        stream.extend(block);
    }
    let (low, high) = raw_bytes.iter().fold((1u32, 0u32), |(low, high), &byte| {
        let low = (low + u32::from(byte)) % 65_521;
        (low, (high + low) % 65_521)
    });
    stream.extend((high << 16 | low).to_be_bytes());
    stream
}
