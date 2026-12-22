//! The Windows side of the AI hand-off: the folder's access control, the new
//! console window and the helper's console.
//!
//! The folder is created with a protected DACL that grants only the current
//! user and SYSTEM, and with the current user as its owner. The helper checks
//! both before it trusts `argv.json`, so another local user cannot plant a
//! folder the helper would run, nor read the prompt from one.
//!
//! What Windows lets other users see: a process's command line lives in its
//! own memory, and the default process security descriptor grants access only
//! to the same user, SYSTEM and administrators. So another standard user
//! cannot read the helper's or the tool's command line; the same user and
//! administrators can. The helper's own command line carries only the folder
//! path (`--ai-handoff <dir>`), never the prompt. The AI tool receives the
//! prompt as the argument the user configured (`{prompt}`), which is visible
//! to the same user and administrators, as for any program they start. The
//! prompt file itself is protected by the folder's DACL.

use std::ffi::{c_void, OsStr};
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::IntoRawHandle;
use std::path::Path;
use std::process::{Command, Stdio};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    ConvertStringSidToSidW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, EqualSid, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetTokenInformation, TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_SIZE_INFORMATION,
    DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SECURITY_ATTRIBUTES, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Console::{
    AllocConsole, SetConsoleCtrlHandler, SetConsoleTitleW, SetStdHandle, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use super::HELPER_FLAG;

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
const READ_CONTROL: u32 = 0x0002_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
/// SDDL alias of the local system account.
const SYSTEM_SID: &str = "SY";

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

/// # Safety
/// `ptr` must point to a NUL-terminated UTF-16 string.
unsafe fn from_wide(ptr: *const u16) -> String {
    let mut len = 0;
    // SAFETY: the caller guarantees the string ends with NUL.
    while unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units were just read from the same string.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Memory from the OS that is released with `LocalFree`.
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from an API that allocates with `LocalAlloc`
            // and is freed only here.
            unsafe { LocalFree(self.0) };
        }
    }
}

/// The current user's SID, copied out of the process token.
struct UserSid {
    /// `u64` units keep the `TOKEN_USER` header aligned.
    buf: Vec<u64>,
}

