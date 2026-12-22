//! `v_perm_b32` and `v_movrels_b32` for the DXIL emitter.
//!
//! For `v_perm_b32`, each result byte is a byte of `{src0, src1}` (`src1` the low dword) picked by
//! the matching selector byte of `src2`; 8-11 repeat the sign of bytes 1 and 3 of `src1`, then of
//! `src0`; 12 is `0x00`, higher `0xFF`.
//!
//! For `v_movrels_b32`, `regs[m0]` (or `0` when `M0` names no register in `regs`) lowers as a
//! `log2(regs.len())`-deep binary select tree instead of a linear chain of compares and selects.

use super::{Attr, Bin, Lower, V, pred};

/// What one result byte of `v_perm_b32` is, for a constant selector byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Byte {
    /// Byte `j` of `src0` (`true`) or `src1` (`false`).
    Data(bool, u32),
    /// Sign of bit 15 (`false`) or bit 31 (`true`) of `src0` (`true`) or `src1` (`false`).
    Sign(bool, bool),
    Zero,
    Ones,
}

fn byte(choice: u32) -> Byte {
    match choice {
        0..=3 => Byte::Data(false, choice),
        4..=7 => Byte::Data(true, choice - 4),
        8..=11 => Byte::Sign(choice >= 10, choice % 2 == 1),
        12 => Byte::Zero,
        _ => Byte::Ones,
    }
}

