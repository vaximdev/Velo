//! Fail-fast CPUID ISA compatibility guard for microarchitecture-tuned builds
//! (`znver5`, `x86-64-v3`).
//!
//! Why raw `CPUID` instead of `std::arch::is_x86_feature_detected!`:
//! When `velo.exe` is compiled with `-C target-cpu=znver5`, the std macro
//! constant-folds compile-time enabled features (`avxvnni`, `avx512f`, etc.) to
//! `true` without querying hardware. On AMD Ryzen 7000 series (Zen 4: 7600X,
//! 7700X, 7800X3D, 7900X3D, 7950X3D), AVX-512F/BW/DQ/VL/VNNI are supported so
//! the binary boots past startup, but Zen 4 lacks VEX `AVX-VNNI` (`CPUID.7.1:EAX[4]`)
//! and `AVX-512 VP2INTERSECT` (`CPUID.7.0:EDX[8]`). The first SILK/Opus audio
//! packet hitting `{vex} vpdpwssd` then crashes with `0xC000001D`
//! (`STATUS_ILLEGAL_INSTRUCTION`).
//!
//! Running a raw `CPUID` + `XGETBV` check at entry catches incompatible CPUs
//! immediately and directs the user to the `x86-64-v3` build.

/// Minimum ISA level required by the compiled binary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequiredIsa {
    /// Baseline x86-64 (SSE2).
    Generic,
    /// `x86-64-v3` (AVX2, FMA, BMI1/2, F16C, LZCNT, MOVBE, POPCNT).
    X86_64V3,
    /// `alderlake` (Intel 12th gen: `x86-64-v3` plus AVX-VNNI, VPCLMULQDQ, GFNI, VAES, SHA and ADX).
    AlderLake,
    /// `znver5` (AMD Zen 5 / Ryzen 9000: AVX-512 + VEX AVX-VNNI + VP2INTERSECT).
    Znver5,
}

impl RequiredIsa {
    /// ISA required by the currently compiled binary.
    #[must_use]
    pub const fn compiled() -> Self {
        if cfg!(all(
            target_feature = "avx512f",
            any(
                target_feature = "avxvnni",
                target_feature = "avx512vp2intersect"
            )
        )) {
            Self::Znver5
        } else if cfg!(target_feature = "avxvnni") {
            Self::AlderLake
        } else if cfg!(target_feature = "avx2") {
            Self::X86_64V3
        } else {
            Self::Generic
        }
    }

    const fn feature_mask(self) -> u64 {
        match self {
            Self::Generic => 0,
            Self::X86_64V3 => 0x003F_00FF,
            Self::AlderLake => 0x3F3F_A0FF,
            Self::Znver5 => 0x7_FFFF_FFFF,
        }
    }

    const fn header(self) -> &'static str {
        match self {
            Self::Generic => "",
            Self::X86_64V3 => {
                "velo: velo.exe needs a CPU with AVX2/FMA/BMI2 (x86-64-v3: Intel Haswell, AMD Ryzen or newer).\r\nMissing: "
            }
            Self::AlderLake => {
                "velo: velo-alderlake.exe needs an Intel 12th gen (Alder Lake) or newer CPU.\r\nMissing: "
            }
            Self::Znver5 => {
                "velo: velo-znver5.exe needs an AVX-512 / Zen 5 CPU (AMD Ryzen 9000 or newer).\r\nMissing: "
            }
        }
    }

    const fn footer(self) -> &'static str {
        match self {
            Self::Generic => "",
            Self::X86_64V3 => ".\r\n",
            Self::AlderLake | Self::Znver5 => ".\r\nRun velo.exe instead.\r\n",
        }
    }
}

const FEATURE_COUNT: usize = 35;

const FEATURE_NAMES: [&str; FEATURE_COUNT] = [
    "avx2",
    "fma",
    "bmi1",
    "bmi2",
    "f16c",
    "lzcnt",
    "movbe",
    "popcnt",
    "avx512f",
    "avx512bw",
    "avx512dq",
    "avx512vl",
    "avx512vnni",
    "avxvnni",
    "avx512vp2intersect",
    "vpclmulqdq",
    "sse3",
    "ssse3",
    "sse4.1",
    "sse4.2",
    "cmpxchg16b",
    "lahfsahf",
    "avx512cd",
    "avx512bf16",
    "gfni",
    "vaes",
    "sha",
    "aes",
    "pclmulqdq",
    "adx",
    "avx512ifma",
    "avx512vbmi",
    "avx512vbmi2",
    "avx512bitalg",
    "avx512vpopcntdq",
];

const NAME_STRIDE: usize = 24;

const fn name_table() -> [u8; NAME_STRIDE * FEATURE_COUNT] {
    let mut table = [0u8; NAME_STRIDE * FEATURE_COUNT];
    let mut i = 0;
    while i < FEATURE_NAMES.len() {
        let name = FEATURE_NAMES[i].as_bytes();
        assert!(name.len() < NAME_STRIDE);
        let mut j = 0;
        while j < name.len() {
            table[i * NAME_STRIDE + j] = name[j];
            j += 1;
        }
        i += 1;
    }
    table
}

const fn nul_terminated<const N: usize>(contents: &str) -> [u8; N] {
    let raw_bytes = contents.as_bytes();
    assert!(raw_bytes.len() + 1 == N);
    let mut output = [0u8; N];
    let mut i = 0;
    while i < raw_bytes.len() {
        output[i] = raw_bytes[i];
        i += 1;
    }
    output
}

const REQUIRED: RequiredIsa = RequiredIsa::compiled();

