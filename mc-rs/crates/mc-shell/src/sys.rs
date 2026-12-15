//! Every `unsafe` call of the crate (Windows only; the crate root denies `unsafe_code` elsewhere).
//!
//! The message box, the folder picker, COM and the foreground permission use the `windows`
//! crate's bindings. The registry, standard-handle and DNS client functions are imported here
//! with that crate's own `link!` macro (the raw-dylib import every one of its bindings uses):
//! their binding modules are `windows` features no other crate of the client enables, and a new
//! feature would rebuild `windows` and everything above it (wgpu, cpal, the renderer) for every
//! build of the client. Their declarations are the documented Win32 signatures, with the
//! registry key handle as a pointer-sized integer and the DNS record list as an untyped pointer;
//! the part of `DNS_RECORDW` that is read is declared below.
#![allow(unsafe_code)]

use std::ffi::{c_void, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::os::windows::io::{AsRawHandle as _, IntoRawHandle as _};
use std::path::PathBuf;

use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, MessageBoxW, IDOK, IDYES, MB_ICONERROR, MB_ICONINFORMATION,
    MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MB_SETFOREGROUND, MB_YESNO,
};

use crate::dialog::{Answer, Buttons, Icon};
use crate::dns::SrvRecord;
use crate::stdio::{Stream, Target};

/// A registry key handle (`HKEY`).
type Hkey = isize;
/// `HKEY_CURRENT_USER`: the predefined handle `0x80000001`, sign-extended as Windows defines it.
const HKEY_CURRENT_USER: Hkey = 0x8000_0001_u32 as i32 as isize;
const KEY_SET_VALUE: u32 = 0x0002;
const REG_SZ: u32 = 1;
const RRF_RT_REG_SZ: u32 = 0x0000_0002;
const ERROR_SUCCESS: u32 = 0;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_MORE_DATA: u32 = 234;
/// The longest registry string read (bytes): far above any folder path or version.
const MAX_REGISTRY_STRING_BYTES: u32 = 64 * 1024;
/// `STD_OUTPUT_HANDLE` and `STD_ERROR_HANDLE`: `(DWORD)-11` and `(DWORD)-12`.
const STD_OUTPUT_HANDLE: u32 = -11_i32 as u32;
const STD_ERROR_HANDLE: u32 = -12_i32 as u32;
/// `DNS_TYPE_SRV`.
const DNS_TYPE_SRV: u16 = 33;
/// `DNS_QUERY_TREAT_AS_FQDN`, on top of `DNS_QUERY_STANDARD` (0): the name is asked for as given,
/// with none of the network's DNS suffixes appended.
const DNS_QUERY_TREAT_AS_FQDN: u32 = 0x0000_1000;
/// `DnsFreeRecordList`: `DnsFree` releases the whole list, its strings included.
const DNS_FREE_RECORD_LIST: i32 = 1;
/// A record's section, the low two bits of its `Flags`: `DnsSectionAuthority` and
/// `DnsSectionAddtional` (so spelled) are outside the answer.
const DNS_SECTION_MASK: u32 = 0x3;
const DNS_SECTION_AUTHORITY: u32 = 2;
const DNS_SECTION_ADDITIONAL: u32 = 3;

windows::core::link!("advapi32.dll" "system" fn RegGetValueW(
    hkey: isize, lpsubkey: *const u16, lpvalue: *const u16, dwflags: u32, pdwtype: *mut u32,
    pvdata: *mut c_void, pcbdata: *mut u32) -> u32);
windows::core::link!("advapi32.dll" "system" fn RegOpenKeyExW(
    hkey: isize, lpsubkey: *const u16, uloptions: u32, samdesired: u32, phkresult: *mut isize)
    -> u32);
windows::core::link!("advapi32.dll" "system" fn RegSetValueExW(
    hkey: isize, lpvaluename: *const u16, reserved: u32, dwtype: u32, lpdata: *const u8,
    cbdata: u32) -> u32);
windows::core::link!("advapi32.dll" "system" fn RegCloseKey(hkey: isize) -> u32);
windows::core::link!("kernel32.dll" "system" fn SetStdHandle(
    nstdhandle: u32, hhandle: *mut c_void) -> i32);
windows::core::link!("kernel32.dll" "system" fn GetStdHandle(nstdhandle: u32) -> *mut c_void);
windows::core::link!("kernel32.dll" "system" fn GetFileType(hfile: *mut c_void) -> u32);
windows::core::link!("kernel32.dll" "system" fn GetFileInformationByHandle(
    hfile: *mut c_void, lpfileinformation: *mut ByHandleFileInformation) -> i32);
