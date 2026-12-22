//! 32x36 block temporal luminance & chroma flash/diff detector for the 8-frame `Ctrl+F12` burst.
//!
//! Ported from `passrec.rs` (`FLASH_COLUMNS=32`, `FLASH_ROWS=36`, `JUMP=0.06`, `AGREE=0.02`,
//! `FLASH_BLOCKS=1`) and extended with chroma delta tracking + compact heatmap PNG rendering.

use crate::capture;
use std::fmt::Write;

pub(crate) const FLASH_COLUMNS: usize = 32;
pub(crate) const FLASH_ROWS: usize = 36;
pub(crate) const BLOCK_COUNT: usize = FLASH_COLUMNS * FLASH_ROWS;
pub(crate) const JUMP: f32 = 0.06;
pub(crate) const AGREE: f32 = 0.02;
pub(crate) const FLASH_BLOCKS: u32 = 1;

#[derive(Clone, Debug)]
pub(crate) struct FrameMeta {
    pub(crate) index: u32,
    pub(crate) frame_number: u64,
    pub(crate) qpc: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) from_width: u32,
    pub(crate) from_height: u32,
    pub(crate) fg_backend: String,
    pub(crate) fg_running: bool,
    pub(crate) fg_generated_each: u32,
    pub(crate) fg_inputs_valid: bool,
}

#[derive(Clone, Debug)]
struct BlockGrid {
    luma: [f32; BLOCK_COUNT],
    cb: [f32; BLOCK_COUNT],
    cr: [f32; BLOCK_COUNT],
}