static NAME_TABLE: [u8; NAME_STRIDE * FEATURE_COUNT] = name_table();
static HEADER: [u8; REQUIRED.header().len() + 1] = nul_terminated(REQUIRED.header());
static FOOTER: [u8; REQUIRED.footer().len() + 1] = nul_terminated(REQUIRED.footer());

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl velo_cpu_guard_probe",
    "velo_cpu_guard_probe:",
    ".seh_proc velo_cpu_guard_probe",
    "push rbx",
    ".seh_pushreg rbx",
    ".seh_endprologue",
    "mov r8, rcx",
    "xor eax, eax",
    "xor ecx, ecx",
    "cpuid",
    "mov dword ptr [r8], eax",
    "mov r9d, eax",
    "mov eax, 0x80000000",
    "xor ecx, ecx",
    "cpuid",
    "mov dword ptr [r8 + 4], eax",
    "mov r10d, eax",
    "xor eax, eax",
    "mov dword ptr [r8 + 8], eax",
    "mov dword ptr [r8 + 12], eax",
    "mov dword ptr [r8 + 16], eax",
    "mov dword ptr [r8 + 20], eax",
    "mov dword ptr [r8 + 24], eax",
    "mov dword ptr [r8 + 28], eax",
    "xor r11d, r11d",
    "cmp r9d, 1",
    "jb .Lvelo_cpu_guard_probe_ext",
    "mov eax, 1",
    "xor ecx, ecx",
    "cpuid",
    "mov dword ptr [r8 + 8], ecx",
    "bt ecx, 27",
    "jnc .Lvelo_cpu_guard_probe_leaf7",
    "xor ecx, ecx",
    "xgetbv",
    "shl rdx, 32",
    "mov r11d, eax",
    "or r11, rdx",
    ".Lvelo_cpu_guard_probe_leaf7:",
    "cmp r9d, 7",
    "jb .Lvelo_cpu_guard_probe_ext",
    "mov eax, 7",
    "xor ecx, ecx",
    "cpuid",
    "mov dword ptr [r8 + 12], ebx",
    "mov dword ptr [r8 + 16], ecx",
    "mov dword ptr [r8 + 20], edx",
    "test eax, eax",
    "jz .Lvelo_cpu_guard_probe_ext",
    "mov eax, 7",
    "mov ecx, 1",
    "cpuid",
    "mov dword ptr [r8 + 24], eax",
    ".Lvelo_cpu_guard_probe_ext:",
    "cmp r10d, 0x80000001",
    "jb .Lvelo_cpu_guard_probe_done",
    "mov eax, 0x80000001",
    "xor ecx, ecx",
    "cpuid",
    "mov dword ptr [r8 + 28], ecx",
    ".Lvelo_cpu_guard_probe_done:",
    "mov rax, r11",
    "pop rbx",
    "ret",
    ".seh_endproc",
    "",
    ".p2align 4",
    ".globl velo_cpu_guard_have_from",
    "velo_cpu_guard_have_from:",
    "xor eax, eax",
    "bt dword ptr [rcx + 16], 14",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 12",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 6",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 1",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 21",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 19",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 1",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 25",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 29",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 9",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 8",
    "adc rax, rax",
    "bt dword ptr [rcx + 24], 5",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 28",
    "adc rax, rax",
    "bt dword ptr [rcx + 28], 0",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 13",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 20",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 19",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 9",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 0",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 10",
    "adc rax, rax",
    "bt dword ptr [rcx + 20], 8",
    "adc rax, rax",
    "bt dword ptr [rcx + 24], 4",
    "adc rax, rax",
    "bt dword ptr [rcx + 16], 11",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 31",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 17",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 30",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 16",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 23",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 22",
    "adc rax, rax",
    "bt dword ptr [rcx + 28], 5",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 29",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 8",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 3",
    "adc rax, rax",
    "bt dword ptr [rcx + 8], 12",
    "adc rax, rax",
    "bt dword ptr [rcx + 12], 5",
    "adc rax, rax",
    "mov r8d, 0x3D3F00EC",
    "mov r9d, dword ptr [rcx + 8]",
    "and r9d, 0x18000000",
    "cmp r9d, 0x18000000",
    "jne .Lvelo_cpu_guard_have_gate",
    "mov r9, rdx",
    "and r9d, 0x6",
    "cmp r9d, 0x6",
    "jne .Lvelo_cpu_guard_have_gate",
    "or r8d, 0x0200A013",
    "mov r9, rdx",
    "and r9d, 0xE6",
    "cmp r9d, 0xE6",
    "jne .Lvelo_cpu_guard_have_gate",
    "mov r9, 0x7C0C05F00",
    "or r8, r9",
    ".Lvelo_cpu_guard_have_gate:",
    "cmp dword ptr [rcx], 7",
    "jae .Lvelo_cpu_guard_have_ext",
    "and r8d, 0x183F00F2",
    ".Lvelo_cpu_guard_have_ext:",
    "cmp dword ptr [rcx + 4], 0x80000001",
    "jae .Lvelo_cpu_guard_have_done",
    "btr r8, 5",
    "btr r8, 21",
    ".Lvelo_cpu_guard_have_done:",
    "and rax, r8",
    "ret",
    "",
    ".p2align 4",
    ".globl velo_cpu_guard_cat",
    "velo_cpu_guard_cat:",
    "mov rax, rcx",
    ".Lvelo_cpu_guard_cat_loop:",
    "movzx r8d, byte ptr [rdx]",
    "mov byte ptr [rax], r8b",
    "test r8d, r8d",
    "jz .Lvelo_cpu_guard_cat_done",
    "inc rdx",
    "inc rax",
    "jmp .Lvelo_cpu_guard_cat_loop",
    ".Lvelo_cpu_guard_cat_done:",
    "ret",
    "",
    ".p2align 4",
    ".globl velo_cpu_guard_names",
    "velo_cpu_guard_names:",
    "mov rax, rcx",
    "mov r9, rdx",
    "mov r10, r8",
    ".Lvelo_cpu_guard_names_loop:",
    "test r9, r9",
    "jz .Lvelo_cpu_guard_names_done",
    "shr r9, 1",
    "jnc .Lvelo_cpu_guard_names_next",
    "mov rdx, r10",
    ".Lvelo_cpu_guard_names_copy:",
    "movzx r11d, byte ptr [rdx]",
    "test r11d, r11d",
    "jz .Lvelo_cpu_guard_names_sep",
    "mov byte ptr [rax], r11b",
    "inc rdx",
    "inc rax",
    "jmp .Lvelo_cpu_guard_names_copy",
    ".Lvelo_cpu_guard_names_sep:",
    "test r9, r9",
    "jz .Lvelo_cpu_guard_names_done",
    "mov word ptr [rax], 0x202C",
    "add rax, 2",
    ".Lvelo_cpu_guard_names_next:",
    "add r10, {stride}",
    "jmp .Lvelo_cpu_guard_names_loop",
    ".Lvelo_cpu_guard_names_done:",
    "mov byte ptr [rax], 0",
    "ret",
    stride = const NAME_STRIDE,
);

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(which: u32) -> isize;
    fn WriteFile(
        file: isize,
        buf: *const u8,
        len: u32,
        written: *mut u32,
        overlapped: *mut u8,
    ) -> i32;
    fn GetEnvironmentVariableA(name: *const u8, buf: *mut u8, len: u32) -> u32;
    fn ExitProcess(code: u32) -> !;
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn MessageBoxA(owner: isize, text: *const u8, caption: *const u8, kind: u32) -> i32;
}

