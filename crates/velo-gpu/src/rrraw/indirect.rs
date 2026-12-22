use crate::hostmem::Pool;
use std::cell::RefCell;
use std::ptr;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

use crate::barriers::{
    self, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT, Buffer, SYNC_COPY, SYNC_EXECUTE_INDIRECT,
};
use crate::host::{HostList, host, transition};

use super::{hit, state};

#[derive(Clone)]
pub(crate) struct Count(ID3D12Resource);

impl Count {
    // The caller waits for the submission's fence before reading the allocated word.
    pub(super) fn nonempty(&self) -> Option<bool> {
        let span = D3D12_RANGE { Begin: 0, End: 4 };
        let mut mapped = ptr::null_mut();
        unsafe {
            self.0.Map(0, Some(&span), Some(&mut mapped)).ok()?;
            let value = (!mapped.is_null()).then(|| mapped.cast::<u32>().read_unaligned() != 0);
            self.0.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            value
        }
    }
}

thread_local! {
    static CONDITION: RefCell<Option<Count>> = const { RefCell::new(None) };
}

pub(crate) fn condition() -> Option<Count> {
    CONDITION.with(|value| value.borrow().clone())
}

fn role_supported(role: Option<state::Role>, on_wine: bool) -> bool {
    use state::Role::*;
    match role {
        // vkd3d-proton predicates dispatches but can execute a predicated copy.
        Some(Prepass | Cull) => !on_wine,
        Some(Resolve | Sibling | Water | Alpha) => true,
        _ => false,
    }
}

pub(crate) fn supported(program: u64) -> bool {
    state::boot_mode() && role_supported(state::role_of(program), crate::host::on_wine())
}

pub(crate) struct Gate {
    predicate: ID3D12Resource,
    count: Count,
}

impl Gate {
    pub(crate) fn buffer(&self) -> &ID3D12Resource {
        &self.predicate
    }

    pub(crate) fn run(self, host_list: &HostList, run: impl FnOnce()) {
        // D3D12 suppresses dispatches and copies when this comparison is true.
        unsafe {
            host_list
                .list
                .SetPredication(&self.predicate, 0, D3D12_PREDICATION_OP_EQUAL_ZERO)
        };
        let prior = CONDITION.replace(Some(self.count));
        run();
        CONDITION.replace(prior);
        unsafe {
            host_list.list.SetPredication(
                None::<&ID3D12Resource>,
                0,
                D3D12_PREDICATION_OP_EQUAL_ZERO,
            )
        };
    }
}

