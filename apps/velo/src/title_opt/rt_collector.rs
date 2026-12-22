//! Bounded cache-line lookahead for Scarlett's serial RT scene collector.

use super::verify_image_spans;
use std::slice;
use velo_pe::ImageInfo;

const SELECT_RVA: usize = 0x0326_26dd;
const INDEX_RVA: usize = 0x0326_26fb;
const SITE: usize = 0x0326_2703;
const INDEX_LOAD: [u8; 8] = [
    0x4c, 0x8d, 0x34, 0x52, // lea r14, [rdx + rdx*2]
    0x4a, 0x8b, 0x0c, 0xf7, // mov rcx, [rdi + r14*8]
];
const LOOKAHEAD: usize = 4;
const RECORD_BYTES: usize = 24;

// Fingerprint the count initialization, segment selection and loop back edge.
// These are also protected by the retail title hash at install.
const COUNTS: [u8; 16] = [
    0x8b, 0xae, 0xac, 0, 0, 0, // mov ebp, [rsi + 0xac]
    0x44, 0x8b, 0xbe, 0x9c, 0, 0, 0, // mov r15d, [rsi + 0x9c]
    0x41, 0x01, 0xef, // add r15d, ebp
];
const SELECT: [u8; 30] = [
    0x31, 0xc0, 0x41, 0x39, 0xed, 0x89, 0xe9, 0x44, 0x89, 0xea, 0x0f, 0x92, 0xc0, 0x41, 0x0f, 0x42,
    0xca, 0xc1, 0xe0, 0x04, 0x29, 0xca, 0x48, 0x8b, 0xbc, 0x06, 0xa0, 0, 0, 0,
];
const ADVANCE: [u8; 12] = [
    0x41, 0xff, 0xc5, // inc r13d
    0x45, 0x39, 0xfd, // cmp r13d, r15d
    0x0f, 0x85, 0xd6, 0xfd, 0xff, 0xff, // jne 0x32626dd
];
const ORIGINAL: [u8; 11] = [
    0x48, 0x89, 0x8c, 0x24, 0xa0, 0, 0, 0, // mov [rsp + 0xa0], rcx
    0x48, 0x85, 0xc9, // test rcx, rcx
];

// At SITE, RDI is the current segment's array, EDX its local index,
// EBP the first segment's count and R15D the combined count. EAX is 0
// for segment two or 16 for segment one.
//
// Keep the original record lookup at INDEX_RVA, including its fault site.
// Replay the stack store first. CALL reserves eight bytes for its return,
// so the original [RSP + 0xa0] destination is [RSP + 0xa8] in this stub.
// Use the actual local index EDX for the bounds check. RCX is restored
// from the just-written stack slot before the original TEST. The hint
// dereferences no record or entity pointer.
//
// The copied stub has only internal, relative branches.
core::arch::global_asm!(
    r"
    .text
    .globl velo_rt_collector_prefetch_begin
    .globl velo_rt_collector_prefetch_end
velo_rt_collector_prefetch_begin:
    mov [rsp + 0xa8], rcx
    mov ecx, r15d
    sub ecx, ebp
    test eax, eax
    cmovne ecx, ebp
    sub ecx, edx
    jbe 2f
    cmp ecx, {lookahead}
    jbe 2f
    prefetcht0 [rdi + r14*8 + {lookahead_bytes}]
2:
    mov rcx, [rsp + 0xa8]
    test rcx, rcx
    ret
velo_rt_collector_prefetch_end:
    ",
    lookahead = const LOOKAHEAD,
    lookahead_bytes = const LOOKAHEAD * RECORD_BYTES,
);

unsafe extern "C" {
    static velo_rt_collector_prefetch_begin: u8;
    static velo_rt_collector_prefetch_end: u8;
}