impl BlockGrid {
    fn from_rgb(w: u32, number: u32, rgb: &[u8]) -> Self {
        let mut luma = [0.0f32; BLOCK_COUNT];
        let mut cb = [0.0f32; BLOCK_COUNT];
        let mut cr = [0.0f32; BLOCK_COUNT];
        let (w, h) = (w as usize, number as usize);
        if w == 0 || h == 0 || rgb.len() < w * h * 3 {
            return Self { luma, cb, cr };
        }
        let mut sum_y = [0.0f64; BLOCK_COUNT];
        let mut sum_cb = [0.0f64; BLOCK_COUNT];
        let mut sum_cr = [0.0f64; BLOCK_COUNT];
        let mut counts = [0u32; BLOCK_COUNT];
        // Stride sampling for high-res frames keeps 8-frame CPU analysis under ~4 ms.
        let step_x = (w / (FLASH_COLUMNS * 8)).max(1);
        let step_y = (h / (FLASH_ROWS * 8)).max(1);
        for index in (0..h).step_by(step_y) {
            let by = (index * FLASH_ROWS / h).min(FLASH_ROWS - 1);
            let row_off = index * w * 3;
            for this_index in (0..w).step_by(step_x) {
                let bx = (this_index * FLASH_COLUMNS / w).min(FLASH_COLUMNS - 1);
                let idx = by * FLASH_COLUMNS + bx;
                let p = row_off + this_index * 3;
                let r = f64::from(rgb[p]) / 255.0;
                let g = f64::from(rgb[p + 1]) / 255.0;
                let b = f64::from(rgb[p + 2]) / 255.0;
                // BT.709 luminance + scaled chroma components in roughly [-0.5, 0.5].
                let yy = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                let u = (b - yy) * 0.5389;
                let v = (r - yy) * 0.6350;
                sum_y[idx] += yy;
                sum_cb[idx] += u;
                sum_cr[idx] += v;
                counts[idx] += 1;
            }
        }
        for index in 0..BLOCK_COUNT {
            if counts[index] > 0 {
                let inv = 1.0 / f64::from(counts[index]);
                luma[index] = (sum_y[index] * inv) as f32;
                cb[index] = (sum_cb[index] * inv) as f32;
                cr[index] = (sum_cr[index] * inv) as f32;
            }
        }
        Self { luma, cb, cr }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FrameDiffStats {
    pub(crate) meta: FrameMeta,
    pub(crate) max_pair_jump: f32,
    pub(crate) max_pair_chroma_jump: f32,
    pub(crate) flash_blocks: u32,
    pub(crate) max_flash_jump: f32,
    pub(crate) max_chroma_flash_jump: f32,
    pub(crate) flagged: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct BurstDiffReport {
    pub(crate) fg_backend: String,
    pub(crate) fg_running: bool,
    pub(crate) fg_generated_each: u32,
    pub(crate) fg_inputs_valid_all: bool,
    pub(crate) max_block_jump: f32,
    pub(crate) max_flash_jump: f32,
    pub(crate) flagged_frames: Vec<usize>,
    pub(crate) hero_frame: usize,
    pub(crate) frames: Vec<FrameDiffStats>,
    /// Per-block peak jump across the burst (used for `frames/diff_mask.png`).
    pub(crate) block_heat: [f32; BLOCK_COUNT],
    /// Per-block whether a 1-frame flash tripped on that block.
    pub(crate) block_flashed: [bool; BLOCK_COUNT],
}

pub(crate) fn analyze_burst(frames: &[(&FrameMeta, &[u8])]) -> BurstDiffReport {
    let grids: Vec<BlockGrid> = frames
        .iter()
        .map(|(m, rgb)| BlockGrid::from_rgb(m.width, m.height, rgb))
        .collect();

    let mut statistics: Vec<FrameDiffStats> = frames
        .iter()
        .map(|(m, _)| FrameDiffStats {
            meta: (*m).clone(),
            max_pair_jump: 0.0,
            max_pair_chroma_jump: 0.0,
            flash_blocks: 0,
            max_flash_jump: 0.0,
            max_chroma_flash_jump: 0.0,
            flagged: false,
        })
        .collect();

    let mut block_heat = [0.0f32; BLOCK_COUNT];
    let mut block_flashed = [false; BLOCK_COUNT];
    let mut maximum_block_jump = 0.0f32;
    let mut maximum_flash_jump = 0.0f32;

    // Pairwise consecutive diffs (k-1 -> k).
    for index in 1..grids.len() {
        let mut pair_y = 0.0f32;
        let mut pair_c = 0.0f32;
        for this_index in 0..BLOCK_COUNT {
            let dy = (grids[index].luma[this_index] - grids[index - 1].luma[this_index]).abs();
            let dc = (grids[index].cb[this_index] - grids[index - 1].cb[this_index])
                .abs()
                .max((grids[index].cr[this_index] - grids[index - 1].cr[this_index]).abs());
            let d = dy.max(dc);
            if dy > pair_y {
                pair_y = dy;
            }
            if dc > pair_c {
                pair_c = dc;
            }
            if d > block_heat[this_index] {
                block_heat[this_index] = d;
            }
            if d > maximum_block_jump {
                maximum_block_jump = d;
            }
        }
        statistics[index].max_pair_jump = pair_y;
        statistics[index].max_pair_chroma_jump = pair_c;
    }

    // 3-frame flash detector (exact passrec.rs semantics: neighbors agree within AGREE,
    // middle frame jumps >= JUMP from both neighbors on luminance OR chroma).
    let mut flagged_frames = Vec::new();
    for index in 1..grids.len().saturating_sub(1) {
        let previous = &grids[index - 1];
        let curr = &grids[index];
        let following = &grids[index + 1];
        let mut flash_blocks = 0u32;
        let mut frame_maximum_y = 0.0f32;
        let mut frame_maximum_c = 0.0f32;
        for this_index in 0..BLOCK_COUNT {
            let luma_flash =
                if (previous.luma[this_index] - following.luma[this_index]).abs() <= AGREE {
                    let d0 = (curr.luma[this_index] - previous.luma[this_index]).abs();
                    let d1 = (curr.luma[this_index] - following.luma[this_index]).abs();
                    let jump = d0.min(d1);
                    if jump >= JUMP { jump } else { 0.0 }
                } else {
                    0.0
                };
            let cb_flash = if (previous.cb[this_index] - following.cb[this_index]).abs() <= AGREE {
                let jump = (curr.cb[this_index] - previous.cb[this_index])
                    .abs()
                    .min((curr.cb[this_index] - following.cb[this_index]).abs());
                if jump >= JUMP { jump } else { 0.0 }
            } else {
                0.0
            };
            let cr_flash = if (previous.cr[this_index] - following.cr[this_index]).abs() <= AGREE {
                let jump = (curr.cr[this_index] - previous.cr[this_index])
                    .abs()
                    .min((curr.cr[this_index] - following.cr[this_index]).abs());
                if jump >= JUMP { jump } else { 0.0 }
            } else {
                0.0
            };
            let chroma_flash = cb_flash.max(cr_flash);
            let combined = luma_flash.max(chroma_flash);
            if combined >= JUMP {
                flash_blocks += 1;
                block_flashed[this_index] = true;
                if combined > block_heat[this_index] {
                    block_heat[this_index] = combined;
                }
                if luma_flash > frame_maximum_y {
                    frame_maximum_y = luma_flash;
                }
                if chroma_flash > frame_maximum_c {
                    frame_maximum_c = chroma_flash;
                }
                if combined > maximum_flash_jump {
                    maximum_flash_jump = combined;
                }
            }
        }
        statistics[index].flash_blocks = flash_blocks;
        statistics[index].max_flash_jump = frame_maximum_y;
        statistics[index].max_chroma_flash_jump = frame_maximum_c;
        if flash_blocks >= FLASH_BLOCKS {
            statistics[index].flagged = true;
            flagged_frames.push(index);
        }
    }

    let hero_frame = if let Some(&first_flagged) = flagged_frames.first() {
        first_flagged
    } else {
        statistics
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, second)| {
                a.max_pair_jump
                    .max(a.max_pair_chroma_jump)
                    .total_cmp(&second.max_pair_jump.max(second.max_pair_chroma_jump))
            })
            .filter(|(_, s)| s.max_pair_jump.max(s.max_pair_chroma_jump) >= JUMP)
            .map_or(0, |(index, _)| index)
    };

    let fg_backend = frames
        .first()
        .map(|(m, _)| m.fg_backend.clone())
        .unwrap_or_else(|| "none".to_owned());
    let fg_running = frames.iter().any(|(m, _)| m.fg_running);
    let fg_generated_each = frames
        .iter()
        .map(|(m, _)| m.fg_generated_each)
        .max()
        .unwrap_or(0);
    let fg_inputs_valid_all = !frames.is_empty() && frames.iter().all(|(m, _)| m.fg_inputs_valid);

    BurstDiffReport {
        fg_backend,
        fg_running,
        fg_generated_each,
        fg_inputs_valid_all,
        max_block_jump: maximum_block_jump,
        max_flash_jump: maximum_flash_jump,
        flagged_frames,
        hero_frame,
        frames: statistics,
        block_heat,
        block_flashed,
    }
}

impl BurstDiffReport {
    pub(crate) fn has_flicker(&self) -> bool {
        !self.flagged_frames.is_empty()
    }