impl Lower<'_> {
    /// `v_perm_b32` with selector `sel` known at translation time: result bytes coming from the
    /// same source moved by the same distance become one shift and one mask (omitted when the shift
    /// already clears every other bit), sign bytes of one source become one arithmetic shift and
    /// a mask (omitted for `0xFFFF_FFFF`), and `0xFF` bytes fold into one constant.
    pub(super) fn perm_constant(&mut self, first: V, second: V, sel: u32) -> V {
        let current = self.cur;
        // (source, left shift in bits, negative right) -> result bit mask
        let mut moves: Vec<(bool, i32, u32)> = Vec::new();
        let mut signs: Vec<(bool, bool, u32)> = Vec::new();
        let mut ones = 0u32;
        for index in 0..4u32 {
            let location = 0xFFu32 << (8 * index);
            match byte(sel >> (8 * index) & 0xFF) {
                Byte::Data(source, j) => {
                    let shift = 8 * (index as i32 - j as i32);
                    match moves
                        .iter_mut()
                        .find(|this_moves| this_moves.0 == source && this_moves.1 == shift)
                    {
                        Some(this_moves) => this_moves.2 |= location,
                        None => moves.push((source, shift, location)),
                    }
                }
                Byte::Sign(source, high) => match signs
                    .iter_mut()
                    .find(|sign| sign.0 == source && sign.1 == high)
                {
                    Some(this_signs) => this_signs.2 |= location,
                    None => signs.push((source, high, location)),
                },
                Byte::Zero => {}
                Byte::Ones => ones |= location,
            }
        }
        let mut pieces = Vec::new();
        for (source, shift, bit_mask) in moves {
            let x = if source { first } else { second };
            let (x, alive) = match shift {
                0 => (x, u32::MAX),
                this_shift if this_shift > 0 => {
                    let i32_result = self.s.m.i32(this_shift as u32);
                    (
                        self.s.m.bin(current, Bin::Shl, x, i32_result),
                        u32::MAX << this_shift,
                    )
                }
                this_shift => {
                    let i32_result = self.s.m.i32((-this_shift) as u32);
                    (
                        self.s.m.bin(current, Bin::LShr, x, i32_result),
                        u32::MAX >> -this_shift,
                    )
                }
            };
            pieces.push(if alive & !bit_mask == 0 {
                x
            } else {
                let i32_result = self.s.m.i32(bit_mask);
                self.s.m.bin(current, Bin::And, x, i32_result)
            });
        }
        for (source, high, bit_mask) in signs {
            let mut x = if source { first } else { second };
            if !high {
                let k16 = self.s.m.i32(16);
                x = self.s.m.bin(current, Bin::Shl, x, k16);
            }
            let k31 = self.s.m.i32(31);
            let x = self.s.m.bin(current, Bin::AShr, x, k31);
            pieces.push(if bit_mask == u32::MAX {
                x
            } else {
                let i32_result = self.s.m.i32(bit_mask);
                self.s.m.bin(current, Bin::And, x, i32_result)
            });
        }
        if ones != 0 || pieces.is_empty() {
            pieces.push(self.s.m.i32(ones));
        }
        let mut piece = pieces[0];
        for &item in &pieces[1..] {
            piece = self.s.m.bin(current, Bin::Or, piece, item);
        }
        piece
    }

    /// `v_perm_b32` with a selector known only at run time. Selector bytes 0-15 index the 16 bytes
    /// of four dwords: `src1`, `src0`, the sign bytes (8-11) and `0xFFFF_FF00` (12 is `0x00`,
    /// 13-15 `0xFF`); a byte above 15 counts as 15. Per result byte: the selector byte, an
    /// unsigned minimum (`UMin`), a choice of dword among the four, a shift and a mask.
    pub(super) fn perm_dynamic(&mut self, first: V, second: V, sv: V) -> V {
        let current = self.cur;
        let callback = |l: &mut Self, x: u32| l.s.m.i32(x);
        // The sign bytes: bit 15 then 31 of src1, then of src0.
        let mut none = None;
        for (index, (source, high)) in [
            (second, false),
            (second, true),
            (first, false),
            (first, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut x = source;
            if !high {
                let k16 = callback(self, 16);
                x = self.s.m.bin(current, Bin::Shl, x, k16);
            }
            let k31 = callback(self, 31);
            let x = self.s.m.bin(current, Bin::AShr, x, k31);
            let k_result = callback(self, 0xFF << (8 * index));
            let x = self.s.m.bin(current, Bin::And, x, k_result);
            none = Some(match none {
                None => x,
                Some(this_none) => self.s.m.bin(current, Bin::Or, this_none, x),
            });
        }
        let sx = none.expect("four sign bytes");
        let fixed = callback(self, 0xFFFF_FF00);
        let (ff, fifteen, seven, four, three, zero) = (
            callback(self, 0xFF),
            callback(self, 15),
            callback(self, 7),
            callback(self, 4),
            callback(self, 3),
            callback(self, 0),
        );
        let mut this_none = None;
        for index in 0..4u32 {
            let mut s = sv;
            if index > 0 {
                let location = callback(self, 8 * index);
                s = self.s.m.bin(current, Bin::LShr, s, location);
            }
            if index < 3 {
                s = self.s.m.bin(current, Bin::And, s, ff);
            }
            let i32t = self.s.t.i32;
            let operation_result = self.s.op(
                current,
                "binary.i32",
                Attr::ReadNone,
                i32t,
                40,
                &[s, fifteen],
            );
            let high = self.s.m.cmp(current, pred::IUGT, operation_result, seven);
            let odd = self.s.m.bin(current, Bin::And, operation_result, four);
            let odd = self.s.m.cmp(current, pred::NE, odd, zero);
            let low_word = self.s.m.select(current, odd, first, second);
            let high_word = self.s.m.select(current, odd, fixed, sx);
            let data_word = self.s.m.select(current, high, high_word, low_word);
            let bin_result = self.s.m.bin(current, Bin::And, operation_result, three);
            let bin_result = self.s.m.bin(current, Bin::Shl, bin_result, three);
            let x = self.s.m.bin(current, Bin::LShr, data_word, bin_result);
            let mut x = self.s.m.bin(current, Bin::And, x, ff);
            if index > 0 {
                let location = callback(self, 8 * index);
                x = self.s.m.bin(current, Bin::Shl, x, location);
            }
            this_none = Some(match this_none {
                None => x,
                Some(this_this_none) => self.s.m.bin(current, Bin::Or, this_this_none, x),
            });
        }
        this_none.expect("four bytes")
    }

    /// `regs[m0]`, or 0 when `M0` names no register of `regs` (`v_movrels_b32`): a tree of selects
    /// on `M0`'s bits, `log2(regs.len())` deep, rather than a linear compare-and-select chain.
    pub(super) fn indexed_read(&mut self, number: usize, m0: V, registers: Vec<V>) -> V {
        let zero = self.s.m.i32(0);
        if registers.is_empty() {
            return zero;
        }
        let levels = registers.len().next_power_of_two().trailing_zeros();
        let (mut level, single) = (registers, self.s.m.i32(1));
        for bit in 0..levels {
            let location = self.s.m.i32(bit);
            let shifted = self.s.m.bin(number, Bin::LShr, m0, location);
            let low = self.s.m.bin(number, Bin::And, shifted, single);
            let set = self.s.m.cmp(number, pred::NE, low, zero);
            level = level
                .chunks(2)
                .map(|pair| {
                    let high = pair.get(1).copied().unwrap_or(zero);
                    self.s.m.select(number, set, high, pair[0])
                })
                .collect();
        }
        // Past the last power of two the tree covers: no register.
        let span = self.s.m.i32(1 << levels);
        let within = self.s.m.cmp(number, pred::IULT, m0, span);
        self.s.m.select(number, within, level[0], zero)
    }
}