windows::core::link!("kernel32.dll" "system" fn GetFinalPathNameByHandleW(
    hfile: *mut c_void, lpszfilepath: *mut u16, cchfilepath: u32, dwflags: u32) -> u32);
windows::core::link!("dnsapi.dll" "system" fn DnsQuery_W(
    pszname: *const u16, wtype: u16, options: u32, pextra: *mut c_void,
    ppqueryresults: *mut *mut c_void, preserved: *mut *mut c_void) -> i32);
windows::core::link!("dnsapi.dll" "system" fn DnsFree(pdata: *mut c_void, freetype: i32));

/// The fields every `DNS_RECORDW` begins with, whatever its type.
#[repr(C)]
struct DnsRecordHeader {
    /// `pNext`: the next record of the list, or null.
    next: *const DnsRecordHeader,
    _name: *const u16,
    /// `wType`.
    record_type: u16,
    _data_length: u16,
    /// `Flags`: the record's section in the low two bits.
    flags: u32,
    _ttl: u32,
    _reserved: u32,
}

/// `DNS_SRV_DATAW`.
#[repr(C)]
struct DnsSrvData {
    /// `pNameTarget`.
    target: *const u16,
    priority: u16,
    weight: u16,
    port: u16,
    _pad: u16,
}

/// A `DNS_RECORDW` of type SRV: the header, then its `Data` union read as `DNS_SRV_DATAW`. Both
/// are pointer-aligned and the header's size is a multiple of that, so the data begins right after
/// the header, as in C.
#[repr(C)]
struct DnsSrvRecord {
    _header: DnsRecordHeader,
    data: DnsSrvData,
}

// `Data` begins 32 bytes into a `DNS_RECORDW` on 64-bit Windows, 24 on 32-bit.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::offset_of!(DnsSrvRecord, data) == 32);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::offset_of!(DnsSrvRecord, data) == 24);

/// A record list from `DnsQuery_W`, released with `DnsFree` when dropped.
struct RecordList(*mut c_void);

impl Drop for RecordList {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the list came from DnsQuery_W; it is released once, here, and not used after.
            unsafe { DnsFree(self.0, DNS_FREE_RECORD_LIST) };
        }
    }
}

/// `text` as a null-terminated UTF-16 string (an embedded NUL would end it early).
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A Win32 error code as an [`io::Error`] (`2`, file not found, is [`io::ErrorKind::NotFound`]).
fn win32_error(code: u32) -> io::Error {
    io::Error::from_raw_os_error(code as i32)
}

/// `MessageBoxW` with no owner window, brought to the front.
pub(crate) fn message_box(title: &str, text: &str, icon: Icon, buttons: Buttons) -> Answer {
    let icon = match icon {
        Icon::Information => MB_ICONINFORMATION,
        Icon::Warning => MB_ICONWARNING,
        Icon::Error => MB_ICONERROR,
        Icon::Question => MB_ICONQUESTION,
    };
    let kind = match buttons {
        Buttons::Ok => MB_OK,
        Buttons::OkCancel => MB_OKCANCEL,
        Buttons::YesNo => MB_YESNO,
    };
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both strings are null-terminated UTF-16 buffers that outlive the call, and no
    // owner window is passed.
    let answer = unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            icon | kind | MB_SETFOREGROUND,
        )
    };
    match (buttons, answer) {
        (Buttons::YesNo, IDYES) => Answer::Yes,
        (Buttons::YesNo, _) => Answer::No,
        (_, IDOK) => Answer::Ok,
        _ => Answer::Cancel,
    }
}

/// This thread's membership of a single-threaded COM apartment (what the shell's dialogs need),
/// left on drop.
struct Apartment {
    entered: bool,
}