    pub(crate) fn to_json(&self) -> String {
        let mut with_capacity_result = String::with_capacity(2048);
        let _ = writeln!(with_capacity_result, "{{");
        let _ = writeln!(
            with_capacity_result,
            "  \"frame_count\": {},",
            self.frames.len()
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"grid\": [{FLASH_COLUMNS}, {FLASH_ROWS}],"
        );
        let _ = writeln!(with_capacity_result, "  \"jump_threshold\": {JUMP:.4},");
        let _ = writeln!(with_capacity_result, "  \"agree_threshold\": {AGREE:.4},");
        let _ = writeln!(
            with_capacity_result,
            "  \"fg_backend\": \"{}\",",
            json_escape(&self.fg_backend)
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"fg_running\": {},",
            self.fg_running
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"fg_generated_each\": {},",
            self.fg_generated_each
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"fg_inputs_valid_all\": {},",
            self.fg_inputs_valid_all
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"max_block_jump\": {:.5},",
            self.max_block_jump
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"max_flash_jump\": {:.5},",
            self.max_flash_jump
        );
        let _ = write!(with_capacity_result, "  \"flagged_frames\": [");
        for (this_index, flagged_frame) in self.flagged_frames.iter().enumerate() {
            if this_index > 0 {
                with_capacity_result.push_str(", ");
            }
            let _ = write!(with_capacity_result, "{flagged_frame}");
        }
        let _ = writeln!(with_capacity_result, "],");
        let _ = writeln!(
            with_capacity_result,
            "  \"hero_frame\": {},",
            self.hero_frame
        );
        let _ = writeln!(
            with_capacity_result,
            "  \"fg_interpolation_only_hint\": {},",
            self.fg_running && self.max_block_jump < AGREE
        );
        let _ = writeln!(with_capacity_result, "  \"frames\": [");
        for (this_index, frame) in self.frames.iter().enumerate() {
            let comma = if this_index + 1 < self.frames.len() {
                ","
            } else {
                ""
            };
            let _ = writeln!(
                with_capacity_result,
                "    {{\"index\": {}, \"frame_number\": {}, \"qpc\": {}, \"width\": {}, \"height\": {}, \"from_width\": {}, \"from_height\": {}, \"fg_backend\": \"{}\", \"fg_running\": {}, \"fg_generated_each\": {}, \"fg_inputs_valid\": {}, \"max_pair_jump\": {:.5}, \"max_pair_chroma_jump\": {:.5}, \"flash_blocks\": {}, \"max_flash_jump\": {:.5}, \"max_chroma_flash_jump\": {:.5}, \"flagged\": {}}}{comma}",
                frame.meta.index,
                frame.meta.frame_number,
                frame.meta.qpc,
                frame.meta.width,
                frame.meta.height,
                frame.meta.from_width,
                frame.meta.from_height,
                json_escape(&frame.meta.fg_backend),
                frame.meta.fg_running,
                frame.meta.fg_generated_each,
                frame.meta.fg_inputs_valid,
                frame.max_pair_jump,
                frame.max_pair_chroma_jump,
                frame.flash_blocks,
                frame.max_flash_jump,
                frame.max_chroma_flash_jump,
                frame.flagged,
            );
        }
        let _ = writeln!(with_capacity_result, "  ]");
        let _ = writeln!(with_capacity_result, "}}");
        with_capacity_result
    }

