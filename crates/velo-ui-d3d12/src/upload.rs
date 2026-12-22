use std::ops::Range;

use velo_ui::primitives::FramePacket;

use crate::ring::{CLIP_BYTES, SLOT_BYTES, SLOTS, TOTAL_BYTES, UploadRing};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UploadError {
    Empty,
    BadSlot(usize),
    RingSize {
        expected: usize,
        got: usize,
    },
    QuadBytes {
        max: usize,
        got: usize,
    },
    ClipBytes {
        max: usize,
        got: usize,
    },
    SourceSize {
        expected: usize,
        got: usize,
    },
    PitchTooSmall {
        pitch: usize,
        row: usize,
    },
    OutOfBounds {
        end: usize,
        len: usize,
    },
    Overflow,
    Dimensions {
        expected: (u32, u32),
        got: (u32, u32),
    },
    StaleGeneration {
        expected: u64,
        got: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotWrite {
    pub quads: u32,
    pub clips: u32,
}

fn window(length: usize, begin: usize, size: usize) -> Result<Range<usize>, UploadError> {
    let finish = begin.checked_add(size).ok_or(UploadError::Overflow)?;
    if finish > length {
        return Err(UploadError::OutOfBounds {
            end: finish,
            len: length,
        });
    }
    Ok(begin..finish)
}

pub fn write_slot(
    ring_bytes: &mut [u8],
    slot: usize,
    packet: &FramePacket,
) -> Result<SlotWrite, UploadError> {
    if ring_bytes.len() != TOTAL_BYTES {
        return Err(UploadError::RingSize {
            expected: TOTAL_BYTES,
            got: ring_bytes.len(),
        });
    }
    if slot >= SLOTS {
        return Err(UploadError::BadSlot(slot));
    }
    let quads = packet.quad_bytes();
    let clips = packet.clip_bytes();
    if quads.len() > SLOT_BYTES {
        return Err(UploadError::QuadBytes {
            max: SLOT_BYTES,
            got: quads.len(),
        });
    }
    if clips.is_empty() {
        return Err(UploadError::Empty);
    }
    if clips.len() > CLIP_BYTES {
        return Err(UploadError::ClipBytes {
            max: CLIP_BYTES,
            got: clips.len(),
        });
    }
    let length = ring_bytes.len();
    let window_result = window(length, UploadRing::quad_offset(slot), quads.len())?;
    let result = window(length, UploadRing::clip_offset(slot), clips.len())?;
    ring_bytes[window_result].copy_from_slice(quads);
    ring_bytes[result].copy_from_slice(clips);
    Ok(SlotWrite {
        quads: packet.quads().len() as u32,
        clips: packet.clips().len() as u32,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Footprint {
    pub offset: u64,
    pub row_pitch: u32,
    pub width: u32,
    pub height: u32,
    pub bytes_per_pixel: u32,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rows {
    offset: usize,
    pitch: usize,
    row: usize,
    count: usize,
}

impl Footprint {
    fn rows(&self, mapped_length: usize) -> Result<Rows, UploadError> {
        let table_row = (self.width as usize)
            .checked_mul(self.bytes_per_pixel as usize)
            .ok_or(UploadError::Overflow)?;
        let pitch = self.row_pitch as usize;
        let count = self.height as usize;
        if table_row == 0 || count == 0 {
            return Err(UploadError::Empty);
        }
        if pitch < table_row {
            return Err(UploadError::PitchTooSmall {
                pitch,
                row: table_row,
            });
        }
        let displacement = usize::try_from(self.offset).map_err(|_| UploadError::Overflow)?;
        let total = usize::try_from(self.total).map_err(|_| UploadError::Overflow)?;
        let finish = pitch
            .checked_mul(count - 1)
            .and_then(|value| value.checked_add(table_row))
            .and_then(|value| value.checked_add(displacement))
            .ok_or(UploadError::Overflow)?;
        let limit = mapped_length.min(total);
        if finish > limit {
            return Err(UploadError::OutOfBounds {
                end: finish,
                len: limit,
            });
        }
        Ok(Rows {
            offset: displacement,
            pitch,
            row: table_row,
            count,
        })
    }

    pub fn packed_len(&self) -> Result<usize, UploadError> {
        (self.width as usize)
            .checked_mul(self.bytes_per_pixel as usize)
            .and_then(|value| value.checked_mul(self.height as usize))
            .ok_or(UploadError::Overflow)
    }
}

pub fn copy_rows_in(
    mapped: &mut [u8],
    footprint: &Footprint,
    source: &[u8],
) -> Result<(), UploadError> {
    let table_rows = footprint.rows(mapped.len())?;
    let expected = table_rows.row * table_rows.count;
    if source.len() != expected {
        return Err(UploadError::SourceSize {
            expected,
            got: source.len(),
        });
    }
    for (index, text_line) in source.chunks_exact(table_rows.row).enumerate() {
        let location = table_rows.offset + index * table_rows.pitch;
        mapped[location..location + table_rows.row].copy_from_slice(text_line);
    }
    Ok(())
}

pub fn copy_rows_out(
    mapped: &[u8],
    footprint: &Footprint,
    target: &mut [u8],
) -> Result<(), UploadError> {
    let table_rows = footprint.rows(mapped.len())?;
    let expected = table_rows.row * table_rows.count;
    if target.len() != expected {
        return Err(UploadError::SourceSize {
            expected,
            got: target.len(),
        });
    }
    for (index, text_line) in target.chunks_exact_mut(table_rows.row).enumerate() {
        let location = table_rows.offset + index * table_rows.pitch;
        text_line.copy_from_slice(&mapped[location..location + table_rows.row]);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizedResource {
    pub width: u32,
    pub height: u32,
    pub generation: u64,
}

impl SizedResource {
    pub fn check(&self, width: u32, height: u32, generation: u64) -> Result<(), UploadError> {
        if generation != self.generation {
            return Err(UploadError::StaleGeneration {
                expected: self.generation,
                got: generation,
            });
        }
        if (width, height) != (self.width, self.height) {
            return Err(UploadError::Dimensions {
                expected: (self.width, self.height),
                got: (width, height),
            });
        }
        Ok(())
    }

    pub fn resized(self, width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            generation: self.generation + 1,
        }
    }
}

pub fn f32_to_f16(amount: f32) -> u16 {
    let bit_pattern = amount.to_bits();
    let sign = ((bit_pattern >> 16) & 0x8000) as u16;
    let exp = ((bit_pattern >> 23) & 0xff) as i32;
    let man = bit_pattern & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    let (retained, shift) = if e <= 0 {
        if e < -10 {
            return sign;
        }
        (man | 0x80_0000, (14 - e) as u32)
    } else {
        (((e as u32) << 23) | man, 13)
    };
    let half = retained >> shift;
    let rem = retained & ((1 << shift) - 1);
    let mid = 1 << (shift - 1);
    let rounded = if rem > mid || (rem == mid && half & 1 == 1) {
        half + 1
    } else {
        half
    };
    sign | rounded as u16
}

pub fn f16_to_f32(number: u16) -> f32 {
    let sign = if number & 0x8000 != 0 { -1.0 } else { 1.0 };
    let e = ((number >> 10) & 0x1f) as i32;
    let m = (number & 0x3ff) as f32;
    match e {
        0 => sign * m * 2f32.powi(-24),
        31 if m == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + m / 1024.0) * 2f32.powi(e - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::AUX_BYTES;
    use velo_ui::primitives::{
        GlassRegion, MAX_CLIPS, MAX_GLASS, MAX_QUADS, OutputSpec, PacketError, QuadInstance,
        SLOT_MIDDLE,
    };

    const GUARD: u8 = 0xA5;

    fn packet(quads: usize, clips: usize, glass: usize) -> FramePacket {
        let mut frame_packet = FramePacket::with_capacity();
        frame_packet.reset(OutputSpec::new(1920, 1080, 1), 1);
        let mut quad_instance: QuadInstance = bytemuck::Zeroable::zeroed();
        quad_instance.color[0] = 0x1234_5678;
        frame_packet.force_quads(&vec![quad_instance; quads]);
        frame_packet.force_clips(clips);
        frame_packet.force_glass(&vec![
            GlassRegion {
                rect: [0, 0, 64, 64],
                slot: SLOT_MIDDLE,
            };
            glass
        ]);
        frame_packet
    }

    fn guarded() -> Vec<u8> {
        vec![GUARD; TOTAL_BYTES]
    }

    fn untouched_outside(
        buffer: &[u8],
        slot: usize,
        quad_length: usize,
        clip_length: usize,
    ) -> bool {
        let quad_offset_result = UploadRing::quad_offset(slot);
        let clip_offset_result = UploadRing::clip_offset(slot);
        buffer.iter().enumerate().all(|(index, &b)| {
            let inside = (quad_offset_result..quad_offset_result + quad_length).contains(&index)
                || (clip_offset_result..clip_offset_result + clip_length).contains(&index);
            inside || b == GUARD
        })
    }

    #[test]
    fn quad_bounds_are_enforced_in_every_slot_with_guards_intact() {
        let specification = OutputSpec::new(1920, 1080, 1);
        for slot in 0..SLOTS {
            for item in [16_383usize, MAX_QUADS] {
                let packet_result = packet(item, 1, 0);
                assert!(packet_result.validate(specification).is_ok());
                let mut buffer = guarded();
                let w = write_slot(&mut buffer, slot, &packet_result).unwrap();
                assert_eq!(w.quads as usize, item);
                assert!(untouched_outside(&buffer, slot, item * 64, 16));
                let quad_offset_result = UploadRing::quad_offset(slot);
                assert_eq!(
                    &buffer[quad_offset_result..quad_offset_result + item * 64],
                    packet_result.quad_bytes()
                );
            }
            for item in [MAX_QUADS + 1, 16_457] {
                let packet_result = packet(item, 1, 0);
                assert_eq!(
                    packet_result.validate(specification),
                    Err(PacketError::QuadsFull)
                );
                let mut buffer = guarded();
                assert_eq!(
                    write_slot(&mut buffer, slot, &packet_result),
                    Err(UploadError::QuadBytes {
                        max: SLOT_BYTES,
                        got: item * 64
                    })
                );
                assert!(buffer.iter().all(|&this_buffer| this_buffer == GUARD));
            }
        }
    }

    #[test]
    fn clip_bounds_are_enforced_in_every_slot_with_guards_intact() {
        let specification = OutputSpec::new(1920, 1080, 1);
        for slot in 0..SLOTS {
            for item in [63usize, MAX_CLIPS] {
                let packet_result = packet(4, item, 0);
                assert!(packet_result.validate(specification).is_ok());
                let mut buffer = guarded();
                assert_eq!(
                    write_slot(&mut buffer, slot, &packet_result).unwrap().clips as usize,
                    item
                );
                assert!(untouched_outside(&buffer, slot, 4 * 64, item * 16));
                assert!(item * 16 <= AUX_BYTES);
            }
            let packet_result = packet(4, MAX_CLIPS + 1, 0);
            assert_eq!(
                packet_result.validate(specification),
                Err(PacketError::ClipsFull)
            );
            let mut buffer = guarded();
            assert_eq!(
                write_slot(&mut buffer, slot, &packet_result),
                Err(UploadError::ClipBytes {
                    max: CLIP_BYTES,
                    got: (MAX_CLIPS + 1) * 16
                })
            );
            assert!(buffer.iter().all(|&this_buffer| this_buffer == GUARD));
        }
    }

    #[test]
    fn glass_bounds_are_enforced_before_any_slot_is_written() {
        let specification = OutputSpec::new(1920, 1080, 1);
        for item in [7usize, MAX_GLASS] {
            assert!(packet(4, 1, item).validate(specification).is_ok());
        }
        for item in [MAX_GLASS + 1, 11] {
            assert_eq!(
                packet(4, 1, item).validate(specification),
                Err(PacketError::GlassFull)
            );
        }
    }

    #[test]
    fn write_slot_rejects_a_wrong_ring_and_a_bad_slot() {
        let packet_result = packet(1, 1, 0);
        let mut small = vec![0u8; TOTAL_BYTES - 1];
        assert_eq!(
            write_slot(&mut small, 0, &packet_result),
            Err(UploadError::RingSize {
                expected: TOTAL_BYTES,
                got: TOTAL_BYTES - 1
            })
        );
        let mut buffer = guarded();
        assert_eq!(
            write_slot(&mut buffer, SLOTS, &packet_result),
            Err(UploadError::BadSlot(SLOTS))
        );
        assert_eq!(
            write_slot(&mut buffer, 0, &packet(1, 0, 0)),
            Err(UploadError::Empty)
        );
    }

    fn fp(width: u32, height: u32, pitch: u32) -> Footprint {
        Footprint {
            offset: 512,
            row_pitch: pitch,
            width,
            height,
            bytes_per_pixel: 4,
            total: 512 + pitch as u64 * height as u64,
        }
    }

    #[test]
    fn row_copies_are_checked_against_the_footprint() {
        let fp_result = fp(5, 3, 256);
        let mut mapped = vec![GUARD; fp_result.total as usize];
        let source: Vec<u8> = (0..60u8).collect();
        assert_eq!(
            copy_rows_in(&mut mapped, &fp_result, &[]),
            Err(UploadError::SourceSize {
                expected: 60,
                got: 0
            })
        );
        assert_eq!(
            copy_rows_in(&mut mapped, &fp_result, &source[..59]),
            Err(UploadError::SourceSize {
                expected: 60,
                got: 59
            })
        );
        let stale: Vec<u8> = vec![1; 4 * 4 * 3];
        assert_eq!(
            copy_rows_in(&mut mapped, &fp_result, &stale),
            Err(UploadError::SourceSize {
                expected: 60,
                got: 48
            })
        );
        assert!(mapped.iter().all(|&this_mapped| this_mapped == GUARD));
        copy_rows_in(&mut mapped, &fp_result, &source).unwrap();
        for index in 0..3 {
            let location = 512 + index * 256;
            assert_eq!(
                &mapped[location..location + 20],
                &source[index * 20..index * 20 + 20]
            );
            assert!(
                mapped[location + 20..location + 256]
                    .iter()
                    .all(|&item| item == GUARD)
            );
        }
        let mut back = vec![0u8; 60];
        copy_rows_out(&mapped, &fp_result, &mut back).unwrap();
        assert_eq!(back, source);
    }

    #[test]
    fn row_copies_reject_bad_footprints() {
        let mut mapped = vec![0u8; 4096];
        assert_eq!(
            copy_rows_in(&mut mapped, &fp(0, 3, 256), &[]),
            Err(UploadError::Empty)
        );
        assert_eq!(
            copy_rows_in(&mut mapped, &fp(100, 2, 256), &[0; 800]),
            Err(UploadError::PitchTooSmall {
                pitch: 256,
                row: 400
            })
        );
        let tall = fp(16, 32, 256);
        assert!(matches!(
            copy_rows_in(&mut mapped, &tall, &vec![0; 16 * 4 * 32]),
            Err(UploadError::OutOfBounds { .. })
        ));
        let huge = Footprint {
            offset: u64::MAX,
            ..fp(1, 1, 256)
        };
        assert!(copy_rows_in(&mut mapped, &huge, &[0; 4]).is_err());
    }

    #[test]
    fn a_resized_resource_rejects_uploads_prepared_for_the_old_generation() {
        let sized_resource = SizedResource {
            width: 1920,
            height: 1080,
            generation: 3,
        };
        assert_eq!(sized_resource.check(1920, 1080, 3), Ok(()));
        assert_eq!(
            sized_resource.check(1280, 720, 3),
            Err(UploadError::Dimensions {
                expected: (1920, 1080),
                got: (1280, 720)
            })
        );
        let resized = sized_resource.resized(1280, 720);
        assert_eq!(
            resized.check(1280, 720, 3),
            Err(UploadError::StaleGeneration {
                expected: 4,
                got: 3
            })
        );
        assert_eq!(resized.check(1280, 720, 4), Ok(()));
    }

    #[test]
    fn half_floats_round_trip_and_round_to_nearest_even() {
        for (v, bit_pattern) in [
            (0.0f32, 0x0000u16),
            (1.0, 0x3c00),
            (-2.0, 0xc000),
            (0.5, 0x3800),
            (65504.0, 0x7bff),
            (1e6, 0x7c00),
            (2f32.powi(-24), 0x0001),
            (2f32.powi(-14), 0x0400),
            (1.0 + 2f32.powi(-11), 0x3c00),
            (1.0 + 3.0 * 2f32.powi(-11), 0x3c02),
        ] {
            assert_eq!(f32_to_f16(v), bit_pattern, "{v}");
        }
        for index in (0u16..0x7c00).step_by(7) {
            assert_eq!(f32_to_f16(f16_to_f32(index)), index);
        }
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        assert_eq!(f16_to_f32(0x7c00), f32::INFINITY);
    }
}
