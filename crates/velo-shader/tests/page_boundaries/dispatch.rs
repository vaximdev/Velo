//! Synthetic guest accesses executed through the translated D3D12 compute pipeline.

use std::array;
use std::mem;
use std::mem::ManuallyDrop;
use std::ptr;
use std::slice;
use std::thread;
use std::time::{Duration, Instant};

use velo_shader::emit::host::Host;
use velo_shader::emit::{HostShader, MEMORY_FAULTS, SLOT_FAULTS, SLOT_MEMORY, USER_MEMORY_BASE};
use velo_shader::native::RootType;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

#[path = "page_boundary_input.rs"]
mod page_boundary_input;
use page_boundary_input::boundary_container;

const PAGE_WORDS: usize = 0x4000;
const PAGE_BYTES: u64 = 0x1_0000;
// Make the incorrect use of the first UAV past its guest page deterministic.
const VIEW_WORDS: usize = PAGE_WORDS + 16;
const OUTPUT_WORDS: usize = 16;
const OUTPUT_ADDRESS: u64 = 0x2_0000;
const UNWRITTEN: u32 = 0xCDCD_CDCD;
const STORE_BASE: u32 = 0xC000_0100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    GlobalLoad,
    GlobalStore,
    ScalarLoad,
}

/// Encode only the guest instructions needed by the fixture. The console
/// root constants are s[0:1] (address under test) and s[2:3] (load result).
pub(crate) fn boundary_shader(operation: Operation, width: u8, active: bool) -> Vec<u8> {
    const NULL: u32 = 125;
    const EXEC_LO: u32 = 126;
    let mut code = Vec::new();
    let v_mov = |target: u32, source: u32| 0x7E00_0200 | target << 17 | source;
    let s_mov = |target: u32, source: u32| 0xBE80_0300 | target << 16 | source;
    let global = |opcode: u32, address: u32, payload: u32, target: u32, displacement: u32| {
        [
            0xDC00_8000 | opcode << 18 | displacement,
            target << 24 | NULL << 16 | payload << 8 | address,
        ]
    };
    let vector_width = || match width {
        2 => 1,
        3 => 3,
        4 => 2,
        _ => unreachable!(),
    };
    if operation != Operation::ScalarLoad {
        code.extend([v_mov(0, 0), v_mov(1, 1)]);
    }
    if operation == Operation::GlobalStore || !active {
        for index in 0..u32::from(width) {
            code.extend([v_mov(4 + index, 255), STORE_BASE + index]);
        }
    }
    if !active {
        // Save EXEC and keep lanes whose dynamically supplied address low
        // word is zero. The test deliberately passes a nonzero low word.
        code.push(s_mov(4, EXEC_LO));
        code.push(0x7C00_0000 | 0xD2 << 17 | 128); // v_cmpx_eq_u32 0, v0
    }
    match operation {
        Operation::GlobalLoad => code.extend(global(0x0C + vector_width(), 0, 0, 4, 0)),
        Operation::GlobalStore => code.extend(global(0x1C + vector_width(), 0, 4, 0, 0)),
        Operation::ScalarLoad => {
            assert!(active && matches!(width, 2 | 4 | 8 | 16));
            // s_load_dwordxN s[8:...], s[0:1], 0
            code.extend([0xF400_0000 | width.ilog2() << 18 | 8 << 6, NULL << 25]);
        }
    }
    if !active {
        code.push(s_mov(EXEC_LO, 4));
    }
    if operation != Operation::GlobalStore {
        code.extend([0xBF8C_0000, v_mov(2, 2), v_mov(3, 3)]); // s_waitcnt 0
        for index in 0..u32::from(width) {
            if operation == Operation::ScalarLoad {
                code.push(v_mov(4 + index, 8 + index));
            }
            // Individual stores keep the observation independent of the
            // vector lowering under test.
            code.extend(global(0x1C, 2, 4 + index, 0, 4 * index));
        }
    }
    code.push(0xBF81_0000); // s_endpgm
    boundary_container(&code, 4 + u16::from(width), 4 << 1, [1, 1, 1])
}

#[derive(Clone, Copy, Debug)]
struct Case {
    op: Operation,
    width: u8,
    before_boundary: usize,
    boundary: u64,
    resident: bool,
    active: bool,
}

impl Case {
    fn resident_load() -> Self {
        Self {
            op: Operation::GlobalLoad,
            width: 2,
            before_boundary: 1,
            boundary: 1 << 32,
            resident: true,
            active: true,
        }
    }