#[cfg(test)]
mod tests {
    use super::{Byte, byte};

    #[test]
    fn byte_classification_covers_all_selector_codes() {
        for index in 0..4u32 {
            assert_eq!(byte(index), Byte::Data(false, index));
            assert_eq!(byte(4 + index), Byte::Data(true, index));
        }
        assert_eq!(byte(8), Byte::Sign(false, false));
        assert_eq!(byte(9), Byte::Sign(false, true));
        assert_eq!(byte(10), Byte::Sign(true, false));
        assert_eq!(byte(11), Byte::Sign(true, true));
        assert_eq!(byte(12), Byte::Zero);
        for index in 13..=255u32 {
            assert_eq!(byte(index), Byte::Ones);
        }
    }

    #[cfg(windows)]
    mod gpu {
        use super::super::super::Parts;
        use super::super::super::lower;
        use crate::emit::SLOT_STRIDES;
        use crate::emit::host::GPU_TEST_LOCK;
        use std::mem;
        use std::mem::ManuallyDrop;
        use std::ptr;
        use std::slice;
        use std::thread;
        use std::time::Instant;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::*;
        use windows::core::Interface;

        use super::super::super::super::host::Host;
        use super::super::super::super::{HostShader, validator};
        use crate::dxbc::{Container, FourCC};
        use crate::native::{
            ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
            UsedResource,
        };
        use crate::{io, ir, resource, structure};

        const S_ENDPGM: u32 = 0xBF81_0000;

        const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
            0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
        }

        const fn s_load_dwordx4(target: u8, base: u8) -> [u32; 2] {
            [
                0x3D << 26 | 0x02 << 18 | (target as u32) << 6 | (base as u32 >> 1),
                125 << 25,
            ]
        }

        const fn vop1(operation: u16, vdst: u8, src0: u16) -> u32 {
            0x7E00_0000 | (vdst as u32) << 17 | (operation as u32) << 9 | (src0 as u32 & 0x1FF)
        }

        const fn vop2(operation: u8, vdst: u8, src0: u16, vsrc1: u8) -> u32 {
            (operation as u32 & 0x3F) << 25
                | (vdst as u32) << 17
                | (vsrc1 as u32) << 9
                | (src0 as u32 & 0x1FF)
        }

        const fn vop3(operation: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
            [
                0x35 << 26 | (operation as u32 & 0x3FF) << 16 | vdst as u32,
                (src0 as u32 & 0x1FF) | (src1 as u32 & 0x1FF) << 9 | (src2 as u32 & 0x1FF) << 18,
            ]
        }

