//! Media Foundation is the host's (`mfplat.dll` passes through), except for
//! the source resolver: the host's would fetch `http`, `rtsp` and other
//! URLs over the network, past `modules::net`. Titles get a proxy that
//! opens local files only, with paths on our virtual drives rewritten to
//! their host folders, and forwards everything else to the host's resolver.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::HashSet;
use std::ffi::c_void;
use std::mem;
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use super::files;
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleModule, hle_export};

const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_POINTER: HRESULT = 0x8000_4003_u32 as i32;
/// What Media Foundation answers for a URL scheme it has no handler for.
const UNSUPPORTED_SCHEME: HRESULT = 0xC00D_36C3_u32 as i32;

const IID_IUNKNOWN: [u8; 16] = guid(0x0000_0000, 0x0000, 0x0000, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
const IID_RESOLVER: [u8; 16] = guid(
    0xFBE5_A32D,
    0xA497,
    0x4B61,
    [0xBB, 0x85, 0x97, 0xB1, 0xA8, 0x48, 0xA6, 0xE3],
);

const fn guid(number: u32, this_number: u16, inner_number: u16, raw_bytes: [u8; 8]) -> [u8; 16] {
    let (left, right, c) = (
        number.to_le_bytes(),
        this_number.to_le_bytes(),
        inner_number.to_le_bytes(),
    );
    [
        left[0],
        left[1],
        left[2],
        left[3],
        right[0],
        right[1],
        c[0],
        c[1],
        raw_bytes[0],
        raw_bytes[1],
        raw_bytes[2],
        raw_bytes[3],
        raw_bytes[4],
        raw_bytes[5],
        raw_bytes[6],
        raw_bytes[7],
    ]
}

// The URL rule.

/// Where a resolver may read `url` from: `Ok` with the NUL-terminated
/// string to hand to the host, or `Err((scheme, host))` for anything that
/// is not a local file.
fn local(url: &[u16]) -> Result<Vec<u16>, (String, String)> {
    let contents = String::from_utf16_lossy(url);
    let drive = |text: &str| {
        let this_bytes = text.as_bytes();
        this_bytes.len() >= 2 && this_bytes[0].is_ascii_alphabetic() && this_bytes[1] == b':'
    };
    let host_of = |remainder: &str| {
        remainder
            .split(['/', '\\'])
            .next()
            .unwrap_or("")
            .to_string()
    };
    let file_path = if let Some(remainder) = contents.strip_prefix(r"\\?\") {
        if !drive(remainder) {
            return Err(("unc".into(), host_of(remainder.trim_start_matches("UNC\\"))));
        }
        contents.clone()
    } else if let Some(remainder) = contents
        .strip_prefix(r"\\")
        .or_else(|| contents.strip_prefix("//"))
    {
        return Err(("unc".into(), host_of(remainder)));
    } else if drive(&contents) {
        contents.clone()
    } else if let Some((scheme, remainder)) = contents.split_once(':').filter(|(s, _)| {
        s.len() > 1
            && s.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
    }) {
        let scheme = scheme.to_ascii_lowercase();
        let authority = remainder.strip_prefix("//");
        if scheme != "file" {
            return Err((scheme, authority.map(host_of).unwrap_or_default()));
        }
        let file_path = match authority {
            Some(remainder) => {
                let host = host_of(remainder);
                if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                    return Err((scheme, host));
                }
                &remainder[host.len()..]
            }
            None => remainder,
        };
        let file_path =
            percent_decode(file_path.trim_start_matches(['/', '\\'])).replace('/', "\\");
        if !drive(&file_path) {
            // A local file without a drive: the host resolves it as is.
            return Ok(with_nul(url));
        }
        file_path
    } else {
        // A relative path.
        return Ok(with_nul(url));
    };
    let wide: Vec<u16> = file_path.encode_utf16().collect();
    Ok(files::translate(&wide).unwrap_or_else(|| with_nul(&wide)))
}

fn with_nul(s: &[u16]) -> Vec<u16> {
    s.iter().copied().chain([0]).collect()
}

