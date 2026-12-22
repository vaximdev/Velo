//! The DXIL validator in `dxil.dll` (`IDxcValidator`), for the offline
//! batch. Translated shaders do not need it: they carry the
//! container hash we compute (`container::hash`).
//!
//! The DLL is found at `VELO_DXIL` if set, else the newest Windows SDK's
//! `bin\<version>\x64\dxil.dll`, else wherever `LoadLibrary` finds it.

use std::env;
use std::ffi::c_void;
use std::fs;
use std::mem;
use std::path::PathBuf;
use std::ptr;
use std::slice;

#[cfg(windows)]
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type Hresult = i32;

#[cfg(windows)]
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

#[cfg(windows)]
const CLSID_DXC_VALIDATOR: Guid = Guid(
    0x8ca3_e215,
    0xf728,
    0x4cf3,
    [0x8c, 0xdd, 0x88, 0xaf, 0x91, 0x75, 0x87, 0xa1],
);
#[cfg(windows)]
const IID_IDXC_VALIDATOR: Guid = Guid(
    0xa6e8_2bd2,
    0x1fd7,
    0x4826,
    [0x98, 0x11, 0x28, 0x57, 0xe7, 0x97, 0xf4, 0x9a],
);
/// `DxcValidatorFlags_InPlaceEdit`: sign the container we pass.
const IN_PLACE_EDIT: u32 = 1;

#[cfg(windows)]
type CreateInstance =
    unsafe extern "system" fn(*const Guid, *const Guid, *mut *mut c_void) -> Hresult;

/// COM object: a pointer to a table of method pointers.
type Object = *mut *const usize;

unsafe fn method<F: Copy>(object: Object, slot: usize) -> F {
    // SAFETY: the caller names a slot of the object's interface.
    unsafe { mem::transmute_copy(&*(*object).add(slot)) }
}

unsafe fn release(object: Object) {
    if !object.is_null() {
        // SAFETY: slot 2 of every COM interface is Release.
        unsafe { method::<unsafe extern "system" fn(Object) -> u32>(object, 2)(object) };
    }
}

/// An `IDxcBlob` over our bytes: QueryInterface, AddRef, Release,
/// GetBufferPointer, GetBufferSize. Lives on the caller's stack.
#[repr(C)]
struct Blob {
    vtable: *const BlobVtable,
    data: *mut u8,
    len: usize,
}

/// IUnknown and IDxcBlob, as raw GUID bytes.
const IUNKNOWN: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0xc0, 0, 0, 0, 0, 0, 0, 0x46];
const IDXC_BLOB: [u8; 16] = [
    0x08, 0xfb, 0xa5, 0x8b, 0x95, 0x51, 0xe2, 0x40, 0xac, 0x58, 0x0d, 0x98, 0x9c, 0x3a, 0x01, 0x02,
];

unsafe extern "system" fn blob_qi(
    blob: *mut Blob,
    interface_id: *const [u8; 16],
    output: *mut *mut c_void,
) -> Hresult {
    // SAFETY: the validator passes valid pointers.
    unsafe {
        if *interface_id == IUNKNOWN || *interface_id == IDXC_BLOB {
            *output = blob.cast();
            0
        } else {
            *output = ptr::null_mut();
            0x8000_4002_u32 as i32 // E_NOINTERFACE
        }
    }
}
unsafe extern "system" fn blob_ref(_: *mut Blob) -> u32 {
    1
}
unsafe extern "system" fn blob_ptr(blob: *mut Blob) -> *mut u8 {
    // SAFETY: `this` is our blob.
    unsafe { (*blob).data }
}
unsafe extern "system" fn blob_len(blob: *mut Blob) -> usize {
    // SAFETY: `this` is our blob.
    unsafe { (*blob).len }
}

#[repr(C)]
struct BlobVtable {
    qi: unsafe extern "system" fn(*mut Blob, *const [u8; 16], *mut *mut c_void) -> Hresult,
    add_ref: unsafe extern "system" fn(*mut Blob) -> u32,
    release: unsafe extern "system" fn(*mut Blob) -> u32,
    ptr: unsafe extern "system" fn(*mut Blob) -> *mut u8,
    len: unsafe extern "system" fn(*mut Blob) -> usize,
}

static BLOB_VTABLE: BlobVtable = BlobVtable {
    qi: blob_qi,
    add_ref: blob_ref,
    release: blob_ref,
    ptr: blob_ptr,
    len: blob_len,
};