impl Apartment {
    fn enter() -> Apartment {
        // SAFETY: no pointers (the reserved argument is null). A success (S_OK, or S_FALSE when
        // this thread already was in an apartment of this kind) is balanced by exactly one
        // CoUninitialize in `drop`, on this thread: the value never leaves `pick_folder`.
        let result =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Apartment {
            entered: result.is_ok(),
        }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.entered {
            // SAFETY: balances the successful CoInitializeEx in `enter`, on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// The shell's folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS`), titled `title`: the
/// chosen folder, or `None` when the player cancels or the dialog can't be shown.
pub(crate) fn pick_folder(title: &str) -> Option<PathBuf> {
    let _apartment = Apartment::enter();
    let title = wide(title);
    let picked = (|| -> windows::core::Result<Option<PathBuf>> {
        // SAFETY: COM is initialised on this thread (`_apartment`); the class id is the
        // documented one for this interface, created in-process.
        let dialog: IFileOpenDialog =
            unsafe { CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)? };
        // SAFETY (this block): `dialog` is a live interface used only on this thread, and the
        // title is a null-terminated UTF-16 buffer that outlives the call.
        unsafe {
            let options = dialog.GetOptions()?;
            dialog.SetOptions(
                options
                    | FOS_PICKFOLDERS
                    | FOS_FORCEFILESYSTEM
                    | FOS_PATHMUSTEXIST
                    | FOS_NOCHANGEDIR,
            )?;
            dialog.SetTitle(PCWSTR(title.as_ptr()))?;
        }
        // SAFETY: as above; no owner window. Cancelling is reported as ERROR_CANCELLED.
        match unsafe { dialog.Show(None) } {
            Ok(()) => {}
            Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                return Ok(None)
            }
            Err(error) => return Err(error),
        }
        // SAFETY: the dialog was shown and confirmed, so it holds a result.
        let item = unsafe { dialog.GetResult()? };
        // SAFETY: a live item; SIGDN_FILESYSPATH asks for its file system path, which the
        // FOS_FORCEFILESYSTEM option guarantees it has.
        let name = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH)? };
        // SAFETY: `name` is the null-terminated string the call above allocated with the COM
        // allocator; it is read once, then freed once, and not used after.
        let path = unsafe {
            let path = OsString::from_wide(name.as_wide());
            CoTaskMemFree(Some(name.0 as *const c_void));
            path
        };
        Ok(Some(PathBuf::from(path)))
    })();
    picked.unwrap_or_else(|error| {
        eprintln!("the folder picker could not be shown: {error}");
        None
    })
}

/// The `REG_SZ` value `name` of `HKEY_CURRENT_USER\<key>`.
pub(crate) fn read_current_user_string(key: &str, name: &str) -> io::Result<Option<String>> {
    let (key, name) = (wide(key), wide(name));
    // The size first, then the value; again (a few times) if it grew in between.
    let mut bytes: u32 = 0;
    for _ in 0..4 {
        let mut buffer = vec![0_u16; (bytes as usize).div_ceil(2)];
        let mut size = bytes;
        let data: *mut c_void = if buffer.is_empty() {
            std::ptr::null_mut()
        } else {
            buffer.as_mut_ptr().cast()
        };
        // SAFETY: the key and value names are null-terminated UTF-16 buffers; `data` is null
        // (asking for the size only) or points to `buffer`, whose `size` bytes are writable;
        // `size` and the null type pointer are what the API documents.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                data,
                &mut size,
            )
        };
        match status {
            ERROR_SUCCESS if !data.is_null() => {
                // `size` counts bytes, the terminating NUL included.
                buffer.truncate(size as usize / 2);
                while buffer.last() == Some(&0) {
                    buffer.pop();
                }
                return String::from_utf16(&buffer)
                    .map(Some)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "not UTF-16"));
            }
            ERROR_SUCCESS if size == 0 => return Ok(Some(String::new())),
            ERROR_SUCCESS | ERROR_MORE_DATA if size <= MAX_REGISTRY_STRING_BYTES => bytes = size,
            ERROR_SUCCESS | ERROR_MORE_DATA => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "value too long"))
            }
            ERROR_FILE_NOT_FOUND => return Ok(None),
            other => return Err(win32_error(other)),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::Interrupted,
        "the value kept changing",
    ))
}

/// Set the `REG_SZ` value `name` of the existing key `HKEY_CURRENT_USER\<key>`.
pub(crate) fn set_current_user_string(key: &str, name: &str, value: &str) -> io::Result<()> {
    let (key, name, value) = (wide(key), wide(name), wide(value));
    let bytes = u32::try_from(value.len() * 2)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "value too long"))?;
    let mut handle: Hkey = 0;
    // SAFETY: the key name is a null-terminated UTF-16 buffer and `handle` a writable handle
    // slot. Opening (never creating) the key: a missing one is an error here.
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut handle,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(win32_error(status));
    }
    // SAFETY: `handle` was opened above with KEY_SET_VALUE; the value name is null-terminated;
    // the data are `value`'s bytes, the terminating NUL included as REG_SZ requires.
    let status = unsafe {
        RegSetValueExW(
            handle,
            name.as_ptr(),
            0,
            REG_SZ,
            value.as_ptr().cast(),
            bytes,
        )
    };
    // SAFETY: closes the handle opened above, once; it is not used after.
    unsafe { RegCloseKey(handle) };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(win32_error(status))
    }
}