fn percent_decode(contents: &str) -> String {
    let raw_bytes = contents.as_bytes();
    let mut output = Vec::with_capacity(raw_bytes.len());
    let mut i = 0;
    while i < raw_bytes.len() {
        let hex = raw_bytes
            .get(i + 1..i + 3)
            .and_then(|byte| std::str::from_utf8(byte).ok());
        match (
            raw_bytes[i],
            hex.and_then(|this_hex| u8::from_str_radix(this_hex, 16).ok()),
        ) {
            (b'%', Some(v)) => {
                output.push(v);
                i += 3;
            }
            (c, _) => {
                output.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&output).into_owned()
}

/// The URL to give the host, or the refusal (logged once per scheme and
/// host).
fn checked(url: *const u16) -> Result<Vec<u16>, HRESULT> {
    if url.is_null() {
        return Err(E_POINTER);
    }
    // SAFETY: a NUL-terminated wide string from the title.
    let length = (0..)
        .take_while(|&index| unsafe { url.add(index).read() } != 0)
        .count();
    // SAFETY: as above, `len` characters before the NUL.
    let wide = unsafe { slice::from_raw_parts(url, length) };
    local(wide).map_err(|(scheme, host)| {
        static REFUSED: Mutex<Option<HashSet<(String, String)>>> = Mutex::new(None);
        let mut rejected = REFUSED.lock().unwrap_or_else(|error| error.into_inner());
        if rejected
            .get_or_insert_with(HashSet::new)
            .insert((scheme.clone(), host.clone()))
        {
            tracing::warn!(
                scheme,
                host,
                "media: refused a URL that is not a local file"
            );
        }
        UNSUPPORTED_SCHEME
    })
}

// The proxy resolver.

/// The host's resolver, called through its method table.
#[repr(C)]
struct Host {
    vtable: *const usize,
}

impl Host {
    /// Method `n` of the host object, typed by the caller.
    unsafe fn method<F: Copy>(host: *mut Host, number: usize) -> F {
        // SAFETY: the caller names the slot's real signature; `this` is the
        // host's live resolver.
        unsafe { mem::transmute_copy(&*(*host).vtable.add(number)) }
    }
}

#[repr(C)]
pub struct Resolver {
    vtable: &'static Methods,
    host: *mut Host,
    refs: AtomicU32,
}

type Unknown = *mut c_void;

#[repr(C)]
struct Methods {
    query_interface:
        extern "system" fn(*mut Resolver, *const [u8; 16], *mut *mut c_void) -> HRESULT,
    add_ref: extern "system" fn(*mut Resolver) -> u32,
    release: extern "system" fn(*mut Resolver) -> u32,
    create_from_url: extern "system" fn(
        *mut Resolver,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT,
    create_from_stream: extern "system" fn(
        *mut Resolver,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT,
    begin_from_url: extern "system" fn(
        *mut Resolver,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT,
    end_from_url: extern "system" fn(*mut Resolver, Unknown, *mut u32, *mut Unknown) -> HRESULT,
    begin_from_stream: extern "system" fn(
        *mut Resolver,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT,
    end_from_stream: extern "system" fn(*mut Resolver, Unknown, *mut u32, *mut Unknown) -> HRESULT,
    cancel: extern "system" fn(*mut Resolver, Unknown) -> HRESULT,
}

static METHODS: Methods = Methods {
    query_interface,
    add_ref,
    release,
    create_from_url,
    create_from_stream,
    begin_from_url,
    end_from_url,
    begin_from_stream,
    end_from_stream,
    cancel,
};

fn host(resolver: *mut Resolver) -> *mut Host {
    // SAFETY: title code calls methods on a proxy we made, alive until its
    // last release.
    unsafe { (*resolver).host }
}

/// Only the resolver's own interfaces: anything else could hand out the
/// host object unguarded.
extern "system" fn query_interface(
    resolver: *mut Resolver,
    interface_id: *const [u8; 16],
    output: *mut *mut c_void,
) -> HRESULT {
    if interface_id.is_null() || output.is_null() {
        return E_POINTER;
    }
    // SAFETY: checked non-null.
    let interface_id = unsafe { *interface_id };
    let located = interface_id == IID_IUNKNOWN || interface_id == IID_RESOLVER;
    // SAFETY: checked non-null.
    unsafe {
        output.write(if located {
            resolver.cast()
        } else {
            ptr::null_mut()
        })
    };
    if !located {
        return E_NOINTERFACE;
    }
    add_ref(resolver);
    S_OK
}

extern "system" fn add_ref(resolver: *mut Resolver) -> u32 {
    // SAFETY: as in `host`.
    unsafe { (*resolver).refs.fetch_add(1, Ordering::Relaxed) + 1 }
}

extern "system" fn release(resolver: *mut Resolver) -> u32 {
    // SAFETY: as in `host`.
    let left = unsafe { (*resolver).refs.fetch_sub(1, Ordering::AcqRel) } - 1;
    if left == 0 {
        // SAFETY: made by `MFCreateSourceResolver`; this was the last
        // reference, to the proxy and to the host object it holds.
        let proxy = unsafe { Box::from_raw(resolver) };
        // SAFETY: slot 2 is `Release`.
        let release: extern "system" fn(*mut Host) -> u32 = unsafe { Host::method(proxy.host, 2) };
        release(proxy.host);
    }
    left
}

extern "system" fn create_from_url(
    resolver: *mut Resolver,
    url: *const u16,
    flag_bits: u32,
    props: Unknown,
    category: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let url = match checked(url) {
        Ok(url) => url,
        Err(error) => {
            if !object.is_null() {
                // SAFETY: the title's out parameter.
                unsafe { object.write(ptr::null_mut()) };
            }
            return error;
        }
    };
    let host = host(resolver);
    // SAFETY: slot 3 is `CreateObjectFromURL`.
    let method_result: extern "system" fn(
        *mut Host,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 3) };
    method_result(host, url.as_ptr(), flag_bits, props, category, object)
}

extern "system" fn begin_from_url(
    resolver: *mut Resolver,
    url: *const u16,
    flag_bits: u32,
    props: Unknown,
    cookie: *mut Unknown,
    callback: Unknown,
    current_state: Unknown,
) -> HRESULT {
    let url = match checked(url) {
        Ok(url) => url,
        Err(error) => return error,
    };
    let host = host(resolver);
    // SAFETY: slot 5 is `BeginCreateObjectFromURL`.
    let method_result: extern "system" fn(
        *mut Host,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 5) };
    method_result(
        host,
        url.as_ptr(),
        flag_bits,
        props,
        cookie,
        callback,
        current_state,
    )
}

extern "system" fn create_from_stream(
    resolver: *mut Resolver,
    stream: Unknown,
    url: *const u16,
    flag_bits: u32,
    props: Unknown,
    category: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(resolver);
    // SAFETY: slot 4 is `CreateObjectFromByteStream`; the URL is only a
    // hint for picking a handler.
    let method_result: extern "system" fn(
        *mut Host,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut u32,
        *mut Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 4) };
    method_result(host, stream, url, flag_bits, props, category, object)
}

extern "system" fn end_from_url(
    resolver: *mut Resolver,
    result: Unknown,
    category: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(resolver);
    // SAFETY: slot 6 is `EndCreateObjectFromURL`.
    let method_result: extern "system" fn(*mut Host, Unknown, *mut u32, *mut Unknown) -> HRESULT =
        unsafe { Host::method(host, 6) };
    method_result(host, result, category, object)
}

#[allow(clippy::too_many_arguments)]
extern "system" fn begin_from_stream(
    resolver: *mut Resolver,
    stream: Unknown,
    url: *const u16,
    flag_bits: u32,
    props: Unknown,
    cookie: *mut Unknown,
    callback: Unknown,
    current_state: Unknown,
) -> HRESULT {
    let host = host(resolver);
    // SAFETY: slot 7 is `BeginCreateObjectFromByteStream`.
    let method_result: extern "system" fn(
        *mut Host,
        Unknown,
        *const u16,
        u32,
        Unknown,
        *mut Unknown,
        Unknown,
        Unknown,
    ) -> HRESULT = unsafe { Host::method(host, 7) };
    method_result(
        host,
        stream,
        url,
        flag_bits,
        props,
        cookie,
        callback,
        current_state,
    )
}

extern "system" fn end_from_stream(
    resolver: *mut Resolver,
    result: Unknown,
    category: *mut u32,
    object: *mut Unknown,
) -> HRESULT {
    let host = host(resolver);
    // SAFETY: slot 8 is `EndCreateObjectFromByteStream`.
    let method_result: extern "system" fn(*mut Host, Unknown, *mut u32, *mut Unknown) -> HRESULT =
        unsafe { Host::method(host, 8) };
    method_result(host, result, category, object)
}

extern "system" fn cancel(resolver: *mut Resolver, cookie: Unknown) -> HRESULT {
    let host = host(resolver);
    // SAFETY: slot 9 is `CancelObjectCreation`.
    let method_result: extern "system" fn(*mut Host, Unknown) -> HRESULT =
        unsafe { Host::method(host, 9) };
    method_result(host, cookie)
}

/// The host's resolver behind our proxy.
pub extern "system" fn MFCreateSourceResolver(resolver: *mut *mut Resolver) -> HRESULT {
    if resolver.is_null() {
        return E_POINTER;
    }
    static CREATE: OnceLock<Option<usize>> = OnceLock::new();
    let Some(create) =
        *CREATE.get_or_init(|| crate::host::function("mfplat.dll", "MFCreateSourceResolver"))
    else {
        return UNSUPPORTED_SCHEME;
    };
    // SAFETY: the host's `MFCreateSourceResolver(IMFSourceResolver**)`.
    let create: extern "system" fn(*mut *mut Host) -> HRESULT = unsafe { mem::transmute(create) };
    let mut host = ptr::null_mut();
    let status_code = create(&mut host);
    if status_code < 0 || host.is_null() {
        return status_code;
    }
    let proxy = Box::new(Resolver {
        vtable: &METHODS,
        host,
        refs: AtomicU32::new(1),
    });
    // SAFETY: checked non-null.
    unsafe { resolver.write(Box::into_raw(proxy)) };
    S_OK
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "media",
        dlls: &["mfplat.dll"],
        exports: vec![hle_export!(MFCreateSourceResolver)],
    }
}