pub struct Validator {
    object: Object,
}

// SAFETY: the validator object is free-threaded (DXC's validator has no
// thread affinity); calls are serialised by `&mut self`.
unsafe impl Send for Validator {}

impl Validator {
    /// Where `dxil.dll` is looked for.
    pub fn default_path() -> Option<PathBuf> {
        if let Some(p) = env::var_os("VELO_DXIL") {
            return Some(p.into());
        }
        let kits = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
        let mut versions: Vec<PathBuf> = fs::read_dir(&kits)
            .ok()?
            .filter_map(Result::ok)
            .map(|item| item.path().join(r"x64\dxil.dll"))
            .filter(|item| item.exists())
            .collect();
        versions.sort();
        versions.pop()
    }

    /// The COM validator requires a Windows loader. Host corpus tests
    /// on Linux validate the resulting containers separately with dxv.
    #[cfg(not(windows))]
    pub fn load(_path: Option<&std::path::Path>) -> Result<Self, String> {
        Err("dxil.dll validation requires Windows".into())
    }

    /// Loads `path`'s validator (or `dxil.dll` from the DLL search path).
    #[cfg(windows)]
    pub fn load(file_path: Option<&std::path::Path>) -> Result<Self, String> {
        let name: Vec<u16> = file_path
            .map_or_else(
                || "dxil.dll".into(),
                |this_file_path| this_file_path.as_os_str().to_owned(),
            )
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();
        // SAFETY: plain Win32 calls with a NUL-terminated name.
        unsafe {
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return Err(format!("cannot load {}", String::from_utf16_lossy(&name)));
            }
            let create = GetProcAddress(module, c"DxcCreateInstance".as_ptr().cast())
                .ok_or("dxil.dll lacks DxcCreateInstance")?;
            let create: CreateInstance = mem::transmute(create);
            let mut object = ptr::null_mut();
            let status_code = create(&CLSID_DXC_VALIDATOR, &IID_IDXC_VALIDATOR, &mut object);
            if status_code < 0 || object.is_null() {
                return Err(format!(
                    "DxcCreateInstance(validator) failed: {status_code:#x}"
                ));
            }
            Ok(Validator {
                object: object.cast(),
            })
        }
    }

    /// Validates `container` and signs it in place; the error text if it
    /// is rejected.
    pub fn validate(&mut self, container: &mut [u8]) -> Result<(), String> {
        let mut blob = Blob {
            vtable: &BLOB_VTABLE,
            data: container.as_mut_ptr(),
            len: container.len(),
        };
        // SAFETY: IDxcValidator::Validate (slot 3) with our blob; then
        // IDxcOperationResult GetStatus (3) and GetErrorBuffer (5), and
        // IDxcBlob GetBufferPointer (3) / GetBufferSize (4).
        unsafe {
            let mut result: Object = ptr::null_mut();
            let validate: unsafe extern "system" fn(
                Object,
                *mut Blob,
                u32,
                *mut Object,
            ) -> Hresult = method(self.object, 3);
            let status_code = validate(self.object, &mut blob, IN_PLACE_EDIT, &mut result);
            if status_code < 0 || result.is_null() {
                return Err(format!("Validate failed: {status_code:#x}"));
            }
            let mut status = 0;
            let get_status: unsafe extern "system" fn(Object, *mut Hresult) -> Hresult =
                method(result, 3);
            get_status(result, &mut status);
            let mut contents = String::new();
            if status < 0 {
                let mut errors: Object = ptr::null_mut();
                let get_errors: unsafe extern "system" fn(Object, *mut Object) -> Hresult =
                    method(result, 5);
                if get_errors(result, &mut errors) >= 0 && !errors.is_null() {
                    let pointer: unsafe extern "system" fn(Object) -> *const u8 = method(errors, 3);
                    let length: unsafe extern "system" fn(Object) -> usize = method(errors, 4);
                    let raw_bytes = slice::from_raw_parts(pointer(errors), length(errors));
                    contents = String::from_utf8_lossy(raw_bytes)
                        .trim_end_matches('\0')
                        .trim()
                        .into();
                    release(errors);
                }
                if contents.is_empty() {
                    contents = format!("rejected ({status:#x})");
                }
            }
            release(result);
            if status < 0 { Err(contents) } else { Ok(()) }
        }
    }
}

impl Drop for Validator {
    fn drop(&mut self) {
        // SAFETY: we own one reference.
        unsafe { release(self.object) };
    }
}
