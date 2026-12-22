/* Guarded calls into the game: a fault (access violation, illegal instruction, ...) in game code
 * or in a read of game memory comes back as its exception code instead of ending the process.
 * Rust cannot catch Windows structured exceptions itself, so these few lines are C (MSVC __try).
 * Each guard wraps only the game call or the copy: no Rust frames sit between __try and the fault. */
#include <windows.h>
#include <string.h>

typedef struct {
    unsigned long long *args;
    unsigned long long *ret;
    int argc;
    int retc;
} velo_weather_native_ctx;

typedef void (*velo_weather_handler)(velo_weather_native_ctx *);

static int caught(unsigned long code, int *out) {
    *out = (int)code;
    return EXCEPTION_EXECUTE_HANDLER;
}

/* Calls a script command's handler. 0, or the exception code it raised. */
int velo_weather_call_native(void *handler, velo_weather_native_ctx *ctx) {
    int code = 0;
    __try {
        ((velo_weather_handler)handler)(ctx);
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

static __declspec(noinline) void copy_bytes(unsigned char *dst, const volatile unsigned char *src, size_t n) {
    for (size_t i = 0; i < n; i++) {
        dst[i] = src[i];
    }
}

/* Copies n bytes from game memory. 0, or the exception code (the destination is then zeroed). */
int velo_weather_read(void *dst, const void *src, size_t n) {
    int code = 0;
    __try {
        copy_bytes((unsigned char *)dst, (const volatile unsigned char *)src, n);
    } __except (caught(GetExceptionCode(), &code)) {
        memset(dst, 0, n);
    }
    return code;
}

/* i32 Weather_GetTypeIndexFromHash(u32 hash). */
int velo_weather_call_i32_u32(void *fn, unsigned int a, int *out) {
    int code = 0;
    __try {
        *out = ((int (*)(unsigned int))fn)(a);
    } __except (caught(GetExceptionCode(), &code)) {
        *out = -1;
    }
    return code;
}

/* void Weather_ResetForcedTransition(u8). */
int velo_weather_call_void_u8(void *fn, unsigned char a) {
    int code = 0;
    __try {
        ((void (*)(unsigned char))fn)(a);
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

/* void Weather_SetNowPersist(u32 index, u8 flags). */
int velo_weather_call_void_u32_u8(void *fn, unsigned int a, unsigned char b) {
    int code = 0;
    __try {
        ((void (*)(unsigned int, unsigned char))fn)(a, b);
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}

/* void Weather_ClearPersist(). */
int velo_weather_call_void(void *fn) {
    int code = 0;
    __try {
        ((void (*)(void))fn)();
    } __except (caught(GetExceptionCode(), &code)) {
    }
    return code;
}