/// Make `out` and `err` this process's standard output and error. They stay open until the
/// process ends.
pub(crate) fn set_std_handles(out: File, err: File) -> io::Result<()> {
    let set = |which: u32, file: &File| {
        // SAFETY: SetStdHandle only stores the handle value. The handle is a valid file handle
        // that is never closed once stored (see below), so it stays valid for every later write.
        if unsafe { SetStdHandle(which, file.as_raw_handle()) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    };
    set(STD_OUTPUT_HANDLE, &out)?;
    // Kept open for the rest of the process: it is its standard output now.
    let _ = out.into_raw_handle();
    set(STD_ERROR_HANDLE, &err)?;
    let _ = err.into_raw_handle();
    Ok(())
}

// `GetFileType`'s answers, and the flag a network redirector may add to one.
const FILE_TYPE_DISK: u32 = 1;
const FILE_TYPE_CHAR: u32 = 2;
const FILE_TYPE_PIPE: u32 = 3;
const FILE_TYPE_REMOTE: u32 = 0x8000;

/// `BY_HANDLE_FILE_INFORMATION`.
#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    attributes: u32,
    /// Creation, last access and last write time: three `FILETIME`s of two `u32`s each.
    times: [u32; 6],
    volume_serial: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

const _: () = assert!(std::mem::size_of::<ByHandleFileInformation>() == 52);

/// What standard output or error is now, next to `file` ([`crate::stdio::target`]).
pub(crate) fn std_target(stream: Stream, file: &File) -> Target {
    let which = match stream {
        Stream::Output => STD_OUTPUT_HANDLE,
        Stream::Error => STD_ERROR_HANDLE,
    };
    // SAFETY: no pointers; it returns the stored handle value, or INVALID_HANDLE_VALUE (-1).
    let handle = unsafe { GetStdHandle(which) };
    if handle.is_null() {
        return Target::Unset;
    }
    if handle as isize == -1 {
        return Target::Unknown;
    }
    // SAFETY: no pointers; a value that is not an open file makes it fail, nothing else.
    let kind = unsafe { GetFileType(handle) } & !FILE_TYPE_REMOTE;
    match kind {
        FILE_TYPE_DISK => {}
        FILE_TYPE_CHAR => return Target::Device,
        FILE_TYPE_PIPE => return Target::Pipe,
        // FILE_TYPE_UNKNOWN: an error (the value is not an open file: closed, or since reused
        // for a thread, an event...), or with none, a type the system has no name for.
        _ => {
            return if io::Error::last_os_error().raw_os_error() == Some(0) {
                Target::Unknown
            } else {
                Target::Closed
            };
        }
    }
    match (file_identity(handle), file_identity(file.as_raw_handle())) {
        (Some(theirs), Some(ours)) if theirs == ours => Target::TheFile,
        _ => Target::OtherFile(final_path(handle)),
    }
}

/// The volume and the file's index on it: the same pair is the same file.
fn file_identity(handle: *mut c_void) -> Option<(u32, u32, u32)> {
    let mut info = ByHandleFileInformation::default();
    // SAFETY: `info` is a writable BY_HANDLE_FILE_INFORMATION for the call to fill; a handle that
    // is not an open file makes it fail.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return None;
    }
    Some((info.volume_serial, info.index_high, info.index_low))
}

/// The full path of the file open on `handle`, without the `\\?\` prefix.
fn final_path(handle: *mut c_void) -> Option<PathBuf> {
    let mut buffer = vec![0_u16; 512];
    for _ in 0..2 {
        let capacity = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `buffer` has room for `capacity` UTF-16 units, the most the call writes.
        let length = unsafe { GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), capacity, 0) };
        let length = usize::try_from(length).ok()?;
        if length == 0 {
            return None;
        }
        if length < buffer.len() {
            let path = OsString::from_wide(&buffer[..length]);
            let path = path.to_string_lossy();
            let plain = match path.strip_prefix(r"\\?\UNC\") {
                Some(share) => format!(r"\\{share}"),
                None => path.strip_prefix(r"\\?\").unwrap_or(&path).to_owned(),
            };
            return Some(PathBuf::from(plain));
        }
        // Too small: `length` is the room needed, the terminating zero included.
        buffer.resize(length, 0);
    }
    None
}

/// Let the process `pid` bring its window to the front (this process may, having been started
/// by the player).
pub(crate) fn allow_set_foreground(pid: u32) -> bool {
    // SAFETY: no pointers; it fails harmlessly when this process may not grant the permission.
    unsafe { AllowSetForegroundWindow(pid) }.is_ok()
}

