use super::*;
use crate::descriptor;
use crate::descriptor::Heap;
use crate::descriptor::host;
use crate::indirect::PART;
use crate::resource;
use std::sync::OnceLock;

const RESOLVE: &str = "9a33a94e28209a2f";
const RECORD_DISTANCE: u64 = 64;

type Extent = (u64, u32);

pub(super) struct Records {
    pub address: u64,
    pub bytes: u64,
    pub buffer_start: u64,
}

pub(super) struct FullRecord {
    pub address: u64,
    pub needs_split: bool,
}

fn needs_split((width, height): Extent) -> bool {
    let tiles = width
        .div_ceil(16)
        .saturating_mul(u64::from(height.div_ceil(16)));
    tiles > u64::from(PART / 4)
}

type Layout = (Extent, Extent, bool);

fn first_layout(visited: &[OnceLock<Layout>], layout: Layout) -> bool {
    for slot in visited {
        let mut first = false;
        let stored = slot.get_or_init(|| {
            first = true;
            layout
        });
        if *stored == layout {
            return first;
        }
    }
    false
}

fn full_record(
    records: &Records,
    (begin, raw_bytes): (u64, u64),
    traced: Extent,
    stored: Extent,
) -> Option<u64> {
    if traced != stored || traced.0 == 0 || traced.1 == 0 || records.bytes < 12 {
        return None;
    }
    let displacement = records.address.checked_sub(begin)?;
    if !displacement.is_multiple_of(4) || displacement.checked_add(records.bytes)? > raw_bytes {
        return None;
    }
    let location = records.address.checked_sub(RECORD_DISTANCE)?;
    (location >= begin && location >= records.buffer_start).then_some(location)
}

fn view_handle(heap: &Heap, table: u64, offset_dwords: u32) -> Option<u64> {
    let raw_handle = table.checked_add(u64::from(offset_dwords) * 4)?;
    (heap.handle(heap.index(raw_handle)?)? == raw_handle).then_some(raw_handle)
}

fn split_redirect(
    record: Option<&FullRecord>,
    group_base: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    record
        .filter(|this_record| this_record.needs_split)
        .and(group_base)
}

impl State {
    pub(super) fn water_arguments(
        &self,
        pipeline: &HostPipeline,
        records: &Records,
        span: (u64, u64),
    ) -> Option<FullRecord> {
        let stage = pipeline.stages.first()?;
        if !stage.shader.hash.eq_ignore_ascii_case(RESOLVE) {
            return None;
        }
        let &Root::Table(table) = self.roots_ref(true).get(1)? else {
            return None;
        };
        let heap = self.heap_of(table)?;
        if heap.samplers() {
            return None;
        }
        let own_memory = heap.owns_memory();
        let extent = |displacement: u32, category| -> Option<Extent> {
            if !stage.translated().used.iter().any(|this_used| {
                this_used.root == RootType::Table
                    && this_used.slot == 1
                    && this_used.kind == category
                    && this_used.table_offset_dwords == displacement
            }) {
                return None;
            }
            let raw_handle = view_handle(heap, table, displacement)?;
            let resource_view = descriptor::view_safe(raw_handle, own_memory)?;
            let resource_view = host::placed_texture(&resource_view).unwrap_or(resource_view);
            let (resource, mip_level) = match (category, resource_view) {
                (ResourceType::Srv, View::Shader(r, None))
                | (ResourceType::Uav, View::Unordered(r, _, None)) => (r, 0),
                (ResourceType::Srv, View::Shader(r, Some(d)))
                    if d[1] == D3D12_SRV_DIMENSION_TEXTURE2D.0 as u32 =>
                {
                    (r, d[4])
                }
                (ResourceType::Uav, View::Unordered(r, _, Some(d)))
                    if d[1] == D3D12_UAV_DIMENSION_TEXTURE2D.0 as u32 =>
                {
                    (r, d[2])
                }
                _ => return None,
            };
            let duplicate = resource::host_copy(resource as This)?;
            let desc = unsafe { duplicate.texture.GetDesc() };
            if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
                || mip_level >= u32::from(desc.MipLevels)
            {
                return None;
            }
            Some((
                desc.Width.checked_shr(mip_level)?.max(1),
                desc.Height.checked_shr(mip_level)?.max(1),
            ))
        };
        let traced = extent(104, ResourceType::Srv)?;
        let written = extent(128, ResourceType::Uav)?;
        let record = full_record(records, span, traced, written);
        static SEEN: [OnceLock<Layout>; 16] = [const { OnceLock::new() }; 16];
        if first_layout(&SEEN, (traced, written, record.is_some())) {
            let ray_ids = extent(48, ResourceType::Srv);
            let packed_output = extent(144, ResourceType::Uav);
            tracing::info!(
                ?traced,
                ?written,
                full_record = record.is_some(),
                split_grid = record.is_some() && needs_split(written),
                ?ray_ids,
                ?packed_output,
                "water reflections: temporal resolve"
            );
        }
        record.map(|address| FullRecord {
            address,
            needs_split: needs_split(written),
        })
    }

