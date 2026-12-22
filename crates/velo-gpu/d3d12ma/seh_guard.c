// Structured Exception Handling (SEH) guard around host D3D12 shader compiler
// calls (`Create*PipelineState`). Compiled as plain C so MSVC table-based SEH
// (`__try`/`__except`) does not conflict with C++ exception handling (`/EHsc`).
#include <stdint.h>
#include <windows.h>

typedef struct VeloSehFault {
    uint32_t code;
    uint32_t access_kind;
    uint64_t address;
    uint64_t access_address;
} VeloSehFault;

static int is_compiler_fault(unsigned int code) {
    switch (code) {
        case EXCEPTION_ACCESS_VIOLATION:
        case EXCEPTION_IN_PAGE_ERROR:
        case EXCEPTION_ILLEGAL_INSTRUCTION:
        case EXCEPTION_PRIV_INSTRUCTION:
        case EXCEPTION_INT_DIVIDE_BY_ZERO:
        case EXCEPTION_ARRAY_BOUNDS_EXCEEDED:
        case EXCEPTION_DATATYPE_MISALIGNMENT:
        case 0xE06D7363u: // Uncaught MSVC C++ exception escaping the driver
            return 1;
        default:
            return 0;
    }
}

static int filter_seh(unsigned int code, PEXCEPTION_POINTERS ep, VeloSehFault* out) {
    if (!is_compiler_fault(code)) {
        return EXCEPTION_CONTINUE_SEARCH;
    }
    if (out) {
        out->code = code;
        out->address = (ep && ep->ExceptionRecord)
            ? (uint64_t)(uintptr_t)ep->ExceptionRecord->ExceptionAddress
            : 0;
        if ((code == EXCEPTION_ACCESS_VIOLATION || code == EXCEPTION_IN_PAGE_ERROR)
            && ep && ep->ExceptionRecord && ep->ExceptionRecord->NumberParameters >= 2) {
            out->access_kind = (uint32_t)ep->ExceptionRecord->ExceptionInformation[0];
            out->access_address = (uint64_t)ep->ExceptionRecord->ExceptionInformation[1];
        } else {
            out->access_kind = 0;
            out->access_address = 0;
        }
    }
    return EXCEPTION_EXECUTE_HANDLER;
}

// Invokes `fn(ctx)` inside an SEH frame. Returns 1 on normal return, 0 if a
// driver compiler fault was caught (filling `*fault`).
int velo_seh_call(void (*fn)(void*), void* ctx, VeloSehFault* fault) {
#if defined(_MSC_VER)
    __try {
        fn(ctx);
        return 1;
    } __except (filter_seh(GetExceptionCode(), GetExceptionInformation(), fault)) {
        return 0;
    }
#else
    (void)filter_seh;
    (void)fault;
    fn(ctx);
    return 1;
#endif
}
