//! Every `unsafe` call of the crate (Windows only; the crate root denies `unsafe_code` elsewhere).
//!
//! The standard library opens, reads and writes a named pipe as a file, but cannot ask how much
//! is waiting in one, which a read that must not block needs. `PeekNamedPipe` is imported with
//! the `windows` crates' own `link!` macro (a raw-dylib import, like every binding of theirs), so
//! no `windows` feature is switched on for this. The tests' mock Discord also creates a pipe
//! server, which the standard library has no call for either.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle as _;

windows_link::link!("kernel32.dll" "system" fn PeekNamedPipe(
    hnamedpipe: *mut c_void, lpbuffer: *mut c_void, nbuffersize: u32, lpbytesread: *mut u32,
    lptotalbytesavail: *mut u32, lpbytesleftthismessage: *mut u32) -> i32);

/// How many bytes wait to be read from the pipe `file` (either end).
///
/// # Errors
///
/// Once the other end has closed the pipe and everything it wrote has been read
/// (`ERROR_BROKEN_PIPE`), or for a handle that is not a pipe.
pub(crate) fn bytes_waiting(file: &File) -> io::Result<u32> {
    let mut waiting = 0_u32;
    // SAFETY: `file` keeps the handle open for the whole call. No buffer is passed (its size is
    // 0), so only the total is written, to a local that outlives the call; the other
    // out-pointers are null, which the function allows.
    let ok = unsafe {
        PeekNamedPipe(
            file.as_raw_handle(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut waiting,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(waiting)
    }
}

/// The server side of a named pipe, for the tests' mock Discord.
#[cfg(test)]
pub(crate) mod server {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};

    windows_link::link!("kernel32.dll" "system" fn CreateNamedPipeW(
        lpname: *const u16, dwopenmode: u32, dwpipemode: u32, nmaxinstances: u32,
        noutbuffersize: u32, ninbuffersize: u32, ndefaulttimeout: u32,
        lpsecurityattributes: *const c_void) -> *mut c_void);
    windows_link::link!("kernel32.dll" "system" fn ConnectNamedPipe(
        hnamedpipe: *mut c_void, lpoverlapped: *mut c_void) -> i32);

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    /// Fails instead of joining a pipe of that name that someone else already serves.
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    /// Byte type, byte reads, blocking calls (`PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT`
    /// are all 0), and no clients from other machines.
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;
    /// An instance whose server hung up lingers until its client lets go; the next one may
    /// overlap it.
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const BUFFER: u32 = 64 * 1024;
    /// A client connected between the server's creation and its wait: a success.
    const ERROR_PIPE_CONNECTED: i32 = 535;

    /// A new instance of the pipe called `name`; with `first`, only if no instance of that name
    /// exists (so the name is nobody else's).
    pub(crate) fn create(name: &str, first: bool) -> io::Result<File> {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let open_mode = if first {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        // SAFETY: `wide` is NUL-terminated and outlives the call; no security attributes.
        let handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                open_mode,
                PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                BUFFER,
                BUFFER,
                0,
                std::ptr::null(),
            )
        };
        if handle as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a valid handle this call just created, owned by nothing else; the `File`
        // closes it.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Waits until a client opens the pipe `server`.
    pub(crate) fn accept(server: &File) -> io::Result<()> {
        // SAFETY: `server` keeps the handle open for the call; a synchronous wait (no OVERLAPPED).
        if unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED) {
            Ok(())
        } else {
            Err(error)
        }
    }

    windows_link::link!("advapi32.dll" "system" fn ImpersonateNamedPipeClient(
        hnamedpipe: *mut c_void) -> i32);
    windows_link::link!("advapi32.dll" "system" fn RevertToSelf() -> i32);
    windows_link::link!("kernel32.dll" "system" fn GetCurrentThread() -> *mut c_void);
    windows_link::link!("advapi32.dll" "system" fn OpenThreadToken(
        threadhandle: *mut c_void, desiredaccess: u32, openasself: i32,
        tokenhandle: *mut *mut c_void) -> i32);
    windows_link::link!("advapi32.dll" "system" fn GetTokenInformation(
        tokenhandle: *mut c_void, tokeninformationclass: i32, tokeninformation: *mut c_void,
        tokeninformationlength: u32, returnlength: *mut u32) -> i32);
    windows_link::link!("kernel32.dll" "system" fn CloseHandle(hobject: *mut c_void) -> i32);

    const TOKEN_QUERY: u32 = 0x0008;
    /// `TokenImpersonationLevel` of `TOKEN_INFORMATION_CLASS`.
    const TOKEN_IMPERSONATION_LEVEL: i32 = 9;

    /// How far the client of the pipe `server` lets the server act as it: the
    /// `SECURITY_IMPERSONATION_LEVEL` (1 identification, 2 impersonation). Windows allows the
    /// question only after the server has read from the pipe.
    pub(crate) fn client_impersonation_level(server: &File) -> io::Result<u32> {
        // SAFETY: `server` keeps the pipe handle open for the call.
        if unsafe { ImpersonateNamedPipeClient(server.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let level = this_threads_impersonation_level();
        // SAFETY: undoes the impersonation above, on the same thread.
        unsafe { RevertToSelf() };
        level
    }

    /// The impersonation level of the current thread's token.
    fn this_threads_impersonation_level() -> io::Result<u32> {
        let mut token: *mut c_void = std::ptr::null_mut();
        // SAFETY: the pseudo-handle of this thread; `token` is a live local that receives the
        // handle. "Open as self" lets an identification-level token be opened at all.
        if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut level = 0_u32;
        let mut size = 0_u32;
        // SAFETY: `token` was just opened with TOKEN_QUERY; the buffer is `level`, 4 bytes, the
        // size of the enum this class returns, and `size` a live local.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_IMPERSONATION_LEVEL,
                std::ptr::addr_of_mut!(level).cast(),
                4,
                &mut size,
            )
        };
        let result = if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(level)
        };
        // SAFETY: the token handle opened above, closed once.
        unsafe { CloseHandle(token) };
        result
    }
}