    /// Renders a compact 256x288 Paeth-filtered PNG heatmap of the 32x36 block diffs.
    pub(crate) fn diff_mask_png(&self) -> Vec<u8> {
        const SCALE: usize = 8;
        let w = FLASH_COLUMNS * SCALE;
        let h = FLASH_ROWS * SCALE;
        let mut rgb = vec![0u8; w * h * 3];
        for index in 0..FLASH_ROWS {
            for bx in 0..FLASH_COLUMNS {
                let idx = index * FLASH_COLUMNS + bx;
                let heat = (self.block_heat[idx] / 0.25).clamp(0.0, 1.0);
                let flashed = self.block_flashed[idx];
                let color = heat_color(heat);
                for dy in 0..SCALE {
                    for dx in 0..SCALE {
                        let px = bx * SCALE + dx;
                        let py = index * SCALE + dy;
                        let off = (py * w + px) * 3;
                        let border =
                            flashed && (dx == 0 || dy == 0 || dx == SCALE - 1 || dy == SCALE - 1);
                        let c = if border { [255, 255, 255] } else { color };
                        rgb[off..off + 3].copy_from_slice(&c);
                    }
                }
            }
        }
        capture::png_bytes(w as u32, h as u32, &rgb)
    }
}

fn heat_color(amount: f32) -> [u8; 3] {
    // Dark navy -> cyan/green -> yellow -> bright red.
    if amount < 0.25 {
        let u = amount / 0.25;
        [8, (16.0 + u * 120.0) as u8, (32.0 + u * 160.0) as u8]
    } else if amount < 0.6 {
        let u = (amount - 0.25) / 0.35;
        [
            (u * 255.0) as u8,
            (136.0 + u * 119.0) as u8,
            (192.0 * (1.0 - u)) as u8,
        ]
    } else {
        let u = (amount - 0.6) / 0.4;
        [255, (255.0 * (1.0 - u)) as u8, 0]
    }
}

pub(crate) fn json_escape(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    for character in input.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            this_character if (this_character as u32) < 0x20 => {
                let _ = write!(output, "\\u{:04x}", this_character as u32);
            }
            this_character => output.push(this_character),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(index: u32, fg_running: bool) -> FrameMeta {
        FrameMeta {
            index,
            frame_number: 100 + u64::from(index),
            qpc: 1000 + u64::from(index) * 16,
            width: 64,
            height: 72,
            from_width: 1920,
            from_height: 1080,
            fg_backend: if fg_running {
                "skodar".into()
            } else {
                "none".into()
            },
            fg_running,
            fg_generated_each: u32::from(fg_running),
            fg_inputs_valid: fg_running,
        }
    }

    fn solid_frame(w: u32, number: u32, rgb: [u8; 3]) -> Vec<u8> {
        let mut output = Vec::with_capacity((w * number * 3) as usize);
        for _ in 0..(w * number) {
            output.extend_from_slice(&rgb);
        }
        output
    }

    #[test]
    fn static_burst_stays_quiet_and_sets_fg_hint() {
        let metas: Vec<FrameMeta> = (0..8).map(|index| meta(index, true)).collect();
        let px = solid_frame(64, 72, [80, 90, 100]);
        let input: Vec<(&FrameMeta, &[u8])> = metas
            .iter()
            .map(|this_metadata| (this_metadata, px.as_slice()))
            .collect();
        let summary = analyze_burst(&input);
        assert!(!summary.has_flicker());
        assert!(summary.flagged_frames.is_empty());
        assert!(summary.max_block_jump < 1e-4);
        assert_eq!(summary.hero_frame, 0);
        let json = summary.to_json();
        assert!(json.contains("\"fg_running\": true"));
        assert!(json.contains("\"fg_interpolation_only_hint\": true"));
        let bit_mask = summary.diff_mask_png();
        assert_eq!(&bit_mask[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn synthetic_one_frame_luma_and_chroma_flicker_is_caught() {
        let metas: Vec<FrameMeta> = (0..8).map(|index| meta(index, true)).collect();
        let base = solid_frame(64, 72, [60, 60, 60]);
        // Frame 3 flashes a bright block in the top-left 16x16 region.
        let mut flash3 = base.clone();
        for index in 0..16 {
            for this_index in 0..16 {
                let off = (index * 64 + this_index) * 3;
                flash3[off..off + 3].copy_from_slice(&[240, 240, 240]);
            }
        }
        // Frame 5 flashes green chroma in bottom-right.
        let mut flash5 = base.clone();
        for index in 56..72 {
            for this_index in 48..64 {
                let off = (index * 64 + this_index) * 3;
                flash5[off..off + 3].copy_from_slice(&[10, 220, 10]);
            }
        }
        let buffers: Vec<&[u8]> = (0..8)
            .map(|index| match index {
                3 => flash3.as_slice(),
                5 => flash5.as_slice(),
                _ => base.as_slice(),
            })
            .collect();
        let input: Vec<(&FrameMeta, &[u8])> = metas.iter().zip(buffers).collect();
        let summary = analyze_burst(&input);
        assert!(summary.has_flicker());
        assert_eq!(summary.flagged_frames, vec![3, 5]);
        assert_eq!(summary.hero_frame, 3);
        assert!(summary.frames[3].flash_blocks >= 1);
        assert!(summary.frames[3].max_flash_jump > 0.5);
        assert!(summary.frames[5].flash_blocks >= 1);
        assert!(!summary.frames[2].flagged);
        assert!(!summary.frames[4].flagged);
        let json = summary.to_json();
        assert!(json.contains("\"flagged_frames\": [3, 5]"));
    }
}