    fn address(self) -> u64 {
        self.boundary - (4 * self.before_boundary) as u64
    }

    fn initial(self) -> [Vec<u32>; 4] {
        [
            (0..VIEW_WORDS as u32)
                .map(|index| 0xA000_0000 + index)
                .collect(),
            (0..VIEW_WORDS as u32)
                .map(|index| 0xB000_0000 + index)
                .collect(),
            vec![UNWRITTEN; OUTPUT_WORDS],
            vec![0; MEMORY_FAULTS as usize],
        ]
    }

    fn expected(self, mut payload: [Vec<u32>; 4]) -> [Vec<u32>; 4] {
        for this_index in 0..usize::from(self.width) {
            let index = PAGE_WORDS - self.before_boundary + this_index;
            let (page, data_word) = (index / PAGE_WORDS, index % PAGE_WORDS);
            let mapped = page == 0 || self.resident;
            if self.active && !mapped {
                let page = (self.boundary / PAGE_BYTES) as u32;
                payload[3][(page % (MEMORY_FAULTS - 1) + 1) as usize] = page;
            }
            let store = STORE_BASE + this_index as u32;
            match self.op {
                Operation::GlobalStore if self.active && mapped => payload[page][data_word] = store,
                Operation::GlobalStore => (),
                _ => {
                    payload[2][this_index] = match (self.active, mapped) {
                        (false, _) => store,
                        (true, false) => 0,
                        (true, true) => payload[page][data_word],
                    };
                }
            }
        }
        payload
    }
}

fn assert_words(case: Case, actual: &[Vec<u32>; 4], expected: &[Vec<u32>; 4]) {
    for (name, (actual, expected)) in ["load output", "page A", "page B", "fault records"]
        .into_iter()
        .zip([2, 0, 1, 3].map(|item| (&actual[item], &expected[item])))
    {
        for (index, (&a, &e)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(
                a,
                e,
                "{case:?} at {:#x}: {name} word {index} (actual {a:#010x}, expected {e:#010x})",
                case.address()
            );
        }
    }
}

struct Stand<'a> {
    host: &'a Host,
    queue: ID3D12CommandQueue,
}

impl<'a> Stand<'a> {
    fn new(host: &'a Host) -> Self {
        let descriptor = D3D12_COMMAND_QUEUE_DESC {
            Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
            ..Default::default()
        };
        // SAFETY: the queue description is initialized and lives through the call.
        let queue = unsafe { host.device.CreateCommandQueue(&descriptor) }.unwrap();
        Self { host, queue }
    }