fn stub() -> &'static [u8] {
    let begin = &raw const velo_rt_collector_prefetch_begin;
    let finish = &raw const velo_rt_collector_prefetch_end;
    // SAFETY: both symbols delimit the single immutable assembly routine above.
    unsafe { slice::from_raw_parts(begin, finish.addr() - begin.addr()) }
}

fn verify_loop(base: usize, image_details: &ImageInfo) -> Result<(), String> {
    let guards: [(usize, &[u8]); 5] = [
        (0x0326_25eb, &COUNTS),
        (SELECT_RVA, &SELECT),
        (INDEX_RVA, &INDEX_LOAD),
        (SITE, &ORIGINAL),
        (0x0326_28fb, &ADVANCE),
    ];
    for (image_offset, expected) in guards {
        if !image_details.sections.iter().any(|section| {
            section.characteristics & 0x2000_0000 != 0
                && image_offset >= section.rva as usize
                && image_offset + expected.len()
                    <= section.rva as usize + section.virtual_size as usize
        }) {
            return Err(format!(
                "guard at {image_offset:#x} outside executable image"
            ));
        }
        // SAFETY: checked executable section of the matching mapped image.
        let actual =
            unsafe { slice::from_raw_parts((base + image_offset) as *const u8, expected.len()) };
        if actual != expected {
            return Err(format!("loop bytes changed at {image_offset:#x}"));
        }
    }

    let mut spans = [(SELECT_RVA as u64, (SITE + ORIGINAL.len()) as u64, None)];
    verify_image_spans(base, image_details, &mut spans)
}