#[cfg(windows)]
static NO_MESSAGEBOX: [u8; 19] = *b"VELO_NO_MESSAGEBOX\0";

#[cfg(windows)]
static TITLE: [u8; 23] = *b"velo: incompatible CPU\0";

#[cfg(windows)]
core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl velo_cpu_guard_entry",
    "velo_cpu_guard_entry:",
    ".seh_proc velo_cpu_guard_entry",
    "push rbx",
    ".seh_pushreg rbx",
    "push rsi",
    ".seh_pushreg rsi",
    "push rdi",
    ".seh_pushreg rdi",
    "sub rsp, 0x460",
    ".seh_stackalloc 0x460",
    ".seh_endprologue",
    "lea rcx, [rsp + 48]",
    "call velo_cpu_guard_probe",
    "mov rdx, rax",
    "lea rcx, [rsp + 48]",
    "call velo_cpu_guard_have_from",
    "not rax",
    "mov r9, {required}",
    "and rax, r9",
    "jz .Lvelo_cpu_guard_entry_ok",
    "mov rbx, rax",
    "lea rcx, [rsp + 96]",
    "lea rdx, [rip + {header}]",
    "call velo_cpu_guard_cat",
    "mov rcx, rax",
    "mov rdx, rbx",
    "lea r8, [rip + {names}]",
    "call velo_cpu_guard_names",
    "mov rcx, rax",
    "lea rdx, [rip + {footer}]",
    "call velo_cpu_guard_cat",
    "lea rsi, [rsp + 96]",
    "sub rax, rsi",
    "mov edi, eax",
    "mov ecx, 0xFFFFFFF4",
    "call {get_std_handle}",
    "test rax, rax",
    "jz .Lvelo_cpu_guard_entry_box",
    "cmp rax, -1",
    "je .Lvelo_cpu_guard_entry_box",
    "mov rcx, rax",
    "mov rdx, rsi",
    "mov r8d, edi",
    "lea r9, [rsp + 40]",
    "mov qword ptr [rsp + 32], 0",
    "call {write_file}",
    ".Lvelo_cpu_guard_entry_box:",
    "lea rcx, [rip + {no_box}]",
    "xor edx, edx",
    "xor r8d, r8d",
    "call {get_env}",
    "test eax, eax",
    "jnz .Lvelo_cpu_guard_entry_exit",
    "xor ecx, ecx",
    "mov rdx, rsi",
    "lea r8, [rip + {title}]",
    "mov r9d, 0x10",
    "call {message_box}",
    ".Lvelo_cpu_guard_entry_exit:",
    "mov ecx, {exit_code}",
    "call {exit_process}",
    "int3",
    ".Lvelo_cpu_guard_entry_ok:",
    "xor eax, eax",
    "add rsp, 0x460",
    "pop rdi",
    "pop rsi",
    "pop rbx",
    "ret",
    ".seh_endproc",
    required = const REQUIRED.feature_mask(),
    exit_code = const 0x4E4F_4350_u32,
    header = sym HEADER,
    footer = sym FOOTER,
    names = sym NAME_TABLE,
    no_box = sym NO_MESSAGEBOX,
    title = sym TITLE,
    get_std_handle = sym GetStdHandle,
    write_file = sym WriteFile,
    get_env = sym GetEnvironmentVariableA,
    message_box = sym MessageBoxA,
    exit_process = sym ExitProcess,
);

#[cfg(windows)]
unsafe extern "C" {
    fn velo_cpu_guard_entry() -> i32;
}

#[cfg(windows)]
#[used]
#[unsafe(link_section = ".CRT$XIAA")]
static CPU_GUARD: unsafe extern "C" fn() -> i32 = velo_cpu_guard_entry;

unsafe extern "win64" {
    fn velo_cpu_guard_probe(regs: *mut u32) -> u64;
    fn velo_cpu_guard_have_from(regs: *const u32, xcr0: u64) -> u64;
}

const ZEN5_FAMILY: u32 = 0x1A;