    fn buffer(
        &self,
        data_words: usize,
        heap: D3D12_HEAP_TYPE,
        current_state: D3D12_RESOURCE_STATES,
    ) -> ID3D12Resource {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: heap,
            CreationNodeMask: 1,
            VisibleNodeMask: 1,
            ..Default::default()
        };
        let descriptor = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: (4 * data_words) as u64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if heap.Type == D3D12_HEAP_TYPE_DEFAULT {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut result = None;
        // SAFETY: descriptors are initialized and the output pointer is valid.
        unsafe {
            self.host.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &descriptor,
                current_state,
                None,
                &mut result,
            )
        }
        .unwrap();
        result.unwrap()
    }

    fn dispatch(&self, shader: &HostShader, case: Case, initial: &[Vec<u32>; 4]) -> [Vec<u32>; 4] {
        let this_device = &self.host.device;
        let (root, pipeline_state) = self.host.compute_pipeline(shader).unwrap();
        let pages = [
            case.boundary / PAGE_BYTES - 1,
            case.boundary / PAGE_BYTES,
            OUTPUT_ADDRESS / PAGE_BYTES,
        ];
        let sizes = initial.each_ref().map(Vec::len);
        let offsets = [
            0,
            sizes[0],
            sizes[0] + sizes[1],
            sizes[0] + sizes[1] + sizes[2],
        ];
        let data_words = sizes.iter().sum();
        let upload = self.buffer(
            data_words,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let readback = self.buffer(
            data_words,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let directory = self.buffer(
            (pages[1] as usize + 1) * 2,
            D3D12_HEAP_TYPE_UPLOAD,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        );
        let buffers = sizes.map(|size| {
            self.buffer(
                size,
                D3D12_HEAP_TYPE_DEFAULT,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )
        });
        let mut entries = vec![0; (pages[1] as usize + 1) * 2];
        for (this_index, page) in pages.into_iter().enumerate() {
            if this_index != 1 || case.resident {
                entries[2 * page as usize] = this_index as u32 + 1;
            }
        }
        write_buffer(&directory, entries.into_iter());
        write_buffer(&upload, initial.iter().flatten().copied());
        let mut values = vec![0; shader.user_data_dwords() as usize];
        let arguments = [
            case.address() as u32,
            (case.address() >> 32) as u32,
            OUTPUT_ADDRESS as u32,
            0,
        ];
        for payload in &shader.user_data {
            values[payload.index as usize] = match payload.root {
                RootType::Constants if payload.slot == 0 => arguments[payload.dword as usize],
                RootType::Other(USER_MEMORY_BASE) => 0,
                _ => panic!("unexpected user data {payload:?}"),
            };
        }
        assert!(shader.root_cbvs.is_empty());
        assert_eq!(shader.root_srvs, [SLOT_MEMORY]);
        assert_eq!(shader.root_uavs, [SLOT_FAULTS]);
        // SAFETY: resources, views, and pipeline all stay live through the fence.
        unsafe {
            let heap: ID3D12DescriptorHeap = this_device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: 4,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ..Default::default()
                })
                .unwrap();
            let step = this_device
                .GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
                as usize;
            let begin = heap.GetCPUDescriptorHandleForHeapStart().ptr;
            for this_index in 0..4 {
                let descriptor = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            NumElements: if this_index == 0 {
                                VIEW_WORDS
                            } else {
                                sizes[this_index - 1]
                            } as u32,
                            Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                let resource = this_index.checked_sub(1).map(|item| &buffers[item]);
                this_device.CreateUnorderedAccessView(
                    resource,
                    None,
                    Some(&descriptor),
                    D3D12_CPU_DESCRIPTOR_HANDLE {
                        ptr: begin + this_index * step,
                    },
                );
            }
            let allocator: ID3D12CommandAllocator = this_device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .unwrap();
            let list: ID3D12GraphicsCommandList = this_device
                .CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    &pipeline_state,
                )
                .unwrap();
            for (this_index, buffer) in buffers.iter().enumerate() {
                list.CopyBufferRegion(
                    buffer,
                    0,
                    &upload,
                    (4 * offsets[this_index]) as u64,
                    (4 * sizes[this_index]) as u64,
                );
                transition(
                    &list,
                    buffer,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                );
            }
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetComputeRoot32BitConstants(0, values.len() as u32, values.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, buffers[3].GetGPUVirtualAddress());
            list.SetComputeRootShaderResourceView(2, directory.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            for (this_index, buffer) in buffers.iter().enumerate() {
                transition(
                    &list,
                    buffer,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                );
                list.CopyBufferRegion(
                    &readback,
                    (4 * offsets[this_index]) as u64,
                    buffer,
                    0,
                    (4 * sizes[this_index]) as u64,
                );
            }
            list.Close().unwrap();
            let fence: ID3D12Fence = this_device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            self.queue
                .ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            self.queue.Signal(&fence, 1).unwrap();
            let limit = Instant::now() + Duration::from_secs(30);
            while fence.GetCompletedValue() == 0 {
                assert!(
                    Instant::now() < limit,
                    "D3D12 Dispatch timed out for {case:?}"
                );
                thread::sleep(Duration::from_millis(1));
            }
            this_device.GetDeviceRemovedReason().unwrap();
            let mut mapped = ptr::null_mut();
            readback
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: 4 * data_words,
                    }),
                    Some(&mut mapped),
                )
                .unwrap();
            let payload = slice::from_raw_parts(mapped.cast::<u32>(), data_words);
            let result = array::from_fn(|i| payload[offsets[i]..offsets[i] + sizes[i]].to_vec());
            readback.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
            result
        }
    }

    fn check(&self, shader: &HostShader, case: Case) -> [Vec<u32>; 4] {
        let initial = case.initial();
        let expected = case.expected(initial.clone());
        let actual = self.dispatch(shader, case, &initial);
        assert_words(case, &actual, &expected);
        actual
    }
}

