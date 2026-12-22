//! System dialogs a title opens (XGameUi). A profile card has nothing to
//! show and closes at once. Text entry opens a small host dialog (title,
//! description, default text, the length limit) on a thread of its own and
//! completes the call with what the user typed, or as cancelled (`E_ABORT`)
//! when the dialog is dismissed or cannot open.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::achievements;
use std::ffi::{c_char, c_void};
use std::ptr;
use velo_gpu::overlay::ingame;

use super::xasync::{self, AsyncBlock, E_ABORT};
use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};

pub const PROVIDER: Guid = Guid::new(
    0xdfcd_4649,
    0x4ff8,
    0x4043,
    [0xba, 0x07, 0x35, 0xd6, 0x07, 0xdf, 0x98, 0xb0],
);
/// As the title (2026) asks for it; the slots it calls (0x38,
/// 0x40, 0x88-0x98) take the public API's arguments in the 2020 order.
pub const IID_2026: Guid = Guid::new(
    0xeaf6_69df,
    0x5542,
    0x4590,
    [0x99, 0xa3, 0x8d, 0xc0, 0x61, 0xf8, 0x37, 0xcc],
);

pub static OBJECT: Object = Object::new("game ui", &VTABLE);
pub const INTERFACES: &[Interface] = &[(PROVIDER, IID_2026, &OBJECT)];

type This = *const Object;

static PROFILE: u8 = 0;
static ACHIEVEMENTS: u8 = 0;
static TEXT: u8 = 0;

extern "system" fn profile_card_async(
    _: This,
    block: *mut AsyncBlock,
    _user: *const c_void,
    xuid: u64,
) -> HRESULT {
    tracing::debug!(xuid, "profile card: nothing to show");
    xasync::finished(block, (&raw const PROFILE).cast(), S_OK)
}
extern "system" fn profile_card_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = ptr::null_mut();
    xasync::XAsyncGetResult(block, (&raw const PROFILE).cast(), 0, none, none.cast())
}

extern "system" fn achievements_async(
    _: This,
    block: *mut AsyncBlock,
    _user: *const c_void,
    title_id: u32,
) -> HRESULT {
    tracing::debug!(
        title_id,
        "XGameUiShowAchievementsAsync: opening achievements tab"
    );
    if achievements::config().enabled {
        ingame::request_open_achievements();
    }
    xasync::finished(block, (&raw const ACHIEVEMENTS).cast(), S_OK)
}

extern "system" fn achievements_result(_: This, block: *mut AsyncBlock) -> HRESULT {
    let none = ptr::null_mut();
    xasync::XAsyncGetResult(
        block,
        (&raw const ACHIEVEMENTS).cast(),
        0,
        none,
        none.cast(),
    )
}

/// The title treats `E_ABORT` as cancelled and goes on; any
/// other failure as an error.
extern "system" fn text_entry_async(
    _: This,
    block: *mut AsyncBlock,
    title: *const c_char,
    description: *const c_char,
    default: *const c_char,
    _scope: u32,
    max_length: u32,
) -> HRESULT {
    let [title, description, default] =
        [title, description, default].map(|item| text(item).unwrap_or_default());
    tracing::debug!(title, description, max_length, "text entry: asked");
    xasync::pending_with(block, (&raw const TEXT).cast(), move || {
        match dialog::ask(&title, &description, &default, max_length) {
            Some(typed) => {
                tracing::debug!(length = typed.chars().count(), "text entry: done");
                let mut raw_bytes = limit(&typed, max_length).into_bytes();
                raw_bytes.push(0);
                Ok(raw_bytes)
            }
            None => {
                tracing::debug!("text entry: cancelled");
                Err(E_ABORT)
            }
        }
    })
}
/// Bytes of the result, its NUL included.
extern "system" fn text_entry_size(_: This, block: *mut AsyncBlock, output: *mut u32) -> HRESULT {
    let mut size = 0;
    let status_code = xasync::XAsyncGetResultSize(block, &mut size);
    if status_code < 0 {
        return status_code;
    }
    put(output, size as u32)
}
extern "system" fn text_entry_result(
    _: This,
    block: *mut AsyncBlock,
    size: u32,
    buffer: *mut c_char,
    consumed: *mut u32,
) -> HRESULT {
    let mut stored = 0;
    let identity = (&raw const TEXT).cast();
    let status_code =
        xasync::XAsyncGetResult(block, identity, size as usize, buffer.cast(), &mut stored);
    if status_code < 0 || consumed.is_null() {
        return status_code;
    }
    put(consumed, stored as u32)
}