fn family(leaf1_eax: u32) -> u32 {
    let base = (leaf1_eax >> 8) & 0xF;
    if base == 0xF {
        base + ((leaf1_eax >> 20) & 0xFF)
    } else {
        base
    }
}

fn has_all(have: u64, bit_mask: u64) -> bool {
    have & bit_mask == bit_mask
}

fn variant_for(vendor: &[u8; 12], leaf1_eax: u32, registers: &[u32; 8], xcr0: u64) -> &'static str {
    let have = unsafe { velo_cpu_guard_have_from(registers.as_ptr(), xcr0) };
    if vendor == b"AuthenticAMD"
        && family(leaf1_eax) >= ZEN5_FAMILY
        && has_all(have, RequiredIsa::Znver5.feature_mask())
    {
        "znver5"
    } else if vendor == b"GenuineIntel" && has_all(have, RequiredIsa::AlderLake.feature_mask()) {
        "alderlake"
    } else {
        "x86-64-v3"
    }
}

fn vendor(leaf0: core::arch::x86_64::CpuidResult) -> [u8; 12] {
    let mut name = [0u8; 12];
    name[..4].copy_from_slice(&leaf0.ebx.to_le_bytes());
    name[4..8].copy_from_slice(&leaf0.edx.to_le_bytes());
    name[8..].copy_from_slice(&leaf0.ecx.to_le_bytes());
    name
}