/// The SRV records of `name` from `DnsQuery_W`, in the order of its answer.
pub(crate) fn srv_records(name: &str) -> io::Result<Vec<SrvRecord>> {
    // `DnsQuery_W` reads the name up to its first NUL: one inside would ask a shorter name.
    if name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a DNS name holding a NUL",
        ));
    }
    let name = wide(name);
    let mut list: *mut c_void = std::ptr::null_mut();
    // SAFETY: the name is a null-terminated UTF-16 buffer that outlives the call, `list` is a
    // writable slot for the result, and the extra and reserved arguments are null as documented.
    let status = unsafe {
        DnsQuery_W(
            name.as_ptr(),
            DNS_TYPE_SRV,
            DNS_QUERY_TREAT_AS_FQDN,
            std::ptr::null_mut(),
            &mut list,
            std::ptr::null_mut(),
        )
    };
    // Released however this ends: a failure can come with records too (the SOA of a name that
    // has no SRV records).
    let list = RecordList(list);
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    let mut records = Vec::new();
    let mut record = list.0.cast_const().cast::<DnsRecordHeader>();
    while !record.is_null() {
        // SAFETY: every record of the list, which stays allocated until `list` drops, begins with
        // the common header.
        let header = unsafe { &*record };
        let section = header.flags & DNS_SECTION_MASK;
        if header.record_type == DNS_TYPE_SRV
            && section != DNS_SECTION_AUTHORITY
            && section != DNS_SECTION_ADDITIONAL
        {
            // SAFETY: the data of a record of type SRV is a DNS_SRV_DATAW right after the header.
            let data = unsafe { &(*record.cast::<DnsSrvRecord>()).data };
            if data.target.is_null() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "an SRV record without a target",
                ));
            }
            // SAFETY: a target is a null-terminated UTF-16 string of the list.
            let target = unsafe { PCWSTR(data.target).to_string() }.map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "an SRV target that isn't UTF-16",
                )
            })?;
            records.push(SrvRecord {
                priority: data.priority,
                weight: data.weight,
                port: data.port,
                target,
            });
        }
        record = header.next;
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio::{redirect, target};
    use std::io::Write as _;
    use std::os::windows::io::FromRawHandle as _;
    use std::sync::Arc;
    use std::time::Duration;

    /// In a child process (this test binary, run again for this one test): standard output as
    /// the file it was sent to, another file, the `NUL` device, a handle closed under it (what a
    /// C runtime closing its `stdout` does) and none at all. The child writes what it found to a
    /// file of its own, which the parent reads: its standard streams are the thing under test.
    #[test]
    fn standard_output_is_told_apart_in_every_state() {
        const CHILD_ENV: &str = "MC_SHELL_STD_TARGET_CHILD";
        if let Some(dir) = std::env::var_os(CHILD_ENV) {
            let dir = PathBuf::from(dir);
            let mut found = File::create(dir.join("found.txt")).unwrap();
            let mut note = |what: &str, target: Target| {
                let target = match target {
                    Target::OtherFile(Some(path)) => format!(
                        "OtherFile({})",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    other => format!("{other:?}"),
                };
                writeln!(found, "{what}: {target}").unwrap();
            };
            let wait = Duration::from_secs(10);
            let create = |name: &str| File::create(dir.join(name)).unwrap();
            let out = create("out.log");
            let ours = Arc::new(out.try_clone().unwrap());
            redirect(out, create("err.log")).unwrap();
            note("the file", target(Stream::Output, &ours, wait));
            redirect(create("other.log"), create("err2.log")).unwrap();
            note("another file", target(Stream::Output, &ours, wait));
            redirect(File::create("NUL").unwrap(), create("err3.log")).unwrap();
            note("the NUL device", target(Stream::Output, &ours, wait));
            // SAFETY: the handle is the standard output stored just above, which nothing else in
            // this process owns; closing it under the standard output is the point.
            drop(unsafe { File::from_raw_handle(GetStdHandle(STD_OUTPUT_HANDLE)) });
            note("closed", target(Stream::Output, &ours, wait));
            // SAFETY: no pointers; storing no handle at all is allowed.
            unsafe { SetStdHandle(STD_OUTPUT_HANDLE, std::ptr::null_mut()) };
            note("none", target(Stream::Output, &ours, wait));
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "sys::tests::standard_output_is_told_apart_in_every_state",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD_ENV, dir.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        let found = std::fs::read_to_string(dir.path().join("found.txt")).unwrap_or_default();
        assert!(status.success(), "{status}: {found}");
        assert_eq!(
            found.lines().collect::<Vec<_>>(),
            [
                "the file: TheFile",
                "another file: OtherFile(other.log)",
                "the NUL device: Device",
                "closed: Closed",
                "none: Unset",
            ]
        );
    }
}