        const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
            [
                0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
                0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
            ]
        }

        const fn sgpr(number: u8) -> u16 {
            number as u16
        }

        const fn vgpr(number: u8) -> u16 {
            256 + number as u16
        }

        fn lower_validated(native: NativeProgram) -> HostShader {
            let build_result =
                ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            lower_ir_validated(native, build_result)
        }

        fn lower_ir_validated(native: NativeProgram, program: ir::Program) -> HostShader {
            let current_state = structure::structure(&program).expect("structure");
            let res = resource::track(&program, &native.layout, native.stage, Some(&current_state))
                .expect("resource::track");
            let io = io::raise(&program, &native).expect("io::raise");
            let lower_result = lower(&Parts {
                native: &native,
                p: &program,
                st: &current_state,
                io: &io,
                res: &res,
                inputs: Vec::new(),
                outputs: Vec::new(),
                prims: Vec::new(),
                mesh_stride: 0,
            })
            .expect("lower");
            let mut dxil = lower_result.dxil;
            if let Ok(mut v) =
                validator::Validator::load(validator::Validator::default_path().as_deref())
            {
                v.validate(&mut dxil).expect("DXIL validation failed");
            }
            HostShader {
                stage: HwStage::Cs,
                dxil,
                user_data: lower_result.user_data,
                global_sampler_regs: false,
                static_samplers: Vec::new(),
                samplers: lower_result.samplers,
                root_cbvs: lower_result.root_cbvs,
                root_srvs: lower_result.root_srvs,
                root_uavs: lower_result.root_uavs,
                store_provenance: lower_result.store_provenance,
                root_indexed_views: res.root_indexed_views.clone(),
                half_views: lower_result.half_views,
                half_accesses: lower_result.half_accesses,
                lds_meetings: lower_result.lds_meetings,
                constant_reads: lower_result.constant_reads,
                slot_views: lower_result.slot_views,
                flat_tables: lower_result.flat_tables,
                promo_cbvs: lower_result.promo_cbvs,
                static_views: lower_result.static_views,
            }
        }

        fn build_cs(content: &[u32]) -> HostShader {
            let mut data_words = vec![s_mov_b32(5, 0x80)];
            data_words.extend_from_slice(&s_load_dwordx4(8, 4));
            for index in 0..4u8 {
                data_words.push(vop1(0x001, index + 1, sgpr(index)));
            }
            data_words.extend_from_slice(content);
            data_words.extend_from_slice(&buffer_store_dword(0, 8, 0));
            data_words.push(S_ENDPGM);
            lower_validated(NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout: vec![
                    RootParam {
                        root: RootType::Constants,
                        table_offset_dwords: 0,
                        sgprs: 4,
                        base_register: 0,
                        user_data: 0,
                        slot: 0,
                    },
                    RootParam {
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        sgprs: 1,
                        base_register: 0,
                        user_data: 4,
                        slot: 1,
                    },
                ],
                used: vec![UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                }],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [1, 1, 1],
                }),
                code: data_words
                    .iter()
                    .flat_map(|data_word| data_word.to_le_bytes())
                    .collect(),
            })
        }

        fn sfi0_flags(dxil: &[u8]) -> u64 {
            let parsed = Container::parse(dxil).expect("parse DXBC");
            let sfi0 = parsed.part(FourCC::SFI0).expect("SFI0 part");
            u64::from_le_bytes(sfi0.data.try_into().expect("SFI0 len"))
        }

        fn device(warp: bool) -> Result<Host, String> {
            let err = |error: windows::core::Error| error.message().to_string();
            // SAFETY: plain D3D12/DXGI calls with valid out pointers.
            unsafe {
                let factory: IDXGIFactory4 =
                    CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).map_err(err)?;
                let mut device: Option<ID3D12Device> = None;
                if warp {
                    let adapter: IDXGIAdapter = factory.EnumWarpAdapter().map_err(err)?;
                    D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                        .map_err(err)?;
                } else {
                    D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).map_err(err)?;
                    if let Some(created) = &device
                        && let Ok(adapter) =
                            factory.EnumAdapterByLuid::<IDXGIAdapter1>(created.GetAdapterLuid())
                        && let Ok(descriptor) = adapter.GetDesc1()
                        && (descriptor.Flags & 2 != 0
                            || (descriptor.VendorId == 0x1414 && descriptor.DeviceId == 0x8c))
                    {
                        return Err("the default device is the software adapter".to_owned());
                    }
                }
                let device = device.ok_or("no device")?;
                let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: D3D_SHADER_MODEL_6_6,
                };
                device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_SHADER_MODEL,
                        (&raw mut sm).cast(),
                        size_of_val(&sm) as u32,
                    )
                    .map_err(err)?;
                if sm.HighestShaderModel.0 < D3D_SHADER_MODEL_6_6.0 {
                    return Err(format!("SM {:#x} only", sm.HighestShaderModel.0));
                }
                Ok(Host { device })
            }
        }

        fn buffer(
            device: &ID3D12Device,
            raw_bytes: u64,
            heap: D3D12_HEAP_TYPE,
            current_state: D3D12_RESOURCE_STATES,
        ) -> ID3D12Resource {
            let props = D3D12_HEAP_PROPERTIES {
                Type: heap,
                ..Default::default()
            };
            let descriptor = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: raw_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: if heap == D3D12_HEAP_TYPE_DEFAULT {
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
                } else {
                    D3D12_RESOURCE_FLAG_NONE
                },
                ..Default::default()
            };
            let mut resource: Option<ID3D12Resource> = None;
            // SAFETY: valid descriptions and out pointer.
            unsafe {
                device.CreateCommittedResource(
                    &props,
                    D3D12_HEAP_FLAG_NONE,
                    &descriptor,
                    current_state,
                    None,
                    &mut resource,
                )
            }
            .expect("CreateCommittedResource");
            resource.expect("a buffer")
        }

        fn transition(
            resource: &ID3D12Resource,
            states: D3D12_RESOURCE_STATES,
            destination: D3D12_RESOURCE_STATES,
        ) -> D3D12_RESOURCE_BARRIER {
            D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        // SAFETY: a borrowed pointer the barrier never releases.
                        pResource: unsafe { mem::transmute_copy(resource) },
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: states,
                        StateAfter: destination,
                    }),
                },
            }
        }

        fn run_dwords(
            host: &Host,
            shader: &HostShader,
            cases: &[[u32; 4]],
            dwords_per_case: usize,
        ) -> Result<Vec<Vec<u32>>, String> {
            let (root, pipeline_state) = host.compute_pipeline(shader)?;
            let device = &host.device;
            let case_bytes = (4 * dwords_per_case) as u64;
            let out_bytes = case_bytes * cases.len() as u64;
            let target_bytes = case_bytes.max(256);
            // SAFETY: valid D3D12 calls; buffers live until the fence completes.
            unsafe {
                let queue: ID3D12CommandQueue = device
                    .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                        ..Default::default()
                    })
                    .map_err(|error| error.to_string())?;
                let allocation: ID3D12CommandAllocator = device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .map_err(|error| error.to_string())?;
                let list: ID3D12GraphicsCommandList = device
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocation, None)
                    .map_err(|error| error.to_string())?;
                let target = buffer(
                    device,
                    target_bytes,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
                let back = buffer(
                    device,
                    out_bytes.max(256),
                    D3D12_HEAP_TYPE_READBACK,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                );
                let zeros = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_DEFAULT,
                    D3D12_RESOURCE_STATE_COMMON,
                );
                let heap: ID3D12DescriptorHeap = device
                    .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                        Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        NumDescriptors: 16,
                        Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                        NodeMask: 0,
                    })
                    .map_err(|error| error.to_string())?;
                let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: (target_bytes / 4) as u32,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                device.CreateUnorderedAccessView(
                    &target,
                    None,
                    Some(&uav),
                    heap.GetCPUDescriptorHandleForHeapStart(),
                );
                let tables = buffer(
                    device,
                    256,
                    D3D12_HEAP_TYPE_UPLOAD,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                );
                let mut null_mut_result = ptr::null_mut();
                tables
                    .Map(0, None, Some(&mut null_mut_result))
                    .map_err(|error| error.to_string())?;
                ptr::write_bytes(null_mut_result.cast::<u8>(), 0, 256);
                tables.Unmap(0, None);
                list.SetDescriptorHeaps(&[Some(heap.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetPipelineState(&pipeline_state);
                let mut views: Vec<(u8, u8)> = shader
                    .root_cbvs
                    .iter()
                    .map(|&root_cbv| (root_cbv, 0))
                    .chain(shader.root_srvs.iter().map(|&root_srv| (root_srv, 1)))
                    .chain(shader.root_uavs.iter().map(|&root_uav| (root_uav, 2)))
                    .collect();
                views.sort_unstable();
                views.dedup();
                let zero_va = zeros.GetGPUVirtualAddress();
                for (this_index, &(slot, category)) in views.iter().enumerate() {
                    let parameter = 1 + this_index as u32;
                    match category {
                        0 => list.SetComputeRootConstantBufferView(parameter, zero_va),
                        1 if slot == SLOT_STRIDES => list.SetComputeRootShaderResourceView(
                            parameter,
                            tables.GetGPUVirtualAddress(),
                        ),
                        1 => list.SetComputeRootShaderResourceView(parameter, zero_va),
                        _ => list.SetComputeRootUnorderedAccessView(parameter, zero_va),
                    }
                }
                let dwords = shader.user_data_dwords().max(1) as usize;
                for (this_index, case) in cases.iter().enumerate() {
                    let mut ud = vec![0u32; dwords];
                    for item in &shader.user_data {
                        ud[item.index as usize] = match (item.root, item.slot) {
                            (RootType::Constants, 0) => case[item.dword as usize],
                            (RootType::Table, _) => 0,
                            another => return Err(format!("unexpected user data {another:?}")),
                        };
                    }
                    list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
                    list.Dispatch(1, 1, 1);
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                    )]);
                    list.CopyBufferRegion(
                        &back,
                        case_bytes * this_index as u64,
                        &target,
                        0,
                        case_bytes,
                    );
                    list.ResourceBarrier(&[transition(
                        &target,
                        D3D12_RESOURCE_STATE_COPY_SOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    )]);
                }
                list.Close().map_err(|error| error.to_string())?;
                queue.ExecuteCommandLists(&[Some(list.cast().map_err(|error| error.to_string())?)]);
                let fence: ID3D12Fence = device
                    .CreateFence(0, D3D12_FENCE_FLAG_NONE)
                    .map_err(|error| error.to_string())?;
                queue.Signal(&fence, 1).map_err(|error| error.to_string())?;
                let begin = Instant::now();
                while fence.GetCompletedValue() < 1 {
                    if let Err(error) = device.GetDeviceRemovedReason() {
                        return Err(format!("device removed: {error}"));
                    }
                    if begin.elapsed().as_secs() > 60 {
                        return Err("the dispatches did not complete".to_owned());
                    }
                    thread::yield_now();
                }
                let mut out_pointer = ptr::null_mut();
                back.Map(0, None, Some(&mut out_pointer))
                    .map_err(|error| error.to_string())?;
                let flat =
                    slice::from_raw_parts(out_pointer.cast::<u32>(), cases.len() * dwords_per_case);
                let output = flat
                    .chunks(dwords_per_case)
                    .map(|chunk| chunk.to_vec())
                    .collect();
                back.Unmap(0, None);
                Ok(output)
            }
        }

        fn run_cases(
            shader: &HostShader,
            cases: &[[u32; 4]],
            dwords_per_case: usize,
            mut check: impl FnMut(&str, usize, &[u32]),
        ) {
            let _one = GPU_TEST_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let mut ran = 0;
            for (label, warp) in [("hardware", false), ("warp", true)] {
                let host = match device(warp) {
                    Ok(host) => host,
                    Err(error) => {
                        eprintln!("no SM 6.6 {label} device ({error}); skipped");
                        continue;
                    }
                };
                let actual = run_dwords(&host, shader, cases, dwords_per_case)
                    .unwrap_or_else(|error| panic!("{label}: {error}"));
                for (index, value) in actual.iter().enumerate() {
                    check(label, index, value);
                }
                ran += 1;
            }
            assert!(ran > 0, "no SM 6.6 device");
        }

        #[test]
        fn perm_b32_constant_and_dynamic_selectors_match_rdna2() {
            fn perm_model(number: u32, this_number: u32, sel: u32) -> u32 {
                let mut output = 0;
                for index in 0..4 {
                    let s = sel >> (8 * index) & 0xFF;
                    let byte = match s {
                        0..=3 => this_number >> (8 * s) & 0xFF,
                        4..=7 => number >> (8 * (s - 4)) & 0xFF,
                        8..=11 => {
                            let source = if s < 10 { this_number } else { number };
                            let bit = if s.is_multiple_of(2) { 15 } else { 31 };
                            if source >> bit & 1 != 0 { 0xFF } else { 0 }
                        }
                        12 => 0,
                        _ => 0xFF,
                    };
                    output |= byte << (8 * index);
                }
                output
            }

            let dyn_shader = build_cs(&vop3(0x344, 0, vgpr(1), vgpr(2), vgpr(3)));
            assert_eq!(
                sfi0_flags(&dyn_shader.dxil) & 0x8000,
                0,
                "dynamic v_perm_b32 must not require INT64"
            );

            let first = 0x81_42_F3_04u32;
            let second = 0x11_99_22_FFu32;
            let sels = [
                0x0405_0607u32,
                0x0504_0100,
                0x0302_0100,
                0x0A0A_0504,
                0x0A0A_0A0A,
                0x0B09_080C,
                0x0C0C_0C0C,
                0x0C0D_0E0F,
                0x80FF_0C03,
            ];
            let inputs: Vec<[u32; 4]> = sels
                .iter()
                .map(|&this_sel| [first, second, this_sel, 0])
                .collect();
            run_cases(&dyn_shader, &inputs, 1, |backend, i, actual| {
                assert_eq!(
                    actual[0],
                    perm_model(first, second, sels[i]),
                    "{backend} dyn {:#010x}",
                    sels[i]
                );
            });

            for &sel in &sels {
                let mut lit_words = vop3(0x344, 0, vgpr(1), vgpr(2), 0xFF).to_vec();
                lit_words.push(sel);
                let lit_shader = build_cs(&lit_words);
                assert_eq!(
                    sfi0_flags(&lit_shader.dxil) & 0x8000,
                    0,
                    "constant v_perm_b32 must not require INT64"
                );
                run_cases(
                    &lit_shader,
                    &[[first, second, 0, 0]],
                    1,
                    |backend, _, actual| {
                        assert_eq!(
                            actual[0],
                            perm_model(first, second, sel),
                            "{backend} lit {sel:#010x}"
                        );
                    },
                );

                // Constant selector moved into an SGPR so `s.m.int_k(sv)` triggers `perm_constant`.
                let mut sgpr_words = vec![0xBE8C_03FF, sel]; // s_mov_b32 s12, sel
                sgpr_words.extend_from_slice(&vop3(0x344, 0, vgpr(1), vgpr(2), sgpr(12)));
                let sgpr_shader = build_cs(&sgpr_words);
                assert_eq!(sfi0_flags(&sgpr_shader.dxil) & 0x8000, 0);
                run_cases(
                    &sgpr_shader,
                    &[[first, second, 0, 0]],
                    1,
                    |backend, _, actual| {
                        assert_eq!(
                            actual[0],
                            perm_model(first, second, sel),
                            "{backend} sgpr {sel:#010x}"
                        );
                    },
                );
            }
        }

        #[test]
        fn indexed_read_handles_non_power_of_two_ranges_and_oob() {
            for vgprs in [10u32, 20, 130] {
                let latest = vgprs - 1;
                let mut data_words = vec![s_mov_b32(5, 0x80)];
                data_words.extend_from_slice(&s_load_dwordx4(8, 4));
                for index in 1..latest {
                    if index <= 64 {
                        data_words.push(vop2(0x25, index as u8, 128 + index as u16, 0));
                    } else {
                        data_words.extend([vop2(0x25, index as u8, 255, 0), index]);
                    }
                }
                data_words.extend([
                    vop1(0x01, latest as u8, 255),
                    7777,
                    0xBE80_0300 | (124u32 << 16) | 1, // s_mov_b32 m0, s1
                    vop1(0x43, latest as u8, vgpr(1)),
                    vop2(0x1A, 1, 130, 0),
                    0xE070_1000,
                    0x8002_0000 | latest << 8 | 1,
                    S_ENDPGM,
                ]);
                let shader = lower_validated(NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
                    vgprs: vgprs as u16,
                    layout: vec![
                        RootParam {
                            root: RootType::Constants,
                            table_offset_dwords: 0,
                            sgprs: 4,
                            base_register: 0,
                            user_data: 0,
                            slot: 0,
                        },
                        RootParam {
                            root: RootType::Table,
                            table_offset_dwords: 0,
                            sgprs: 1,
                            base_register: 0,
                            user_data: 4,
                            slot: 0,
                        },
                    ],
                    used: vec![UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 0,
                    }],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1,
                        threads: [64, 1, 1],
                    }),
                    code: data_words
                        .iter()
                        .flat_map(|data_word| data_word.to_le_bytes())
                        .collect(),
                });
                let pow2 = (vgprs - 1).next_power_of_two();
                let m0_values = [0u32, 1, vgprs - 3, vgprs - 2, vgprs - 1, pow2, u32::MAX];
                let cases: Vec<[u32; 4]> = m0_values
                    .iter()
                    .map(|&m0_value| [0, m0_value, 0, 0])
                    .collect();
                run_cases(&shader, &cases, 64, |backend, i, actual| {
                    let m0_value = m0_values[i];
                    let expected: Vec<u32> = (0..64)
                        .map(|index| match m0_value {
                            this_m0_value if this_m0_value < vgprs - 2 => index + 1 + this_m0_value,
                            this_m0_value if this_m0_value == vgprs - 2 => 7777,
                            _ => 0,
                        })
                        .collect();
                    assert_eq!(
                        actual,
                        expected.as_slice(),
                        "{backend} {vgprs} vgprs, m0={m0_value:#x}"
                    );
                });
            }
        }

        #[test]
        fn indexed_read_empty_range_for_unavailable_base_vgpr_returns_zero() {
            let cs_program = |source_vgpr: u8, vgprs: u16| {
                let mut data_words = vec![s_mov_b32(5, 0x80)];
                data_words.extend_from_slice(&s_load_dwordx4(8, 4));
                data_words.extend([
                    vop1(0x01, 2, 255),
                    7777,
                    0xBE80_0300 | (124u32 << 16) | 1, // s_mov_b32 m0, s1
                    vop1(0x43, 3, vgpr(source_vgpr)), // v_movrels_b32 v3, v[src_vgpr]
                    vop2(0x1A, 1, 130, 0),
                    0xE070_1000,
                    0x8002_0000 | (3 << 8) | 1,
                    S_ENDPGM,
                ]);
                NativeProgram {
                    stage: HwStage::Cs,
                    wave64: false,
                    vgprs,
                    layout: vec![
                        RootParam {
                            root: RootType::Constants,
                            table_offset_dwords: 0,
                            sgprs: 4,
                            base_register: 0,
                            user_data: 0,
                            slot: 0,
                        },
                        RootParam {
                            root: RootType::Table,
                            table_offset_dwords: 0,
                            sgprs: 1,
                            base_register: 0,
                            user_data: 4,
                            slot: 0,
                        },
                    ],
                    used: vec![UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 0,
                    }],
                    io: StageIo::Cs(ComputeIo {
                        rsrc2: 5 << 1,
                        threads: [64, 1, 1],
                    }),
                    code: data_words
                        .iter()
                        .flat_map(|data_word| data_word.to_le_bytes())
                        .collect(),
                }
            };

            // Out-of-range starting VGPR is rejected by IR build before lowering.
            let oob = cs_program(4, 4);
            let err = ir::build(&oob.code, oob.wave64, oob.vgprs)
                .expect_err("v_movrels_b32 base >= vgprs must fail ir::build");
            assert!(
                matches!(err, crate::ShaderError::Isa { .. }),
                "unexpected error for out-of-range base VGPR: {err:?}"
            );

            // Simulate an unavailable starting VGPR in IR (`inst.read(Reg::V(2)) == None`)
            // so `lower` passes an empty source list to `indexed_read` and falls back to 0.
            let native = cs_program(2, 4);
            let mut build_result =
                ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
            for block in &mut build_result.blocks {
                for instruction in &mut block.insts {
                    if instruction.name() == "v_movrels_b32" {
                        instruction
                            .reads
                            .retain(|(reg, _)| !matches!(reg, ir::Reg::V(_)));
                        assert!(instruction.read(ir::Reg::V(2)).is_none());
                    }
                }
            }
            let shader = lower_ir_validated(native, build_result);
            let m0_values = [0u32, 1, 2, 3, 4, u32::MAX];
            let cases: Vec<[u32; 4]> = m0_values
                .iter()
                .map(|&m0_value| [0, m0_value, 0, 0])
                .collect();
            let expected = [0u32; 64];
            run_cases(&shader, &cases, 64, |backend, i, actual| {
                assert_eq!(
                    actual, &expected,
                    "{backend} empty indexed_read range, m0={:#x}",
                    m0_values[i]
                );
            });
        }
    }
}