pub(crate) fn host_variant() -> &'static str {
    use core::arch::x86_64::__cpuid;
    let mut registers = [0u32; 8];
    let xcr0 = unsafe { velo_cpu_guard_probe(registers.as_mut_ptr()) };
    let leaf1_eax = if registers[0] >= 1 { __cpuid(1).eax } else { 0 };
    variant_for(&vendor(__cpuid(0)), leaf1_eax, &registers, xcr0)
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "win64" {
        fn velo_cpu_guard_cat(dst: *mut u8, src: *const u8) -> *mut u8;
        fn velo_cpu_guard_names(dst: *mut u8, missing: u64, table: *const u8) -> *mut u8;
    }

    #[derive(Clone, Copy, PartialEq)]
    enum OsState {
        Any,
        Avx,
        Avx512,
    }

    const L1_ECX: usize = 2;
    const L7_EBX: usize = 3;
    const L7_ECX: usize = 4;
    const L7_EDX: usize = 5;
    const L71_EAX: usize = 6;
    const E1_ECX: usize = 7;

    const REFERENCE: [(&str, usize, u32, OsState); FEATURE_COUNT] = [
        ("avx2", L7_EBX, 5, OsState::Avx),
        ("fma", L1_ECX, 12, OsState::Avx),
        ("bmi1", L7_EBX, 3, OsState::Any),
        ("bmi2", L7_EBX, 8, OsState::Any),
        ("f16c", L1_ECX, 29, OsState::Avx),
        ("lzcnt", E1_ECX, 5, OsState::Any),
        ("movbe", L1_ECX, 22, OsState::Any),
        ("popcnt", L1_ECX, 23, OsState::Any),
        ("avx512f", L7_EBX, 16, OsState::Avx512),
        ("avx512bw", L7_EBX, 30, OsState::Avx512),
        ("avx512dq", L7_EBX, 17, OsState::Avx512),
        ("avx512vl", L7_EBX, 31, OsState::Avx512),
        ("avx512vnni", L7_ECX, 11, OsState::Avx512),
        ("avxvnni", L71_EAX, 4, OsState::Avx),
        ("avx512vp2intersect", L7_EDX, 8, OsState::Avx512),
        ("vpclmulqdq", L7_ECX, 10, OsState::Avx),
        ("sse3", L1_ECX, 0, OsState::Any),
        ("ssse3", L1_ECX, 9, OsState::Any),
        ("sse4.1", L1_ECX, 19, OsState::Any),
        ("sse4.2", L1_ECX, 20, OsState::Any),
        ("cmpxchg16b", L1_ECX, 13, OsState::Any),
        ("lahfsahf", E1_ECX, 0, OsState::Any),
        ("avx512cd", L7_EBX, 28, OsState::Avx512),
        ("avx512bf16", L71_EAX, 5, OsState::Avx512),
        ("gfni", L7_ECX, 8, OsState::Any),
        ("vaes", L7_ECX, 9, OsState::Avx),
        ("sha", L7_EBX, 29, OsState::Any),
        ("aes", L1_ECX, 25, OsState::Any),
        ("pclmulqdq", L1_ECX, 1, OsState::Any),
        ("adx", L7_EBX, 19, OsState::Any),
        ("avx512ifma", L7_EBX, 21, OsState::Avx512),
        ("avx512vbmi", L7_ECX, 1, OsState::Avx512),
        ("avx512vbmi2", L7_ECX, 6, OsState::Avx512),
        ("avx512bitalg", L7_ECX, 12, OsState::Avx512),
        ("avx512vpopcntdq", L7_ECX, 14, OsState::Avx512),
    ];

    fn decode_cpuid_features(registers: [u32; 8], xcr0: u64) -> u64 {
        let os_avx = registers[L1_ECX] & 0x1800_0000 == 0x1800_0000 && xcr0 & 0x6 == 0x6;
        let os_avx512 = os_avx && xcr0 & 0xE6 == 0xE6;
        let has_leaf7 = registers[0] >= 7;
        let has_ext1 = registers[1] >= 0x8000_0001;
        REFERENCE
            .iter()
            .enumerate()
            .filter(|&(_, &(_, data_word, bit, os))| {
                let leaf_present = match data_word {
                    L7_EBX | L7_ECX | L7_EDX | L71_EAX => has_leaf7,
                    E1_ECX => has_ext1,
                    _ => true,
                };
                let os_ready = match os {
                    OsState::Any => true,
                    OsState::Avx => os_avx,
                    OsState::Avx512 => os_avx512,
                };
                leaf_present && os_ready && registers[data_word] & (1 << bit) != 0
            })
            .fold(0, |bit_mask, (index, _)| bit_mask | (1_u64 << index))
    }

    fn intrinsic_regs() -> ([u32; 8], u64) {
        use core::arch::x86_64::{__cpuid, __cpuid_count, _xgetbv};
        let maximum_leaf = __cpuid(0).eax;
        let maximum_ext = __cpuid(0x8000_0000).eax;
        let l1_ecx = if maximum_leaf >= 1 { __cpuid(1).ecx } else { 0 };
        let xcr0 = if l1_ecx & (1 << 27) != 0 {
            unsafe { _xgetbv(0) }
        } else {
            0
        };
        let leaf7 = if maximum_leaf >= 7 {
            Some(__cpuid_count(7, 0))
        } else {
            None
        };
        let l71_eax = match leaf7 {
            Some(leaf) if leaf.eax >= 1 => __cpuid_count(7, 1).eax,
            _ => 0,
        };
        let e1_ecx = if maximum_ext >= 0x8000_0001 {
            __cpuid(0x8000_0001).ecx
        } else {
            0
        };
        let (l7_ebx, l7_ecx, l7_edx) =
            leaf7.map_or((0, 0, 0), |leaf| (leaf.ebx, leaf.ecx, leaf.edx));
        (
            [
                maximum_leaf,
                maximum_ext,
                l1_ecx,
                l7_ebx,
                l7_ecx,
                l7_edx,
                l71_eax,
                e1_ecx,
            ],
            xcr0,
        )
    }

    fn detect_host_features() -> u64 {
        let (registers, xcr0) = intrinsic_regs();
        decode_cpuid_features(registers, xcr0)
    }

    fn mask_of(names: &[&str]) -> u64 {
        names.iter().fold(0, |bit_mask, name| {
            let index = REFERENCE
                .iter()
                .position(|&(known, ..)| known == *name)
                .unwrap();
            bit_mask | (1_u64 << index)
        })
    }

    fn missing_features(required: RequiredIsa, host: u64) -> Vec<&'static str> {
        let missing = required.feature_mask() & !host;
        REFERENCE
            .iter()
            .enumerate()
            .filter(|&(index, _)| missing & (1_u64 << index) != 0)
            .map(|(_, &(name, ..))| name)
            .collect()
    }

    fn have_from(registers: [u32; 8], xcr0: u64) -> u64 {
        unsafe { velo_cpu_guard_have_from(registers.as_ptr(), xcr0) }
    }

    fn guard_text(required: RequiredIsa, host_mask: u64) -> String {
        let missing = !host_mask & required.feature_mask();
        let c_text = |contents: &str| contents.bytes().chain([0]).collect::<Vec<u8>>();
        let (header, footer) = (c_text(required.header()), c_text(required.footer()));
        let mut buffer = [0xAAu8; 1024];
        let length = unsafe {
            let finish = velo_cpu_guard_cat(buffer.as_mut_ptr(), header.as_ptr());
            let finish = velo_cpu_guard_names(finish, missing, NAME_TABLE.as_ptr());
            let finish = velo_cpu_guard_cat(finish, footer.as_ptr());
            finish.offset_from(buffer.as_ptr()) as usize
        };
        assert_eq!(buffer[length], 0);
        String::from_utf8(buffer[..length].to_vec()).unwrap()
    }

    const X86_64_V2: [&str; 7] = [
        "sse3",
        "ssse3",
        "sse4.1",
        "sse4.2",
        "cmpxchg16b",
        "lahfsahf",
        "popcnt",
    ];

    fn v3_base() -> u64 {
        mask_of(&X86_64_V2) | mask_of(&["avx2", "fma", "bmi1", "bmi2", "f16c", "lzcnt", "movbe"])
    }

    fn zen3_ryzen_5000() -> u64 {
        v3_base() | mask_of(&["aes", "pclmulqdq", "sha", "adx", "vaes", "vpclmulqdq"])
    }

    const ZEN4_AVX512_EXTENSIONS: [&str; 5] = [
        "avx512ifma",
        "avx512vbmi",
        "avx512vbmi2",
        "avx512bitalg",
        "avx512vpopcntdq",
    ];

    fn zen4_ryzen_7000() -> u64 {
        zen3_ryzen_5000()
            | mask_of(&[
                "avx512f",
                "avx512bw",
                "avx512dq",
                "avx512vl",
                "avx512vnni",
                "avx512cd",
                "avx512bf16",
                "gfni",
            ])
            | mask_of(&ZEN4_AVX512_EXTENSIONS)
    }

    fn zen5_ryzen_9000() -> u64 {
        zen4_ryzen_7000() | mask_of(&["avxvnni", "avx512vp2intersect"])
    }

    fn intel_alder_raptor_lake() -> u64 {
        v3_base()
            | mask_of(&[
                "aes",
                "pclmulqdq",
                "sha",
                "adx",
                "gfni",
                "vaes",
                "vpclmulqdq",
                "avxvnni",
            ])
    }

    #[test]
    fn zen4_ryzen_7000_passes_v3_and_fails_znver5_with_actionable_message() {
        let z4 = zen4_ryzen_7000();
        assert!(missing_features(RequiredIsa::Generic, z4).is_empty());
        assert!(missing_features(RequiredIsa::X86_64V3, z4).is_empty());
        assert_eq!(
            missing_features(RequiredIsa::AlderLake, z4),
            vec!["avxvnni"]
        );

        let missing = missing_features(RequiredIsa::Znver5, z4);
        assert_eq!(missing, vec!["avxvnni", "avx512vp2intersect"]);
        assert_eq!(
            guard_text(RequiredIsa::Znver5, z4),
            "velo: velo-znver5.exe needs an AVX-512 / Zen 5 CPU (AMD Ryzen 9000 or newer).\r\n\
             Missing: avxvnni, avx512vp2intersect.\r\nRun velo.exe instead.\r\n"
        );
    }

    #[test]
    fn zen5_passes_all_and_zen3_and_intel_fail_znver5() {
        let z5 = zen5_ryzen_9000();
        assert_eq!(z5, RequiredIsa::Znver5.feature_mask());
        for build in [
            RequiredIsa::X86_64V3,
            RequiredIsa::AlderLake,
            RequiredIsa::Znver5,
        ] {
            assert!(missing_features(build, z5).is_empty());
        }

        let zen3 = zen3_ryzen_5000();
        assert!(missing_features(RequiredIsa::X86_64V3, zen3).is_empty());
        assert_eq!(
            missing_features(RequiredIsa::AlderLake, zen3),
            vec!["avxvnni", "gfni"]
        );
        let zen3_missing = missing_features(RequiredIsa::Znver5, zen3);
        for name in ["avx512f", "avxvnni", "avx512cd", "avx512bf16", "gfni"] {
            assert!(zen3_missing.contains(&name), "{name}");
        }
        for name in ["vaes", "vpclmulqdq", "sha", "aes", "adx"] {
            assert!(!zen3_missing.contains(&name), "{name}");
        }

        let intel = intel_alder_raptor_lake();
        assert!(missing_features(RequiredIsa::X86_64V3, intel).is_empty());
        assert!(missing_features(RequiredIsa::AlderLake, intel).is_empty());
        let intel_missing = missing_features(RequiredIsa::Znver5, intel);
        assert!(intel_missing.contains(&"avx512f"));
        assert!(intel_missing.contains(&"avx512cd"));
        assert!(!intel_missing.contains(&"avxvnni"));
    }

    #[test]
    fn znver5_also_requires_the_avx512_extensions_zen4_and_zen5_share() {
        assert_eq!(
            missing_features(
                RequiredIsa::Znver5,
                zen5_ryzen_9000() & !mask_of(&ZEN4_AVX512_EXTENSIONS)
            ),
            ZEN4_AVX512_EXTENSIONS
        );
        assert_eq!(
            guard_text(
                RequiredIsa::Znver5,
                zen5_ryzen_9000() & !mask_of(&["avx512vbmi2", "avx512vpopcntdq"])
            ),
            "velo: velo-znver5.exe needs an AVX-512 / Zen 5 CPU (AMD Ryzen 9000 or newer).\r\n\
             Missing: avx512vbmi2, avx512vpopcntdq.\r\nRun velo.exe instead.\r\n"
        );
        for build in [RequiredIsa::X86_64V3, RequiredIsa::AlderLake] {
            assert_eq!(build.feature_mask() & mask_of(&ZEN4_AVX512_EXTENSIONS), 0);
        }
        let all_missing = guard_text(RequiredIsa::Znver5, 0);
        assert!(all_missing.len() < 1024, "{}", all_missing.len());
    }

    #[test]
    fn alderlake_names_each_missing_feature_and_points_back_to_velo_exe() {
        let no_sha_adx = intel_alder_raptor_lake() & !mask_of(&["sha", "adx"]);
        assert_eq!(
            guard_text(RequiredIsa::AlderLake, no_sha_adx),
            "velo: velo-alderlake.exe needs an Intel 12th gen (Alder Lake) or newer CPU.\r\n\
             Missing: sha, adx.\r\nRun velo.exe instead.\r\n"
        );
        assert_eq!(
            missing_features(RequiredIsa::AlderLake, v3_base()),
            vec![
                "avxvnni",
                "vpclmulqdq",
                "gfni",
                "vaes",
                "sha",
                "aes",
                "pclmulqdq",
                "adx"
            ]
        );
    }

    #[test]
    fn pre_haswell_fails_x86_64_v3_naming_avx2_fma_bmi2() {
        let previous = mask_of(&X86_64_V2) | mask_of(&["movbe", "lzcnt", "bmi1"]);
        let missing = missing_features(RequiredIsa::X86_64V3, previous);
        assert_eq!(missing, vec!["avx2", "fma", "bmi2", "f16c"]);
        assert_eq!(
            guard_text(RequiredIsa::X86_64V3, previous),
            "velo: velo.exe needs a CPU with AVX2/FMA/BMI2 (x86-64-v3: Intel Haswell, AMD Ryzen or newer).\r\n\
             Missing: avx2, fma, bmi2, f16c.\r\n"
        );
    }

    #[test]
    fn x86_64_v3_also_requires_the_inherited_v2_features() {
        let without_sse42 = v3_base() & !mask_of(&["sse4.2"]);
        assert_eq!(
            missing_features(RequiredIsa::X86_64V3, without_sse42),
            vec!["sse4.2"]
        );
        assert_eq!(
            guard_text(
                RequiredIsa::X86_64V3,
                mask_of(&["avx2", "fma", "bmi1", "bmi2", "f16c", "lzcnt", "movbe"])
            ),
            "velo: velo.exe needs a CPU with AVX2/FMA/BMI2 (x86-64-v3: Intel Haswell, AMD Ryzen or newer).\r\n\
             Missing: popcnt, sse3, ssse3, sse4.1, sse4.2, cmpxchg16b, lahfsahf.\r\n"
        );
    }

    fn words(names: &[&str]) -> [u32; 8] {
        let mut registers = [0x10, 0x8000_0008, 0x1800_0000, 0, 0, 0, 0, 0];
        for name in names {
            let &(_, data_word, bit, _) = REFERENCE
                .iter()
                .find(|&&(known, ..)| known == *name)
                .unwrap();
            registers[data_word] |= 1 << bit;
        }
        registers
    }

    fn names_of(bit_mask: u64) -> Vec<&'static str> {
        missing_features(RequiredIsa::Znver5, !bit_mask)
    }

    #[test]
    fn cpuid_decoder_respects_xcr0_os_state_and_zen4_vs_zen5_bits() {
        let z4 = words(&names_of(zen4_ryzen_7000()));
        assert_eq!(decode_cpuid_features(z4, 0xE7), zen4_ryzen_7000());
        assert_eq!(have_from(z4, 0xE7), zen4_ryzen_7000());

        let z5 = words(&names_of(zen5_ryzen_9000()));
        assert_eq!(decode_cpuid_features(z5, 0xE7), zen5_ryzen_9000());
        assert_eq!(have_from(z5, 0xE7), 0x7_FFFF_FFFF);

        let no_os_512 = have_from(z5, 0x07);
        assert_eq!(no_os_512, decode_cpuid_features(z5, 0x07));
        assert_eq!(
            no_os_512 & mask_of(&["avx2", "avxvnni", "vaes", "gfni"]),
            mask_of(&["avx2", "avxvnni", "vaes", "gfni"])
        );
        assert_eq!(
            no_os_512 & mask_of(&["avx512f", "avx512vp2intersect", "avx512cd", "avx512bf16"]),
            0
        );
        assert_eq!(no_os_512 & mask_of(&ZEN4_AVX512_EXTENSIONS), 0);

        let no_os_avx = have_from(z5, 0x03);
        assert_eq!(no_os_avx, decode_cpuid_features(z5, 0x03));
        assert_eq!(no_os_avx & mask_of(&["vaes", "vpclmulqdq", "avx2"]), 0);
        assert_eq!(
            no_os_avx & mask_of(&["gfni", "sha", "aes", "sse4.2"]),
            mask_of(&["gfni", "sha", "aes", "sse4.2"])
        );
    }

    #[test]
    fn guard_mask_matches_reference_decoder_for_random_cpuid_words() {
        let mut random_seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut following = move || {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            random_seed
        };
        let leaves = [0, 1, 6, 7, 0x10, 0xFFFF_FFFF];
        let ext_leaves = [
            0,
            0x8000_0000,
            0x8000_0001,
            0x8000_0008,
            0x7FFF_FFFF,
            0xFFFF_FFFF,
        ];
        let xcr0s = [0, 0x2, 0x6, 0x7, 0xE6, 0xE7, 0x1F, 0x2E7];
        for _ in 0..200_000 {
            let mut registers = [0u32; 8];
            registers
                .iter_mut()
                .for_each(|register| *register = following() as u32);
            let choice = following();
            registers[0] = if choice & 1 == 0 {
                leaves[(choice >> 8) as usize % leaves.len()]
            } else {
                registers[0]
            };
            registers[1] = if choice & 2 == 0 {
                ext_leaves[(choice >> 16) as usize % ext_leaves.len()]
            } else {
                registers[1]
            };
            if choice & 4 == 0 {
                registers[2] |= 0x1800_0000;
            }
            let xcr0 = if choice & 8 == 0 {
                xcr0s[(choice >> 24) as usize % xcr0s.len()]
            } else {
                following()
            };
            let reference = decode_cpuid_features(registers, xcr0);
            assert_eq!(
                have_from(registers, xcr0),
                reference,
                "regs {registers:08x?} xcr0 {xcr0:#x}"
            );
        }
    }

    #[test]
    fn guard_probe_on_this_host_matches_the_intrinsic_decoder() {
        let mut registers = [0xDEAD_BEEF_u32; 8];
        let xcr0 = unsafe { velo_cpu_guard_probe(registers.as_mut_ptr()) };
        let (intrinsic, intrinsic_xcr0) = intrinsic_regs();
        assert_eq!(registers, intrinsic);
        assert_eq!(xcr0, intrinsic_xcr0);
        assert_eq!(have_from(registers, xcr0), detect_host_features());
    }

    fn assert_names(missing: u64) {
        let expected = missing_features(RequiredIsa::Znver5, !missing).join(", ");
        let mut buffer = [0xAAu8; 512];
        let length = unsafe {
            velo_cpu_guard_names(buffer.as_mut_ptr(), missing, NAME_TABLE.as_ptr())
                .offset_from(buffer.as_ptr()) as usize
        };
        assert_eq!(
            &buffer[..length],
            expected.as_bytes(),
            "missing {missing:#011x}"
        );
        assert_eq!(buffer[length], 0);
    }

    #[test]
    fn guard_names_list_every_missing_feature_in_reference_order() {
        for low in 0..=0xFFFF_u64 {
            assert_names(low);
        }
        for high in 0..(1_u64 << (FEATURE_COUNT - 16)) {
            assert_names(high << 16);
            if high % 8 == 0 {
                assert_names((high << 16) | 0x8001);
            }
        }
        assert_names(RequiredIsa::Znver5.feature_mask());
        let mut random_seed = 0x2545_F491_4F6C_DD1D_u64;
        for _ in 0..100_000 {
            random_seed ^= random_seed << 13;
            random_seed ^= random_seed >> 7;
            random_seed ^= random_seed << 17;
            assert_names(random_seed & RequiredIsa::Znver5.feature_mask());
        }
    }

    #[test]
    fn required_masks_cover_exactly_each_builds_features() {
        for (index, &(name, ..)) in REFERENCE.iter().enumerate() {
            assert_eq!(FEATURE_NAMES[index], name);
        }
        assert_eq!(RequiredIsa::Generic.feature_mask(), 0);
        assert_eq!(RequiredIsa::X86_64V3.feature_mask(), v3_base());
        assert_eq!(
            RequiredIsa::AlderLake.feature_mask(),
            intel_alder_raptor_lake()
        );
        assert_eq!(
            RequiredIsa::Znver5.feature_mask(),
            (1_u64 << FEATURE_COUNT) - 1
        );
        for build in [
            RequiredIsa::X86_64V3,
            RequiredIsa::AlderLake,
            RequiredIsa::Znver5,
        ] {
            assert_eq!(
                missing_features(build, 0).len(),
                build.feature_mask().count_ones() as usize
            );
        }
        let v3 = RequiredIsa::X86_64V3.feature_mask();
        let alder = RequiredIsa::AlderLake.feature_mask();
        assert_eq!(alder & v3, v3);
        assert_eq!(RequiredIsa::Znver5.feature_mask() & alder, alder);
        assert!(RequiredIsa::Znver5.header().contains("AVX-512 / Zen 5"));
        assert!(
            RequiredIsa::AlderLake
                .header()
                .contains("velo-alderlake.exe")
        );
        assert!(RequiredIsa::X86_64V3.header().contains("AVX2/FMA/BMI2"));
    }

    const ZEN5_9800X3D_EAX: u32 = 0x00B4_0F40;
    const ZEN4_7800X3D_EAX: u32 = 0x00A6_0F12;
    const ALDER_LAKE_12900K_EAX: u32 = 0x0009_0672;

    fn zen5_regs() -> [u32; 8] {
        words(&names_of(zen5_ryzen_9000()))
    }

    fn alder_lake_regs() -> [u32; 8] {
        words(&names_of(intel_alder_raptor_lake()))
    }

    #[test]
    fn cpu_variant_names_znver5_only_for_amd_family_1ah_with_every_zen5_feature_and_os_state() {
        assert_eq!(family(ZEN5_9800X3D_EAX), 0x1A);
        assert_eq!(family(ZEN4_7800X3D_EAX), 0x19);
        assert_eq!(family(ALDER_LAKE_12900K_EAX), 6);

        let amd = b"AuthenticAMD";
        assert_eq!(
            variant_for(amd, ZEN5_9800X3D_EAX, &zen5_regs(), 0xE7),
            "znver5"
        );
        assert_eq!(
            variant_for(amd, ZEN5_9800X3D_EAX, &zen5_regs(), 0x07),
            "x86-64-v3"
        );
        assert_eq!(
            variant_for(amd, ZEN4_7800X3D_EAX, &zen5_regs(), 0xE7),
            "x86-64-v3"
        );

        for name in [
            "avx512vp2intersect",
            "avx512cd",
            "avx512bf16",
            "gfni",
            "sse4.2",
        ]
        .into_iter()
        .chain(ZEN4_AVX512_EXTENSIONS)
        {
            let registers = words(&names_of(zen5_ryzen_9000() & !mask_of(&[name])));
            assert_eq!(
                variant_for(amd, ZEN5_9800X3D_EAX, &registers, 0xE7),
                "x86-64-v3",
                "{name}"
            );
        }

        assert_eq!(
            variant_for(b"GenuineIntel", ZEN5_9800X3D_EAX, &zen5_regs(), 0xE7),
            "alderlake"
        );
        assert_eq!(
            variant_for(b"HygonGenuine", ZEN5_9800X3D_EAX, &zen5_regs(), 0xE7),
            "x86-64-v3"
        );
    }

    #[test]
    fn cpu_variant_names_alderlake_only_for_intel_with_every_alderlake_feature_on_v3() {
        let intel = b"GenuineIntel";
        assert_eq!(
            variant_for(intel, ALDER_LAKE_12900K_EAX, &alder_lake_regs(), 0x07),
            "alderlake"
        );
        assert_eq!(
            variant_for(
                b"AuthenticAMD",
                ALDER_LAKE_12900K_EAX,
                &alder_lake_regs(),
                0x07
            ),
            "x86-64-v3"
        );
        assert_eq!(
            variant_for(intel, ALDER_LAKE_12900K_EAX, &alder_lake_regs(), 0x03),
            "x86-64-v3"
        );

        for name in names_of(RequiredIsa::AlderLake.feature_mask()) {
            let registers = words(&names_of(intel_alder_raptor_lake() & !mask_of(&[name])));
            assert_eq!(
                variant_for(intel, ALDER_LAKE_12900K_EAX, &registers, 0x07),
                "x86-64-v3",
                "{name}"
            );
        }

        let mut no_leaf7 = alder_lake_regs();
        no_leaf7[0] = 6;
        assert_eq!(
            variant_for(intel, ALDER_LAKE_12900K_EAX, &no_leaf7, 0x07),
            "x86-64-v3"
        );
    }

    #[test]
    fn cpu_variant_on_this_host_matches_the_intrinsic_decoder() {
        use core::arch::x86_64::__cpuid;
        let host = detect_host_features();
        let leaf0 = __cpuid(0);
        let name = vendor(leaf0);
        let leaf1_eax = __cpuid(1).eax;
        let covers = |build: RequiredIsa| host & build.feature_mask() == build.feature_mask();
        let expected =
            if &name == b"AuthenticAMD" && family(leaf1_eax) >= 0x1A && covers(RequiredIsa::Znver5)
            {
                "znver5"
            } else if &name == b"GenuineIntel" && covers(RequiredIsa::AlderLake) {
                "alderlake"
            } else {
                "x86-64-v3"
            };
        assert_eq!(host_variant(), expected);
    }
}