fn write_buffer(resource: &ID3D12Resource, data_words: impl Iterator<Item = u32>) {
    // SAFETY: these are upload buffers, and no caller submits them before
    // initialization. The count was used when allocating both buffers.
    unsafe {
        let mut mapped = ptr::null_mut();
        resource
            .Map(
                0,
                Some(&D3D12_RANGE { Begin: 0, End: 0 }),
                Some(&mut mapped),
            )
            .unwrap();
        for (index, data_word) in data_words.enumerate() {
            mapped.cast::<u32>().add(index).write(data_word);
        }
        resource.Unmap(0, None);
    }
}

fn transition(
    list: &ID3D12GraphicsCommandList,
    buffer: &ID3D12Resource,
    earlier: D3D12_RESOURCE_STATES,
    later: D3D12_RESOURCE_STATES,
) {
    let barrier = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // The raw barrier borrows the resource; the fixture owns it.
                pResource: ManuallyDrop::new(unsafe { mem::transmute_copy(buffer) }),
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: earlier,
                StateAfter: later,
            }),
        },
        ..Default::default()
    };
    // SAFETY: the resource stays live and is in the recorded state.
    unsafe { list.ResourceBarrier(&[barrier]) };
}

pub(crate) fn resident_boundary_load(host: &Host, translate: impl FnOnce(&[u8]) -> HostShader) {
    let case = Case::resident_load();
    let shader = translate(&boundary_shader(case.op, case.width, case.active));
    let actual = Stand::new(host).check(&shader, case);
    eprintln!("D3D12 x2 at 0xFFFFFFFC: {:#010x?}", &actual[2][..2]);
}

fn adapter_name(host: &Host) -> String {
    // SAFETY: the LUID is the selected D3D12 device's own adapter ID.
    let descriptor = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
        let adapter: IDXGIAdapter1 = factory
            .EnumAdapterByLuid(host.device.GetAdapterLuid())
            .unwrap();
        adapter.GetDesc1().unwrap()
    };
    String::from_utf16_lossy(&descriptor.Description)
        .trim_end_matches('\0')
        .to_owned()
}

#[test]
#[ignore = "requires a D3D12 device with Shader Model 6.6"]
fn shader_page_boundaries_dispatch() {
    let host = Host::new().unwrap();
    eprintln!("D3D12 adapter: {}", adapter_name(&host));
    let translate = |input: &[u8]| velo_shader::emit::translate(input).unwrap();
    resident_boundary_load(&host, translate);
    let stand = Stand::new(&host);
    let mut total = 0;
    for (operation, widths) in [
        (Operation::GlobalLoad, &[2, 3, 4][..]),
        (Operation::GlobalStore, &[2, 3, 4][..]),
        (Operation::ScalarLoad, &[2, 4, 8, 16][..]),
    ] {
        for &width in widths {
            let shader = translate(&boundary_shader(operation, width, true));
            for boundary in [0x40_0000, 1 << 32] {
                for before_boundary in [1, 2, 3, 4, 5, 9, 13, 16, 32] {
                    stand.check(
                        &shader,
                        Case {
                            op: operation,
                            width,
                            before_boundary,
                            boundary,
                            resident: true,
                            active: true,
                        },
                    );
                    total += 1;
                }
            }
        }
    }
    for operation in [
        Operation::GlobalLoad,
        Operation::GlobalStore,
        Operation::ScalarLoad,
    ] {
        for active in [true, false] {
            if !active && operation == Operation::ScalarLoad {
                continue;
            }
            let shader = translate(&boundary_shader(operation, 2, active));
            let case = Case {
                op: operation,
                active,
                resident: false,
                ..Case::resident_load()
            };
            let actual = stand.check(&shader, case);
            let faults: Vec<_> = actual[3]
                .iter()
                .copied()
                .filter(|&data_word| data_word != 0)
                .collect();
            eprintln!(
                "{case:?}: A[last]={:#010x}, load output={:#010x?}, faults={faults:?}",
                actual[0][PAGE_WORDS - 1],
                &actual[2][..2]
            );
            total += 1;
            if !active {
                stand.check(
                    &shader,
                    Case {
                        resident: true,
                        ..case
                    },
                );
                total += 1;
            }
        }
    }
    for width in [3, 4] {
        let globalstore = Operation::GlobalStore;
        let shader = translate(&boundary_shader(globalstore, width, false));
        for resident in [true, false] {
            stand.check(
                &shader,
                Case {
                    op: globalstore,
                    width,
                    resident,
                    active: false,
                    ..Case::resident_load()
                },
            );
            total += 1;
        }
    }
    eprintln!(
        "Checked {} translated Dispatches against CPU data",
        total + 1
    );
}