pub(super) fn install(base: usize, image_details: &ImageInfo) {
    if let Err(e) = verify_loop(base, image_details) {
        tracing::warn!("RT collector prefetch skipped: {e}");
        return;
    }
    // SAFETY: the caller verified the retail title hash, and the displaced
    // instructions are checked again by call_stub before the title runs.
    match unsafe { velo_loader::call_stub(base + SITE, &ORIGINAL, stub()) } {
        Ok(()) => tracing::info!(
            lookahead = LOOKAHEAD,
            "RT collector prefetch installed (VELO_RT_COLLECTOR_PREFETCH=1)"
        ),
        Err(e) => tracing::warn!("RT collector prefetch skipped: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc,
        VirtualFree, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    #[repr(C)]
    struct Inputs {
        records: *const [u64; 3],
        index: u32,
        global: u32,
        first: u32,
        total: u32,
        selector: u32,
        vector: [u8; 32],
        poison: u64,
    }

    #[derive(Default, Debug, PartialEq, Eq)]
    #[repr(C)]
    struct Outputs {
        entity: u64,
        scaled_index: u64,
        stored: u64,
        left: u64,
        right: u64,
        flags: u64,
        selector: u32,
        local_index: u32,
        hint: usize,
        vector0: [u8; 32],
        vector6: [u8; 32],
    }

    core::arch::global_asm!(
        r"
        .text
        .globl velo_rt_collector_run_excerpt
        .seh_proc velo_rt_collector_run_excerpt
velo_rt_collector_run_excerpt:
        push rbp
        .seh_pushreg rbp
        push rdi
        .seh_pushreg rdi
        push r13
        .seh_pushreg r13
        push r14
        .seh_pushreg r14
        push r15
        .seh_pushreg r15
        sub rsp, 0xc0
        .seh_stackalloc 0xc0
        vmovaps [rsp + 0xb0], xmm6
        .seh_savexmm xmm6, 0xb0
        .seh_endprologue
        mov r10, rcx
        mov r11, r8
        mov rdi, [rdx + {records}]
        mov r13d, [rdx + {global}]
        mov ebp, [rdx + {first}]
        mov r15d, [rdx + {total}]
        mov eax, [rdx + {selector}]
        vmovups ymm0, [rdx + {vector}]
        vpxor ymm6, ymm0, ymm0
        vpcmpeqd ymm6, ymm6, ymm6
        vpxor ymm6, ymm6, ymm0
        mov r8, [rdx + {poison}]
        mov [rsp + 0x90], r8
        mov [rsp + 0x98], r8
        mov [rsp + 0xa0], r8
        mov edx, [rdx + {index}]
        mov r8d, 0
        call r10
        pushfq
        pop r10
        mov [r11 + {entity}], rcx
        mov [r11 + {scaled}], r14
        mov rcx, [rsp + 0x98]
        mov [r11 + {stored}], rcx
        mov rcx, [rsp + 0x90]
        mov [r11 + {left}], rcx
        mov rcx, [rsp + 0xa0]
        mov [r11 + {right}], rcx
        mov [r11 + {flags}], r10
        mov [r11 + {selector_out}], eax
        mov [r11 + {index_out}], edx
        mov [r11 + {hint}], r8
        vmovups [r11 + {vector0}], ymm0
        vmovups [r11 + {vector6}], ymm6
        vmovaps xmm6, [rsp + 0xb0]
        vzeroupper
        add rsp, 0xc0
        pop r15
        pop r14
        pop r13
        pop rdi
        pop rbp
        ret
        .seh_endproc
        ",
        records = const std::mem::offset_of!(Inputs, records),
        index = const std::mem::offset_of!(Inputs, index),
        global = const std::mem::offset_of!(Inputs, global),
        first = const std::mem::offset_of!(Inputs, first),
        total = const std::mem::offset_of!(Inputs, total),
        selector = const std::mem::offset_of!(Inputs, selector),
        vector = const std::mem::offset_of!(Inputs, vector),
        poison = const std::mem::offset_of!(Inputs, poison),
        entity = const std::mem::offset_of!(Outputs, entity),
        scaled = const std::mem::offset_of!(Outputs, scaled_index),
        stored = const std::mem::offset_of!(Outputs, stored),
        left = const std::mem::offset_of!(Outputs, left),
        right = const std::mem::offset_of!(Outputs, right),
        flags = const std::mem::offset_of!(Outputs, flags),
        selector_out = const std::mem::offset_of!(Outputs, selector),
        index_out = const std::mem::offset_of!(Outputs, local_index),
        hint = const std::mem::offset_of!(Outputs, hint),
        vector0 = const std::mem::offset_of!(Outputs, vector0),
        vector6 = const std::mem::offset_of!(Outputs, vector6),
    );

    unsafe extern "system" {
        fn velo_rt_collector_run_excerpt(
            entry: *const c_void,
            input: &Inputs,
            output: &mut Outputs,
        );
    }

    struct Excerpt(*mut c_void);

    impl Excerpt {
        fn new(replacement: Option<&[u8]>) -> Self {
            let code: Vec<u8> = INDEX_LOAD
                .into_iter()
                .chain(ORIGINAL)
                .chain([0xc3])
                .collect();
            // SAFETY: private allocation for the short, complete excerpt.
            unsafe {
                let page =
                    VirtualAlloc(ptr::null(), 4096, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
                assert!(!page.is_null());
                let excerpt = Self(page);
                ptr::copy_nonoverlapping(code.as_ptr(), page.cast(), code.len());
                let mut previous = 0;
                assert_ne!(
                    VirtualProtect(page, 4096, PAGE_EXECUTE_READ, &mut previous),
                    0
                );
                assert_ne!(
                    FlushInstructionCache(GetCurrentProcess(), page, code.len()),
                    0
                );
                if let Some(replacement) = replacement {
                    velo_loader::call_stub(
                        page as usize + INDEX_LOAD.len(),
                        &ORIGINAL,
                        replacement,
                    )
                    .unwrap();
                }
                excerpt
            }
        }

        fn run(&self, input: &Inputs) -> Outputs {
            let mut output = Outputs::default();
            // SAFETY: running the copied excerpt on the AVX2-capable test
            // thread with valid records and a Win64 scratch frame.
            unsafe { velo_rt_collector_run_excerpt(self.0, input, &mut output) };
            output.flags &= 0x8c5; // defined TEST flags: OF, SF, ZF, PF, CF
            output
        }
    }

    impl Drop for Excerpt {
        fn drop(&mut self) {
            // SAFETY: this allocation is exclusive and no call is in flight.
            unsafe { VirtualFree(self.0, 0, MEM_RELEASE) };
        }
    }

    #[test]
    fn rt_collector_prefetch_preserves_win64_record_walk() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let originals = Excerpt::new(None);
        let option = Excerpt::new(Some(stub()));
        let mut random = 0x5645_4c4f_5343_454eu64;
        for first in 0..=24 {
            for second in 0..=24 {
                let total = first + second;
                let records: Vec<[u64; 3]> = (0..total)
                    .map(|this_index| {
                        random = random.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(1);
                        let entity = if random & 15 == 0 { 0 } else { random };
                        [entity, random.rotate_left(17), u64::from(this_index)]
                    })
                    .collect();
                let mut old_order = Vec::new();
                let mut new_order = Vec::new();
                for this_index in 0..total {
                    let in_first = this_index < first;
                    let (records_pointer, index) = if in_first {
                        (records.as_ptr(), this_index)
                    } else {
                        (records[first as usize..].as_ptr(), this_index - first)
                    };
                    let input = Inputs {
                        records: records_pointer,
                        index,
                        global: this_index,
                        first,
                        total,
                        selector: u32::from(in_first) << 4,
                        vector: std::array::from_fn(|lane| {
                            (random.rotate_left(lane as u32) >> 56) as u8
                        }),
                        poison: !records[this_index as usize][0],
                    };
                    let previous = originals.run(&input);
                    let updated = option.run(&input);
                    assert_eq!(
                        previous, updated,
                        "first={first}, second={second}, index={this_index}"
                    );
                    assert_eq!(updated.entity, records[this_index as usize][0]);
                    assert_eq!(updated.stored, updated.entity);
                    assert_eq!((updated.left, updated.right), (input.poison, input.poison));
                    assert_eq!(updated.scaled_index, 3 * u64::from(index));
                    assert_eq!(updated.vector0, input.vector);
                    assert_eq!(updated.vector6, input.vector.map(|value| !value));
                    assert_eq!(updated.flags & 0x40 != 0, updated.entity == 0);
                    // The real collector exits on a null record. Keep that
                    // sentinel and order when recording the differential trace.
                    old_order.push((this_index, previous.stored));
                    new_order.push((this_index, updated.stored));
                    if previous.entity == 0 {
                        break;
                    }
                }
                assert_eq!(old_order, new_order);
            }
        }
    }

    #[test]
    fn rt_collector_prefetch_executes_only_an_in_bounds_hint() {
        use iced_x86::{Decoder, DecoderOptions, Mnemonic};
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }

        // Make the cache hint observable in a test copy of the assembled
        // stub. LEA uses the same effective address, with a trailing NOP
        // to leave both branch displacements exactly as assembled.
        let mut instrumented = stub().to_vec();
        let hint = Decoder::new(64, &instrumented, DecoderOptions::NONE)
            .iter()
            .find(|decoder| decoder.mnemonic() == Mnemonic::Prefetcht0)
            .unwrap();
        assert_eq!(hint.len(), 6);
        let location = hint.ip() as usize;
        instrumented[location..location + 6].copy_from_slice(&[
            0x4e,
            0x8d,
            0x44,
            0xf7,
            (LOOKAHEAD * RECORD_BYTES) as u8,
            0x90,
        ]);
        let observe = Excerpt::new(Some(&instrumented));
        let records = [[1u64, 2, 3]; 24];
        for first_count in 0..=24 {
            for second_count in 0..=24 {
                for first_segment in [false, true] {
                    let length = if first_segment {
                        first_count
                    } else {
                        second_count
                    };
                    for index in 0..24 {
                        let result = observe.run(&Inputs {
                            records: records.as_ptr(),
                            index,
                            global: if first_segment {
                                index
                            } else {
                                first_count + index
                            },
                            first: first_count,
                            total: first_count + second_count,
                            selector: u32::from(first_segment) << 4,
                            vector: [0; 32],
                            poison: !1u64,
                        });
                        let ahead = index as usize + LOOKAHEAD;
                        let expected = records
                            .get(ahead)
                            .filter(|_| ahead < length as usize)
                            .map_or(0, |record| ptr::from_ref(record).addr());
                        assert_eq!(
                            result.hint, expected,
                            "first={first_segment}, len={length}, index={index}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[ignore = "requires the original image via VELO_RT_COLLECTOR_TEST_IMAGE"]
    fn rt_collector_prefetch_checks_the_original_image() {
        let file_path =
            std::env::var_os("VELO_RT_COLLECTOR_TEST_IMAGE").expect("original image path");
        let raw_value = std::fs::read(file_path).expect("read original image");
        assert_eq!(
            blake3::hash(&raw_value).to_hex().as_str(),
            super::super::TITLE_IMAGE_BLAKE3
        );
        let details = velo_pe::ImageInfo::parse(&raw_value).expect("parse original image");
        let mut mapped = vec![0; details.size_of_image as usize];
        for section in &details.sections {
            let begin = section.rva as usize;
            let origin = section.file_offset as usize;
            let length = (section.file_size as usize).min(section.virtual_size as usize);
            mapped[begin..begin + length].copy_from_slice(&raw_value[origin..origin + length]);
        }
        verify_loop(mapped.as_ptr() as usize, &details).expect("original loop proof");

        // A mismatched site, even with the original section layout, must refuse.
        mapped[SELECT_RVA] ^= 0xff;
        assert!(verify_loop(mapped.as_ptr() as usize, &details).is_err());
    }

    #[test]
    fn rt_collector_prefetch_hint_stays_in_the_selected_segment() {
        use iced_x86::{Decoder, DecoderOptions, Mnemonic, Register};
        let code = stub();
        let instructions: Vec<_> = Decoder::new(64, code, DecoderOptions::NONE)
            .iter()
            .collect();
        let store = instructions.first().unwrap();
        assert_eq!(store.mnemonic(), Mnemonic::Mov);
        assert_eq!(store.memory_base(), Register::RSP);
        assert_eq!(store.memory_displacement64(), 0xa8);
        assert_eq!(store.op1_register(), Register::RCX);
        assert_eq!(instructions.last().unwrap().mnemonic(), Mnemonic::Ret);
        assert_eq!(instructions.last().unwrap().next_ip() as usize, code.len());

        let hint = instructions
            .iter()
            .find(|instruction| instruction.mnemonic() == Mnemonic::Prefetcht0)
            .unwrap();
        assert_eq!(hint.memory_base(), Register::RDI);
        assert_eq!(hint.memory_index(), Register::R14);
        assert_eq!(hint.memory_index_scale(), 8);
        assert_eq!(
            hint.memory_displacement64(),
            (LOOKAHEAD * RECORD_BYTES) as u64
        );
        let restore = instructions
            .iter()
            .find(|instruction| instruction.ip() == hint.next_ip())
            .unwrap();
        assert_eq!(restore.mnemonic(), Mnemonic::Mov);
        assert_eq!(restore.memory_base(), Register::RSP);
        assert_eq!(restore.memory_displacement64(), 0xa8);
        let guards: Vec<_> = instructions
            .iter()
            .filter(|instruction| instruction.mnemonic() == Mnemonic::Jbe)
            .collect();
        assert_eq!(guards.len(), 2);
        assert!(
            guards
                .iter()
                .all(|lock_guard| lock_guard.near_branch_target() == restore.ip())
        );
    }
}