/// At most `max` characters (0: no limit).
fn limit(typed: &str, maximum: u32) -> String {
    match maximum {
        0 => typed.to_owned(),
        maximum => typed.chars().take(maximum as usize).collect(),
    }
}

mod dialog {
    use std::ptr;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, DLGTEMPLATE};

    const EDIT: i32 = 100;
    // Edit control messages (the controls headers).
    const EM_SETSEL: u32 = 0xb1;
    const EM_LIMITTEXT: u32 = 0xc5;

    /// The dialog's state, behind its user data while it runs.
    pub(super) struct Entry {
        max: u32,
        typed: Option<String>,
    }

    /// The description, an edit box with the default text, OK and Cancel,
    /// from an in-memory template (dialog units, the system font); Enter
    /// accepts, Esc cancels; `None` if dismissed.
    pub(super) fn ask(
        title: &str,
        description: &str,
        default: &str,
        maximum: u32,
    ) -> Option<String> {
        let mut t: Vec<u16> = Vec::new();
        fn dword(t: &mut Vec<u16>, number: u32) {
            t.extend([number as u16, (number >> 16) as u16]);
        }
        fn text(t: &mut Vec<u16>, this_text: &str) {
            t.extend(this_text.encode_utf16().filter(|&this_item| this_item != 0));
            t.push(0);
        }
        let style = wm::WS_POPUP | wm::WS_CAPTION | wm::WS_SYSMENU;
        let flag_bits = (wm::DS_MODALFRAME | wm::DS_CENTER | wm::DS_SETFOREGROUND) as u32;
        dword(&mut t, style | flag_bits);
        dword(&mut t, wm::WS_EX_TOPMOST);
        t.extend([4, 0, 0, 240, 62, 0, 0]); // items, x, y, cx, cy, no menu, default class
        text(&mut t, title);
        let mut item = |style: u32, area: [u16; 4], identifier: u16, class: u16, caption: &str| {
            if t.len() % 2 == 1 {
                t.push(0); // items start on a DWORD
            }
            dword(&mut t, wm::WS_CHILD | wm::WS_VISIBLE | style);
            dword(&mut t, 0);
            t.extend(area);
            t.extend([identifier, 0xffff, class]);
            text(&mut t, caption);
            t.push(0); // no creation data
        };
        let (button, edit, label) = (0x80, 0x81, 0x82);
        let tab = wm::WS_TABSTOP;
        item(0, [7, 7, 226, 10], 0xffff, label, description);
        let edit_style = wm::WS_BORDER | tab | wm::ES_AUTOHSCROLL as u32;
        item(edit_style, [7, 20, 226, 12], EDIT as u16, edit, default);
        let succeeded = wm::BS_DEFPUSHBUTTON as u32 | tab;
        item(succeeded, [129, 40, 50, 14], wm::IDOK as u16, button, "OK");
        let cancel = wm::BS_PUSHBUTTON as u32 | tab;
        item(
            cancel,
            [183, 40, 50, 14],
            wm::IDCANCEL as u16,
            button,
            "Cancel",
        );
        // The template must start on a DWORD.
        let template: Vec<u32> = t
            .chunks(2)
            .map(|chunk| u32::from(chunk[0]) | u32::from(chunk.get(1).copied().unwrap_or(0)) << 16)
            .collect();
        let mut record = Entry {
            max: maximum,
            typed: None,
        };
        // SAFETY: a complete template and our dialog procedure; `entry`
        // outlives the modal dialog.
        unsafe {
            wm::DialogBoxIndirectParamW(
                GetModuleHandleW(ptr::null()),
                template.as_ptr().cast::<DLGTEMPLATE>(),
                ptr::null_mut(),
                Some(procedure),
                (&raw mut record) as LPARAM,
            );
        }
        record.typed
    }

    /// Computes the UTF-16 buffer length (including NUL) from `GetWindowTextLengthW`,
    /// safely handling negative error returns without `usize` wrap-around.
    pub(super) fn text_buffer_len(raw_length: i32) -> usize {
        usize::try_from(raw_length).unwrap_or(0).saturating_add(1)
    }

    /// Decodes UTF-16 dialog text returned by `GetWindowTextW`, clamping negative
    /// or out-of-bounds counts to `buffer.len()`.
    pub(super) fn decode_dialog_text(buffer: &[u16], copied: i32) -> String {
        let length = usize::try_from(copied).unwrap_or(0).min(buffer.len());
        String::from_utf16_lossy(&buffer[..length])
    }

    /// Converts a `GWLP_USERDATA` integer back to a non-null `Entry` pointer.
    pub(super) fn entry_ptr(user_data: isize) -> Option<*mut Entry> {
        let pointer = user_data as *mut Entry;
        (!pointer.is_null()).then_some(pointer)
    }

    extern "system" fn procedure(
        dialog: HWND,
        notice: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> isize {
        // SAFETY: our dialog; its user data is the `Entry` from `ask`,
        // stored at WM_INITDIALOG.
        unsafe {
            let edit = wm::GetDlgItem(dialog, EDIT);
            match notice {
                wm::WM_INITDIALOG => {
                    wm::SetWindowLongPtrW(dialog, wm::GWLP_USERDATA, lparam);
                    if let Some(pointer) = entry_ptr(lparam) {
                        let record = &*pointer;
                        if !edit.is_null() {
                            wm::SendMessageW(edit, EM_LIMITTEXT, record.max as WPARAM, 0);
                            wm::SendMessageW(edit, EM_SETSEL, 0, -1);
                            SetFocus(edit);
                        }
                    }
                    0 // focus set here
                }
                wm::WM_COMMAND => {
                    match (wparam & 0xffff) as i32 {
                        wm::IDOK => {
                            if let Some(pointer) =
                                entry_ptr(wm::GetWindowLongPtrW(dialog, wm::GWLP_USERDATA))
                                && !edit.is_null()
                            {
                                let mut buffer =
                                    vec![0u16; text_buffer_len(wm::GetWindowTextLengthW(edit))];
                                let limit = i32::try_from(buffer.len()).unwrap_or(i32::MAX);
                                let n = wm::GetWindowTextW(edit, buffer.as_mut_ptr(), limit);
                                (*pointer).typed = Some(decode_dialog_text(&buffer, n));
                            }
                            wm::EndDialog(dialog, 1);
                        }
                        wm::IDCANCEL => {
                            wm::EndDialog(dialog, 0);
                        }
                        _ => return 0,
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}

static VTABLE: Methods<20> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),        // 0x18 message dialog
    missing::<4> as *const (),        // 0x20
    missing::<5> as *const (),        // 0x28 send invite
    missing::<6> as *const (),        // 0x30
    profile_card_async as *const (),  // 0x38
    profile_card_result as *const (), // 0x40
    achievements_async as *const (),  // 0x48 achievements
    achievements_result as *const (), // 0x50
    missing::<11> as *const (),       // 0x58 player picker
    missing::<12> as *const (),       // 0x60
    missing::<13> as *const (),       // 0x68
    missing::<14> as *const (),       // 0x70 error dialog
    missing::<15> as *const (),       // 0x78
    missing::<16> as *const (),       // 0x80 notification position
    text_entry_async as *const (),    // 0x88
    text_entry_size as *const (),     // 0x90
    text_entry_result as *const (),   // 0x98
]);