    pub(super) fn water_split(
        record: Option<&FullRecord>,
        pipeline: &HostPipeline,
    ) -> Option<(u32, u32)> {
        split_redirect(record, pipeline.group_base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_resolve_preserves_tile_quarters_across_the_group_limit() {
        let piece = crate::indirect::PART;
        assert!(!needs_split((127 * 16, 129 * 16)));
        assert!(needs_split((2048, 2048)));
        assert!(!needs_split((1920, 1080)));
        assert!(needs_split((3840, 2160)));
        for tiles in [16_383, 16_384, 240 * 135, 240 * 136] {
            let groups = tiles * 4;
            assert!(groups <= crate::indirect::SPLIT * piece);
            let mut visited = vec![0u8; tiles as usize];
            for index in (0..groups).step_by(piece as usize) {
                for local in 0..piece.min(groups - index) {
                    let group = local + index;
                    let bit_mask = &mut visited[(group >> 2) as usize];
                    let quarter = 1 << (group & 3);
                    assert_eq!(*bit_mask & quarter, 0);
                    *bit_mask |= quarter;
                }
            }
            assert!(visited.iter().all(|&bit_mask| bit_mask == 0xf));
        }
    }

    #[test]
    fn water_views_require_complete_slots_in_the_bound_heap() {
        let heap = crate::descriptor::test_view_heap();
        let table = heap.end() - 32 - 144 * 4;
        for displacement in [48, 104, 128, 144] {
            assert_eq!(
                view_handle(&heap, table, displacement),
                Some(table + u64::from(displacement) * 4)
            );
        }
        assert!(heap.index(heap.end() - 4).is_some());
        assert_eq!(view_handle(&heap, table + 28, 144), None);
        assert_eq!(view_handle(&heap, table + 32, 144), None);
        assert_eq!(view_handle(&heap, u64::MAX - 3, 104), None);
    }

    #[test]
    fn water_reports_distinct_layouts_and_record_changes_with_a_limit() {
        let visited = [const { std::sync::OnceLock::new() }; 3];
        let full = (1280, 720);
        let half = (640, 360);
        assert!(first_layout(&visited, (half, full, false)));
        assert!(!first_layout(&visited, (half, full, false)));
        assert!(first_layout(&visited, (full, full, false)));
        assert!(first_layout(&visited, (full, full, true)));
        assert!(!first_layout(&visited, (half, full, false)));
        assert!(!first_layout(&visited, ((960, 540), (1920, 1080), false)));
    }

    #[test]
    fn water_record_requires_equal_nonzero_extents_and_both_records_in_one_buffer() {
        let full = (1920, 1080);
        let arguments = |address, raw_bytes, buffer_start| Records {
            address,
            bytes: raw_bytes,
            buffer_start,
        };
        let record = |displacement: u64, traced| {
            full_record(
                &arguments(4096 + displacement, 12, 4096),
                (4096, 96),
                traced,
                full,
            )
        };
        assert_eq!(record(64, full), Some(4096));
        assert_eq!(record(84, full), Some(4116));
        for displacement in [0, 60, 65, 88] {
            assert_eq!(record(displacement, full), None);
        }
        for traced in [(960, 540), (960, 1080), (1920, 540)] {
            assert_eq!(record(64, traced), None);
        }
        assert_eq!(
            full_record(&arguments(4160, 12, 4160), (4096, 96), full, full),
            None
        );
        assert_eq!(
            full_record(&arguments(64, 12, 0), (0, 96), (0, 0), (0, 0)),
            None
        );
        assert_eq!(
            full_record(&arguments(32, 12, 0), (0, 96), full, full),
            None
        );
        assert_eq!(full_record(&arguments(64, 8, 0), (0, 96), full, full), None);
        assert_eq!(
            full_record(&arguments(u64::MAX - 3, 12, 0), (0, u64::MAX), full, full),
            None
        );
    }

    #[test]
    fn water_redirect_splits_only_a_grid_past_the_group_limit_with_a_group_base() {
        let small = FullRecord {
            address: 0,
            needs_split: false,
        };
        let large = FullRecord {
            address: 0,
            needs_split: true,
        };
        assert_eq!(split_redirect(None, Some((2, 0))), None);
        assert_eq!(split_redirect(Some(&small), Some((2, 0))), None);
        assert_eq!(split_redirect(Some(&large), Some((2, 0))), Some((2, 0)));
        assert_eq!(split_redirect(Some(&large), None), None);
    }
}