pub(crate) fn prepare(
    host_list: &HostList,
    source: &ID3D12Resource,
    displacement: u64,
) -> Result<Gate, &'static str> {
    let host = host().ok_or("no device for the raw indirect predicate")?;
    let descriptor = unsafe { source.GetDesc() };
    if !displacement.is_multiple_of(4)
        || displacement
            .checked_add(4)
            .is_none_or(|finish| finish > descriptor.Width)
    {
        return Err("the raw indirect count range is invalid");
    }
    let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let predicate = hit::make_buffer(
        &host.device,
        8,
        D3D12_HEAP_TYPE_DEFAULT,
        D3D12_RESOURCE_FLAG_NONE,
        copy_dest,
    )?;
    let readback = hit::make_buffer(
        &host.device,
        4,
        D3D12_HEAP_TYPE_READBACK,
        D3D12_RESOURCE_FLAG_NONE,
        copy_dest,
    )?;
    static ZERO: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
    let zero = ZERO
        .get_or_init(|| {
            let (buffer, mapped) = host.upload_buffer(Pool::Bind, 4)?;
            if mapped.is_null() {
                return None;
            }
            unsafe { mapped.cast::<u32>().write_unaligned(0) };
            Some(buffer)
        })
        .as_ref()
        .ok_or("no zero word for the raw indirect predicate")?;

    barriers::flush(host_list);
    let earlier = Buffer::whole(
        [SYNC_EXECUTE_INDIRECT, SYNC_COPY],
        [ACCESS_INDIRECT_ARGUMENT, ACCESS_COPY_SOURCE],
        source,
    );
    barriers::record_buffers(host_list, &[earlier]);
    // ExecuteIndirect, SetPredication and the fence report all consume one
    // snapshot. The upper word of the eight-byte predicate is explicitly zero.
    unsafe {
        host_list
            .list
            .CopyBufferRegion(&predicate, 0, source, displacement, 4);
        host_list.list.CopyBufferRegion(&predicate, 4, zero, 0, 4);
        host_list.list.ResourceBarrier(&[transition(
            &predicate,
            copy_dest,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        host_list
            .list
            .CopyBufferRegion(&readback, 0, &predicate, 0, 4);
        host_list.list.ResourceBarrier(&[transition(
            &predicate,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
            D3D12_RESOURCE_STATE_PREDICATION,
        )]);
    }
    let later = Buffer::whole(
        [SYNC_COPY, SYNC_EXECUTE_INDIRECT],
        [ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT],
        source,
    );
    barriers::record_buffers(host_list, &[later]);
    host_list.keep(source);
    host_list.keep(&predicate);
    host_list.keep(&readback);
    host_list.mark_work();
    Ok(Gate {
        predicate,
        count: Count(readback),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rrraw_indirect_supports_cull_on_native_and_skips_on_wine() {
        let cull_role = state::role_in(state::CULL, &[]);
        assert_eq!(cull_role, Some(state::Role::Cull));
        assert!(role_supported(cull_role, false));
        assert!(!role_supported(cull_role, true));
        assert!(role_supported(Some(state::Role::Resolve), true));
        assert!(!role_supported(None, false));
    }

    #[test]
    fn rrraw_indirect_predicate_skips_zero_gpu_counts_and_reports_nonzero() {
        use super::super::energy::{
            GUIDES_READ, OutputState, WriteView,
            tests::{Fixture, bytes_u32},
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT;

        let host = host().unwrap();
        let list = host.new_list().unwrap();
        let mut on_device_result = Fixture::on_device(host.device.clone());
        let pass = on_device_result.pass(
            "RootConstants(num32BitConstants=1, b0), DescriptorTable(UAV(u0))",
            "",
            r#"
                cbuffer Location : register(b0) { uint x; };
                RWTexture2D<uint> dst : register(u0);
                [RootSignature(RS)]
                [numthreads(1, 1, 1)]
                void main() { dst[uint2(x, 0)] = 77; }
            "#,
        );
        let target = on_device_result.texture(
            [2, 1],
            DXGI_FORMAT_R32_UINT,
            4,
            &bytes_u32([11, 22]),
            GUIDES_READ,
            true,
        );
        let upload_list = std::mem::replace(&mut on_device_result.list, list.list.clone());
        let (upload, mapped) = host.upload_buffer(crate::hostmem::Pool::Bind, 8).unwrap();
        let data_words = [0u32, 2];
        unsafe {
            std::ptr::copy_nonoverlapping(
                data_words.as_ptr(),
                mapped.cast::<u32>(),
                data_words.len(),
            )
        };
        let copy_dest = D3D12_RESOURCE_STATE_COPY_DEST;
        let source = hit::make_buffer(
            &host.device,
            8,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_FLAG_NONE,
            copy_dest,
        )
        .unwrap();
        unsafe {
            list.list.CopyBufferRegion(&source, 0, &upload, 0, 8);
            list.list.ResourceBarrier(&[transition(
                &source,
                copy_dest,
                D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            )]);
        }
        let mut counts = Vec::new();
        for (pixel, displacement) in [(0, 0), (1, 4)] {
            prepare(&list, &source, displacement)
                .unwrap()
                .run(&list, || {
                    counts.push(condition().unwrap());
                    let output = WriteView::texture(&target, [2, 1], DXGI_FORMAT_R32_UINT).unwrap();
                    on_device_result.dispatch(
                        &pass,
                        &[],
                        &[output],
                        &[pixel],
                        [1, 1],
                        OutputState::Read,
                    );
                });
        }
        assert!(condition().is_none());
        let read = on_device_result.read(&target, 4, GUIDES_READ);
        on_device_result.run_lists(&[&upload_list, &on_device_result.list]);
        assert_eq!(
            counts.iter().map(Count::nonempty).collect::<Vec<_>>(),
            [Some(false), Some(true)]
        );
        assert_eq!(read.u32_words(), [11, 77]);
    }
}