impl UserSid {
    fn current() -> std::io::Result<Self> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: `token` is a valid out pointer; the pseudo handle needs no close.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut needed = 0u32;
        // SAFETY: a null buffer of length 0 asks for the size.
        unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        // SAFETY: the buffer holds at least `needed` bytes.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            )
        };
        let error = std::io::Error::last_os_error();
        // SAFETY: `token` was opened above and is closed once.
        unsafe { CloseHandle(token) };
        if ok == 0 {
            return Err(error);
        }
        Ok(UserSid { buf })
    }

    fn sid(&self) -> *mut c_void {
        // SAFETY: the buffer holds a `TOKEN_USER` that `GetTokenInformation` wrote;
        // its SID pointer points into the same buffer.
        unsafe { (*self.buf.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn text(&self) -> std::io::Result<String> {
        let mut out: *mut u16 = std::ptr::null_mut();
        // SAFETY: `sid` is valid and `out` is a valid out pointer.
        if unsafe { ConvertSidToStringSidW(self.sid(), &mut out) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let _free = Local(out.cast());
        // SAFETY: the OS returned a NUL-terminated string.
        Ok(unsafe { from_wide(out) })
    }
}

/// The SDDL of every Vitaline folder: this user owns it, the DACL is protected
/// (inherits nothing) and grants full control to this user and SYSTEM only. The
/// access passes down to the files and folders inside.
fn sddl(user: &str) -> String {
    format!("O:{user}D:P(A;OICI;FA;;;{user})(A;OICI;FA;;;{SYSTEM_SID})")
}

/// Creates the folder with the protected DACL already in place, so there is no
/// moment when it is open.
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let user = UserSid::current()?.text()?;
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the SDDL is NUL-terminated and `descriptor` is a valid out pointer.
    let converted = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide(sddl(&user)).as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    if converted == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let _free = Local(descriptor);
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: the path is NUL-terminated; the descriptor outlives the call.
    if unsafe { CreateDirectoryW(wide(dir).as_ptr(), &attributes) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Accepts `dir` only when this user owns it and its DACL is protected and holds
/// nothing but allow entries for this user and SYSTEM. The folder is opened
/// without following a link and the checks read that open handle.
pub fn check_private_dir(dir: &Path) -> Result<(), String> {
    let refuse = |why: &str| Err(format!("Not a Vitaline hand-off folder ({why}): {dir:?}"));
    let Ok(user) = UserSid::current() else {
        return refuse("this user could not be determined");
    };
    let opened = OpenOptions::new()
        .access_mode(READ_CONTROL)
        .share_mode(7)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir);
    let Ok(file) = opened else {
        return refuse("it cannot be opened");
    };
    use std::os::windows::fs::MetadataExt;
    match file.metadata() {
        Ok(meta) if meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {
        }
        _ => return refuse("not a plain folder"),
    }

    let handle = file.into_raw_handle();
    let mut owner: *mut c_void = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: the handle is open with READ_CONTROL; the out pointers are valid.
    let status = unsafe {
        GetSecurityInfo(
            handle as HANDLE,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    // SAFETY: the raw handle is closed once, after its last use above.
    unsafe { CloseHandle(handle as HANDLE) };
    let _free = Local(descriptor);
    if status != ERROR_SUCCESS || owner.is_null() {
        return refuse("its access rights cannot be read");
    }
    // SAFETY: both SIDs are valid; they live in the descriptor.
    if unsafe { EqualSid(owner, user.sid()) } == 0 {
        return refuse("another user owns it");
    }
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: the descriptor was returned by `GetSecurityInfo`.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0
        || control & SE_DACL_PROTECTED == 0
    {
        return refuse("it inherits access rights");
    }
    if dacl.is_null() {
        return refuse("everyone may access it");
    }
    let mut system: *mut c_void = std::ptr::null_mut();
    // SAFETY: the alias is NUL-terminated and `system` is a valid out pointer.
    if unsafe { ConvertStringSidToSidW(wide(SYSTEM_SID).as_ptr(), &mut system) } == 0 {
        return refuse("SYSTEM could not be determined");
    }
    let _free_system = Local(system);
    if only_allows(dacl, &[user.sid(), system]) {
        Ok(())
    } else {
        refuse("other users may access it")
    }
}

/// Whether every entry of `acl` allows access to one of `sids` and nothing
/// else. A deny entry or an entry for anyone else makes it false.
fn only_allows(acl: *mut ACL, sids: &[*mut c_void]) -> bool {
    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `acl` is a valid ACL and `info` has the size passed.
    let read = unsafe {
        GetAclInformation(
            acl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if read == 0 {
        return false;
    }
    (0..info.AceCount).all(|index| {
        let mut ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: `index` is below the entry count.
        if unsafe { GetAce(acl, index, &mut ace) } == 0 || ace.is_null() {
            return false;
        }
        // SAFETY: every entry starts with a header.
        if unsafe { (*ace.cast::<ACE_HEADER>()).AceType } != ACCESS_ALLOWED_ACE_TYPE {
            return false;
        }
        // SAFETY: an allow entry is an `ACCESS_ALLOWED_ACE`; its SID starts at
        // `SidStart` and runs on past the declared field.
        let sid = unsafe { std::ptr::addr_of_mut!((*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart) };
        // SAFETY: both are valid SIDs.
        sids.iter()
            .any(|s| unsafe { EqualSid(sid.cast(), *s) } != 0)
    })
}

/// `<exe> --ai-handoff <dir>`: the folder path is the only argument, so the
/// prompt is never on a command line of ours. No shell.
pub fn helper_command(exe: &Path, dir: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(exe);
    command
        .arg(HELPER_FLAG)
        .arg(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// Opens the new console window with the helper in it.
pub fn open_terminal(exe: &Path, dir: &Path) -> Result<(), String> {
    helper_command(exe, dir)
        .spawn()
        .map(drop)
        .map_err(|e| format!("The console window could not be opened: {e}"))
}

/// Gives the helper a console and points its standard handles at it. The
/// release build is a GUI program, and `CREATE_NEW_CONSOLE` attaches a console
/// but leaves the standard handles unset or null. Called first in helper mode.
pub fn attach_console() {
    // SAFETY: takes nothing; fails harmlessly when a console is attached already.
    unsafe { AllocConsole() };
    for (name, which) in [
        ("CONIN$", STD_INPUT_HANDLE),
        ("CONOUT$", STD_OUTPUT_HANDLE),
        ("CONOUT$", STD_ERROR_HANDLE),
    ] {
        // Read and write both: a TUI queries the window size and sets VT mode
        // through the input and the output handle.
        let opened = OpenOptions::new().read(true).write(true).open(name);
        if let Ok(file) = opened {
            // SAFETY: the handle is valid and now owned by the process.
            unsafe { SetStdHandle(which, file.into_raw_handle() as HANDLE) };
        }
    }
}

pub fn set_title(title: &str) {
    // SAFETY: the title is NUL-terminated.
    unsafe { SetConsoleTitleW(wide(title).as_ptr()) };
}

/// Ctrl+C is not handled by the helper, so it only reaches the tool. Called
/// after the tool has started, so the tool does not inherit it.
pub fn ignore_ctrl_c() {
    // SAFETY: a null handler with TRUE turns Ctrl+C off for this process.
    unsafe { SetConsoleCtrlHandler(None, 1) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("vitaline-ai-wintest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_sddl_is_protected_and_names_two_accounts() {
        assert_eq!(
            sddl("S-1-5-21-1"),
            "O:S-1-5-21-1D:P(A;OICI;FA;;;S-1-5-21-1)(A;OICI;FA;;;SY)"
        );
    }

    #[test]
    fn a_new_folder_passes_and_its_files_inherit_the_protection() {
        let dir = scratch("new");
        create_private_dir(&dir).unwrap();
        assert_eq!(check_private_dir(&dir), Ok(()));
        let inner = dir.join("work");
        create_private_dir(&inner).unwrap();
        assert_eq!(check_private_dir(&inner), Ok(()));
        std::fs::write(dir.join("f"), "x").unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_folder_with_default_rights_or_an_extra_entry_is_refused() {
        let dir = scratch("rights");
        // Made by std: it inherits the temp folder's rights, so it is not protected.
        std::fs::create_dir(&dir).unwrap();
        assert!(check_private_dir(&dir).is_err());
        std::fs::remove_dir(&dir).unwrap();

        // Ours, then widened by one entry for Everyone (a built-in group SID).
        create_private_dir(&dir).unwrap();
        assert_eq!(check_private_dir(&dir), Ok(()));
        let widened = Command::new("icacls")
            .arg(&dir)
            .args(["/grant", "*S-1-1-0:(R)"])
            .output()
            .unwrap();
        assert!(widened.status.success(), "{widened:?}");
        let refused = check_private_dir(&dir).unwrap_err();
        assert!(refused.contains("other users may access it"), "{refused}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_missing_folder_or_a_file_is_refused() {
        let dir = scratch("missing");
        assert!(check_private_dir(&dir).is_err());
        std::fs::write(&dir, "x").unwrap();
        assert!(check_private_dir(&dir).is_err());
        std::fs::remove_file(&dir).unwrap();
    }

    #[test]
    fn the_helper_command_has_the_folder_only_and_no_shell() {
        let command = helper_command(Path::new(r"C:\A pp\vitaline.exe"), Path::new(r"C:\t\d"));
        assert_eq!(command.get_program(), r"C:\A pp\vitaline.exe");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["--ai-handoff", r"C:\t\d"]);
    }
}
