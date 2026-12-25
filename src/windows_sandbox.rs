//! Native Windows containment for Codex model workers.
//!
//! Codex advertises execution tools that no CLI flag removes, so on Windows it
//! runs inside a kernel-enforced sandbox that fails closed on every setup or
//! policy error:
//! - Only a verified native Windows PE `.exe` (or the native `codex.exe` inside
//!   an official `@openai/codex` npm package) may run; scripts, shells, and
//!   interpreters are refused.
//! - Each worker runs in an ephemeral Windows AppContainer (`S-1-15-2-...`)
//!   with only the `internetClient` capability (`S-1-15-3-1`), denying reads
//!   and writes everywhere except its private worker directory and the narrow
//!   `CODEX_HOME` runtime/auth entries explicitly granted by non-reparse
//!   handle-based NTFS ACLs (revoked on teardown).
//! - Child process creation is blocked twice in the kernel: via
//!   `PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY`
//!   (`PROCESS_CREATION_CHILD_PROCESS_RESTRICTED`) and via a Job Object with
//!   `ActiveProcessLimit = 1` (no breakaway), `KILL_ON_JOB_CLOSE`, and full UI
//!   restrictions.
//! - Inherited handles are restricted to stdin, stdout, and stderr via
//!   `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`.

use crate::agent_status_model::AGENT_SESSION_MARKERS;
use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    mem::{size_of, zeroed},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
    sync::atomic::{AtomicU64, Ordering},
};

const RUNTIME_DIRS: [&str; 4] = ["sqlite", "thread-writer-locks", "cache", "log"];
const RESERVED_HOME_FILES: [&str; 2] = ["auth.lock", "installation_id"];
const BLOCKED_INTERPRETERS: [&str; 19] = [
    "cmd.exe",
    "powershell.exe",
    "pwsh.exe",
    "sh.exe",
    "bash.exe",
    "dash.exe",
    "zsh.exe",
    "wsl.exe",
    "node.exe",
    "bun.exe",
    "deno.exe",
    "python.exe",
    "python3.exe",
    "py.exe",
    "wscript.exe",
    "cscript.exe",
    "mshta.exe",
    "rundll32.exe",
    "regsvr32.exe",
];

static NEXT_CONTAINER_SEQ: AtomicU64 = AtomicU64::new(1);

mod win32 {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;

    pub const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    pub const ERROR_SUCCESS: u32 = 0;
    pub const ERROR_ACCESS_DENIED: u32 = 5;
    pub const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
    pub const HRESULT_ERROR_ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;

    pub const WAIT_OBJECT_0: u32 = 0x0000_0000;
    pub const WAIT_TIMEOUT: u32 = 0x0000_0102;
    pub const STILL_ACTIVE: u32 = 259;

    pub const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    pub const DUPLICATE_SAME_ACCESS: u32 = 0x0000_0002;
    pub const SE_GROUP_ENABLED: u32 = 0x0000_0004;

    pub const STARTF_USESTDHANDLES: u32 = 0x0000_0100;
    pub const CREATE_SUSPENDED: u32 = 0x0000_0004;
    pub const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    pub const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    pub const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    pub const DETACHED_PROCESS: u32 = 0x0000_0008;

    pub const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
    pub const PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;
    pub const PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY: usize = 0x0002_000E;
    pub const PROCESS_CREATION_CHILD_PROCESS_RESTRICTED: u32 = 0x0000_0001;

    pub const JOB_OBJECT_INFO_BASIC_UI_RESTRICTIONS: u32 = 4;
    pub const JOB_OBJECT_INFO_EXTENDED_LIMIT: u32 = 9;
    pub const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x0000_0008;
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    pub const JOB_OBJECT_UILIMIT_ALL: u32 = 0x0000_00FF;

    pub const SE_FILE_OBJECT: u32 = 1;
    pub const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    pub const GRANT_ACCESS: i32 = 1;
    pub const REVOKE_ACCESS: i32 = 4;
    pub const NO_MULTIPLE_TRUSTEE: i32 = 0;
    pub const TRUSTEE_IS_SID: i32 = 0;
    pub const TRUSTEE_IS_UNKNOWN: i32 = 0;

    pub const NO_INHERITANCE: u32 = 0x0;
    pub const OBJECT_INHERIT_ACE: u32 = 0x1;
    pub const CONTAINER_INHERIT_ACE: u32 = 0x2;
    pub const INHERIT_ONLY_ACE: u32 = 0x8;

    pub const ACL_SIZE_INFORMATION_CLASS: u32 = 2;
    pub const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    pub const ACCESS_DENIED_ACE_TYPE: u8 = 1;

    pub const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
    pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    pub const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    pub const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    pub const FILE_SHARE_READ: u32 = 0x0000_0001;
    pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    pub const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    pub const OPEN_EXISTING: u32 = 3;

    pub const DELETE: u32 = 0x0001_0000;
    pub const READ_CONTROL: u32 = 0x0002_0000;
    pub const WRITE_DAC: u32 = 0x0004_0000;
    pub const SYNCHRONIZE: u32 = 0x0010_0000;
    pub const FILE_TRAVERSE: u32 = 0x0020;
    pub const FILE_DELETE_CHILD: u32 = 0x0040;
    pub const FILE_READ_ATTRIBUTES: u32 = 0x0080;
    pub const FILE_GENERIC_READ: u32 = 0x0012_0089;
    pub const FILE_GENERIC_WRITE: u32 = 0x0012_0116;
    pub const FILE_GENERIC_EXECUTE: u32 = 0x0012_00A0;
    pub const GENERIC_READ: u32 = 0x8000_0000;
    pub const GENERIC_EXECUTE: u32 = 0x2000_0000;
    pub const GENERIC_ALL: u32 = 0x1000_0000;

    pub const DIR_METADATA_ONLY: u32 =
        READ_CONTROL | FILE_READ_ATTRIBUTES | FILE_TRAVERSE | SYNCHRONIZE;
    pub const DIR_RW: u32 =
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_TRAVERSE | DELETE | FILE_DELETE_CHILD;
    pub const FILE_RW_NO_EXEC: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE;
    pub const FILE_RW_NO_DELETE_NO_EXEC: u32 = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
    pub const FILE_RX: u32 = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;

    #[repr(C)]
    pub struct SidAndAttributes {
        pub sid: *mut c_void,
        pub attributes: u32,
    }

    #[repr(C)]
    pub struct SecurityCapabilities {
        pub app_container_sid: *mut c_void,
        pub capabilities: *mut SidAndAttributes,
        pub capability_count: u32,
        pub reserved: u32,
    }

    #[repr(C)]
    pub struct StartupInfoW {
        pub cb: u32,
        pub lp_reserved: *mut u16,
        pub lp_desktop: *mut u16,
        pub lp_title: *mut u16,
        pub dw_x: u32,
        pub dw_y: u32,
        pub dw_x_size: u32,
        pub dw_y_size: u32,
        pub dw_x_count_chars: u32,
        pub dw_y_count_chars: u32,
        pub dw_fill_attribute: u32,
        pub dw_flags: u32,
        pub w_show_window: u16,
        pub cb_reserved2: u16,
        pub lp_reserved2: *mut u8,
        pub h_std_input: Handle,
        pub h_std_output: Handle,
        pub h_std_error: Handle,
    }

    #[repr(C)]
    pub struct StartupInfoExW {
        pub startup_info: StartupInfoW,
        pub lp_attribute_list: *mut c_void,
    }

    #[repr(C)]
    pub struct ProcessInformation {
        pub h_process: Handle,
        pub h_thread: Handle,
        pub dw_process_id: u32,
        pub dw_thread_id: u32,
    }

    #[repr(C)]
    pub struct JobObjectBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    #[repr(C)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    #[repr(C)]
    pub struct JobObjectExtendedLimitInformation {
        pub basic_limit_information: JobObjectBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[repr(C)]
    pub struct JobObjectBasicUiRestrictions {
        pub ui_restrictions_class: u32,
    }

    #[repr(C)]
    pub struct TrusteeW {
        pub p_multiple_trustee: *mut TrusteeW,
        pub multiple_trustee_operation: i32,
        pub trustee_form: i32,
        pub trustee_type: i32,
        pub ptstr_name: *mut c_void,
    }

    #[repr(C)]
    pub struct ExplicitAccessW {
        pub grf_access_permissions: u32,
        pub grf_access_mode: i32,
        pub grf_inheritance: u32,
        pub trustee: TrusteeW,
    }

    #[repr(C)]
    pub struct AclSizeInformation {
        pub ace_count: u32,
        pub acl_bytes_in_use: u32,
        pub acl_bytes_free: u32,
    }

    #[repr(C)]
    pub struct AceHeader {
        pub ace_type: u8,
        pub ace_flags: u8,
        pub ace_size: u16,
    }

    #[repr(C)]
    pub struct AccessAce {
        pub header: AceHeader,
        pub mask: u32,
        pub sid_start: u32,
    }

    #[repr(C)]
    pub struct FileTime {
        pub dw_low_date_time: u32,
        pub dw_high_date_time: u32,
    }

    #[repr(C)]
    pub struct ByHandleFileInformation {
        pub dw_file_attributes: u32,
        pub ft_creation_time: FileTime,
        pub ft_last_access_time: FileTime,
        pub ft_last_write_time: FileTime,
        pub dw_volume_serial_number: u32,
        pub n_file_size_high: u32,
        pub n_file_size_low: u32,
        pub n_number_of_links: u32,
        pub n_file_index_high: u32,
        pub n_file_index_low: u32,
    }

    pub type CreateAppContainerProfileFn = unsafe extern "system" fn(
        *const u16,
        *const u16,
        *const u16,
        *mut SidAndAttributes,
        u32,
        *mut *mut c_void,
    ) -> i32;

    pub type DeleteAppContainerProfileFn = unsafe extern "system" fn(*const u16) -> i32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn GetCurrentProcess() -> Handle;
        pub fn DuplicateHandle(
            source_process: Handle,
            source_handle: Handle,
            target_process: Handle,
            target_handle: *mut Handle,
            desired_access: u32,
            inherit_handle: i32,
            options: u32,
        ) -> i32;
        pub fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
        pub fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
        pub fn GetExitCodeProcess(process: Handle, exit_code: *mut u32) -> i32;
        pub fn ResumeThread(thread: Handle) -> u32;

        pub fn CreateFileW(
            file_name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attributes: *mut c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: Handle,
        ) -> Handle;
        pub fn GetFileInformationByHandle(file: Handle, info: *mut ByHandleFileInformation) -> i32;
        pub fn GetVolumeInformationByHandleW(
            file: Handle,
            volume_name_buffer: *mut u16,
            volume_name_size: u32,
            volume_serial_number: *mut u32,
            maximum_component_length: *mut u32,
            file_system_flags: *mut u32,
            file_system_name_buffer: *mut u16,
            file_system_name_size: u32,
        ) -> i32;

        pub fn CreateJobObjectW(security_attributes: *mut c_void, name: *const u16) -> Handle;
        pub fn SetInformationJobObject(
            job: Handle,
            info_class: u32,
            info: *const c_void,
            info_length: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        pub fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;

        pub fn InitializeProcThreadAttributeList(
            attribute_list: *mut c_void,
            attribute_count: u32,
            flags: u32,
            size: *mut usize,
        ) -> i32;
        pub fn UpdateProcThreadAttribute(
            attribute_list: *mut c_void,
            flags: u32,
            attribute: usize,
            value: *mut c_void,
            size: usize,
            previous_value: *mut c_void,
            return_size: *mut usize,
        ) -> i32;
        pub fn DeleteProcThreadAttributeList(attribute_list: *mut c_void);

        pub fn CreateProcessW(
            application_name: *const u16,
            command_line: *mut u16,
            process_attributes: *mut c_void,
            thread_attributes: *mut c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *mut c_void,
            current_directory: *const u16,
            startup_info: *mut StartupInfoW,
            process_information: *mut ProcessInformation,
        ) -> i32;

        pub fn LoadLibraryExW(lib_file_name: *const u16, file: Handle, flags: u32) -> *mut c_void;
        pub fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
        pub fn FreeLibrary(module: *mut c_void) -> i32;
        pub fn LocalFree(mem: *mut c_void) -> *mut c_void;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        pub fn ConvertStringSidToSidW(string_sid: *const u16, sid: *mut *mut c_void) -> i32;
        pub fn FreeSid(sid: *mut c_void) -> *mut c_void;
        pub fn IsValidSid(sid: *mut c_void) -> i32;
        pub fn EqualSid(sid1: *mut c_void, sid2: *mut c_void) -> i32;
        pub fn GetSecurityInfo(
            handle: Handle,
            object_type: u32,
            security_info: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            security_descriptor: *mut *mut c_void,
        ) -> u32;
        pub fn SetSecurityInfo(
            handle: Handle,
            object_type: u32,
            security_info: u32,
            owner: *mut c_void,
            group: *mut c_void,
            dacl: *mut c_void,
            sacl: *mut c_void,
        ) -> u32;
        pub fn SetEntriesInAclW(
            explicit_entry_count: u32,
            explicit_entries: *mut ExplicitAccessW,
            old_acl: *mut c_void,
            new_acl: *mut *mut c_void,
        ) -> u32;
        pub fn GetAclInformation(
            acl: *mut c_void,
            acl_info: *mut c_void,
            acl_info_length: u32,
            acl_info_class: u32,
        ) -> i32;
        pub fn GetAce(acl: *mut c_void, ace_index: u32, ace: *mut *mut c_void) -> i32;
    }
}

struct LocalMem(*mut c_void);

impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated via LocalAlloc by a Win32 API and
            // only this guard frees it.
            unsafe { win32::LocalFree(self.0) };
        }
    }
}

struct Library(*mut c_void);

impl Drop for Library {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by `LoadLibraryExW`.
            unsafe { win32::FreeLibrary(self.0) };
        }
    }
}

struct UserenvApi {
    _library: Library,
    create_profile: win32::CreateAppContainerProfileFn,
    delete_profile: win32::DeleteAppContainerProfileFn,
}

impl UserenvApi {
    fn load() -> Result<Self, String> {
        let name = wide_null(OsStr::new("userenv.dll"))?;
        // SAFETY: `name` is NUL-terminated UTF-16 and `LOAD_LIBRARY_SEARCH_SYSTEM32`
        // restricts loading to System32, preventing DLL search-order hijacking.
        let module = unsafe {
            win32::LoadLibraryExW(
                name.as_ptr(),
                ptr::null_mut(),
                win32::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(format!(
                "Windows AppContainer support (userenv.dll) is unavailable: {}",
                io::Error::last_os_error()
            ));
        }
        let library = Library(module);
        // SAFETY: `module` is a live DLL handle and the symbol names are
        // NUL-terminated ASCII strings matching the documented `userenv.dll` ABI.
        let create_ptr = unsafe {
            win32::GetProcAddress(library.0, c"CreateAppContainerProfile".as_ptr().cast())
        };
        let delete_ptr = unsafe {
            win32::GetProcAddress(library.0, c"DeleteAppContainerProfile".as_ptr().cast())
        };
        if create_ptr.is_null() || delete_ptr.is_null() {
            return Err(
                "Windows AppContainer profile APIs are unavailable on this OS build".to_owned(),
            );
        }
        // SAFETY: both pointers come from `GetProcAddress` on `userenv.dll`
        // and match the documented Win32 `stdcall`/`system` signatures.
        let (create_profile, delete_profile) = unsafe {
            (
                std::mem::transmute::<*const c_void, win32::CreateAppContainerProfileFn>(
                    create_ptr,
                ),
                std::mem::transmute::<*const c_void, win32::DeleteAppContainerProfileFn>(
                    delete_ptr,
                ),
            )
        };
        Ok(Self {
            _library: library,
            create_profile,
            delete_profile,
        })
    }
}

struct AppContainerProfile {
    name_wide: Vec<u16>,
    sid: *mut c_void,
    api: UserenvApi,
}

impl AppContainerProfile {
    fn create(internet_client_sid: *mut c_void) -> Result<Self, String> {
        let api = UserenvApi::load()?;
        let display = wide_null(OsStr::new("Namedrop Codex Worker"))?;
        let description = wide_null(OsStr::new("Ephemeral AppContainer for Namedrop worker"))?;
        let mut cap = win32::SidAndAttributes {
            sid: internet_client_sid,
            attributes: win32::SE_GROUP_ENABLED,
        };
        for _ in 0..4 {
            let mut random = [0u8; 8];
            crate::platform::fill_random(&mut random)
                .map_err(|error| format!("failed to generate AppContainer entropy: {error}"))?;
            let seq = NEXT_CONTAINER_SEQ.fetch_add(1, Ordering::Relaxed);
            // Windows limits AppContainer profile names to 64 characters.
            let name = format!(
                "namedrop.w.{}.{}.{}",
                std::process::id(),
                seq,
                crate::lower_hex(&random)
            );
            let name_wide = wide_null(OsStr::new(&name))?;
            let mut sid: *mut c_void = ptr::null_mut();
            // SAFETY: all wide strings are NUL-terminated, `cap` points to one
            // valid `SidAndAttributes`, and `sid` receives an owned SID on success.
            let hr = unsafe {
                (api.create_profile)(
                    name_wide.as_ptr(),
                    display.as_ptr(),
                    description.as_ptr(),
                    &raw mut cap,
                    1,
                    &raw mut sid,
                )
            };
            if hr == win32::HRESULT_ERROR_ALREADY_EXISTS {
                continue;
            }
            if hr < 0 {
                return Err(format!(
                    "failed to create Windows AppContainer profile (HRESULT 0x{:08x})",
                    hr as u32
                ));
            }
            // SAFETY: `CreateAppContainerProfile` returned a non-null SID on success.
            if sid.is_null() || unsafe { win32::IsValidSid(sid) } == 0 {
                // SAFETY: clean up the created profile if its SID was unusable.
                unsafe { (api.delete_profile)(name_wide.as_ptr()) };
                return Err("Windows AppContainer returned an invalid SID".to_owned());
            }
            return Ok(Self {
                name_wide,
                sid,
                api,
            });
        }
        Err("failed to reserve a unique Windows AppContainer profile".to_owned())
    }
}

impl Drop for AppContainerProfile {
    fn drop(&mut self) {
        // SAFETY: `self.name_wide` is NUL-terminated and `self.sid` was
        // allocated by `CreateAppContainerProfile`.
        unsafe {
            let _ = (self.api.delete_profile)(self.name_wide.as_ptr());
            if !self.sid.is_null() {
                win32::FreeSid(self.sid);
            }
        }
    }
}

fn string_sid(sid_text: &str) -> Result<LocalMem, String> {
    let wide = wide_null(OsStr::new(sid_text))?;
    let mut sid: *mut c_void = ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16 and `sid` receives a
    // `LocalAlloc`-allocated SID on success.
    if unsafe { win32::ConvertStringSidToSidW(wide.as_ptr(), &raw mut sid) } == 0 || sid.is_null() {
        return Err(format!(
            "failed to parse Windows SID {sid_text}: {}",
            io::Error::last_os_error()
        ));
    }
    Ok(LocalMem(sid))
}

fn wide_null(value: &OsStr) -> Result<Vec<u16>, String> {
    let mut wide: Vec<u16> = value.encode_wide().collect();
    if wide.contains(&0) {
        return Err("a Windows worker path or argument contains a NUL byte".to_owned());
    }
    wide.push(0);
    Ok(wide)
}

/// Verifies that Windows AppContainer APIs and well-known capability SIDs are
/// available on this host. Does not create a profile or restrict the caller.
pub(crate) fn check_support() -> Result<(), String> {
    let _api = UserenvApi::load()?;
    let _internet = string_sid("S-1-15-3-1")?;
    let _all_packages = string_sid("S-1-15-2-1")?;
    Ok(())
}

/// Verifies that `path` is a genuine native Windows PE `.exe` for this CPU
/// architecture and not a script, DLL, reparse point, or shell/interpreter.
fn native_pe_executable(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Ok(false);
    }
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return Ok(false);
    }
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(false);
    };
    let lower = file_name.to_ascii_lowercase();
    if BLOCKED_INTERPRETERS.contains(&lower.as_str()) {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut dos = [0u8; 64];
    if file.read_exact(&mut dos).is_err() || &dos[..2] != b"MZ" {
        return Ok(false);
    }
    let pe_offset = u64::from(u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]));
    if pe_offset < 64 || pe_offset.checked_add(24).is_none_or(|end| end > len) {
        return Ok(false);
    }
    file.seek(SeekFrom::Start(pe_offset))?;
    let mut header = [0u8; 24];
    file.read_exact(&mut header)?;
    if &header[..4] != b"PE\0\0" {
        return Ok(false);
    }
    let machine = u16::from_le_bytes([header[4], header[5]]);
    let expected_machine = if cfg!(target_arch = "x86_64") {
        0x8664_u16
    } else if cfg!(target_arch = "aarch64") {
        0xAA64_u16
    } else {
        return Ok(false);
    };
    if machine != expected_machine {
        return Ok(false);
    }
    let characteristics = u16::from_le_bytes([header[22], header[23]]);
    const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
    const IMAGE_FILE_DLL: u16 = 0x2000;
    Ok(characteristics & IMAGE_FILE_EXECUTABLE_IMAGE != 0 && characteristics & IMAGE_FILE_DLL == 0)
}

fn resolve_codex_binary(entrypoint: &Path) -> Result<(PathBuf, Option<PathBuf>), String> {
    if let Ok(canonical) = crate::platform::fs::canonicalize(entrypoint)
        && native_pe_executable(&canonical).unwrap_or(false)
    {
        return Ok((canonical, None));
    }
    let (triple, package) = if cfg!(target_arch = "x86_64") {
        ("x86_64-pc-windows-msvc", "codex-win32-x64")
    } else if cfg!(target_arch = "aarch64") {
        ("aarch64-pc-windows-msvc", "codex-win32-arm64")
    } else {
        return Err("Codex helpers are unsupported on this Windows architecture".to_owned());
    };
    let mut package_candidates = Vec::new();
    if let Some(parent) = entrypoint.parent() {
        // Global npm shim (`%APPDATA%\npm\codex.cmd`) beside `node_modules\@openai\codex`.
        package_candidates.push(parent.join("node_modules").join("@openai").join("codex"));
        if let Some(grandparent) = parent.parent() {
            // Direct `@openai/codex/bin/codex.js` wrapper.
            package_candidates.push(grandparent.to_owned());
            // `node_modules\.bin\codex.cmd` shim.
            package_candidates.push(grandparent.join("@openai").join("codex"));
        }
    }
    for root in package_candidates {
        let manifest = fs::read(root.join("package.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok());
        if manifest.as_ref().and_then(|p| p["name"].as_str()) != Some("@openai/codex") {
            continue;
        }
        let Ok(root) = crate::platform::fs::canonicalize(&root) else {
            continue;
        };
        let mut search_roots = vec![root.clone()];
        if let Some(parent) = root.parent() {
            search_roots.push(parent.join(package));
        }
        for ancestor in root.ancestors() {
            search_roots.push(ancestor.join("node_modules").join("@openai").join(package));
        }
        for search in search_roots {
            for directory in ["bin", "codex"] {
                let candidate = search
                    .join("vendor")
                    .join(triple)
                    .join(directory)
                    .join("codex.exe");
                if let Ok(candidate) = crate::platform::fs::canonicalize(&candidate)
                    && native_pe_executable(&candidate).unwrap_or(false)
                {
                    return Ok((candidate, Some(root)));
                }
            }
        }
    }
    Err("Codex helpers require the native Windows Codex executable (.exe). Install the official @openai/codex npm package or native Windows release; shell and script wrappers cannot preserve the execution sandbox".to_owned())
}

pub(crate) fn native_codex(entrypoint: &Path) -> Result<PathBuf, String> {
    resolve_codex_binary(entrypoint).map(|(binary, _)| binary)
}

/// A Windows Job Object that kills every assigned process on close and blocks
/// UI operations outside the job. Codex workers additionally enforce
/// `ActiveProcessLimit = 1` with no breakaway.
pub(crate) struct JobGuard {
    handle: OwnedHandle,
}

impl JobGuard {
    fn create(single_process: bool) -> io::Result<Self> {
        // SAFETY: creating an unnamed Job Object takes no borrowed pointers.
        let raw = unsafe { win32::CreateJobObjectW(ptr::null_mut(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateJobObjectW` returned a new owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };

        // SAFETY: an all-zero extended limit struct is valid once `limit_flags`
        // (and `active_process_limit` when enabled) are set.
        let mut limits: win32::JobObjectExtendedLimitInformation = unsafe { zeroed() };
        limits.basic_limit_information.limit_flags = win32::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | if single_process {
                win32::JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            } else {
                0
            };
        if single_process {
            limits.basic_limit_information.active_process_limit = 1;
        }
        // SAFETY: `handle` is a valid Job Object and `limits` matches
        // `JobObjectExtendedLimitInformation`.
        if unsafe {
            win32::SetInformationJobObject(
                handle.as_raw_handle(),
                win32::JOB_OBJECT_INFO_EXTENDED_LIMIT,
                (&raw const limits).cast(),
                size_of::<win32::JobObjectExtendedLimitInformation>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        let ui = win32::JobObjectBasicUiRestrictions {
            ui_restrictions_class: win32::JOB_OBJECT_UILIMIT_ALL,
        };
        // SAFETY: `handle` is a valid Job Object and `ui` matches
        // `JobObjectBasicUIRestrictions`.
        if unsafe {
            win32::SetInformationJobObject(
                handle.as_raw_handle(),
                win32::JOB_OBJECT_INFO_BASIC_UI_RESTRICTIONS,
                (&raw const ui).cast(),
                size_of::<win32::JobObjectBasicUiRestrictions>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }

        Ok(Self { handle })
    }

    fn assign(&self, process: win32::Handle) -> io::Result<()> {
        // SAFETY: `self.handle` is a live Job Object and `process` is a live
        // process handle with `PROCESS_SET_QUOTA | PROCESS_TERMINATE`.
        if unsafe { win32::AssignProcessToJobObject(self.handle.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Assigns an existing process tree (such as a Claude worker) to a
    /// `KILL_ON_JOB_CLOSE` + UI-restricted Job Object.
    pub(crate) fn for_process_tree(process: win32::Handle) -> io::Result<Self> {
        let job = Self::create(false)?;
        job.assign(process)?;
        Ok(job)
    }

    pub(crate) fn terminate(&self) {
        // SAFETY: `self.handle` is a live Job Object.
        unsafe { win32::TerminateJobObject(self.handle.as_raw_handle(), 1) };
    }
}

/// Opens an existing file or directory without following symlinks/junctions,
/// verifies it is NOT a reparse point, matches `expect_dir`, and resides on a
/// volume supporting persistent NTFS ACLs.
fn open_non_reparse(
    path: &Path,
    desired_access: u32,
    expect_dir: bool,
    require_persistent_acls: bool,
) -> Result<OwnedHandle, String> {
    let wide = wide_null(path.as_os_str())?;
    // SAFETY: `wide` is NUL-terminated UTF-16; `FILE_FLAG_OPEN_REPARSE_POINT`
    // opens any symlink/junction itself so we can reject it.
    let raw = unsafe {
        win32::CreateFileW(
            wide.as_ptr(),
            desired_access,
            win32::FILE_SHARE_READ | win32::FILE_SHARE_WRITE | win32::FILE_SHARE_DELETE,
            ptr::null_mut(),
            win32::OPEN_EXISTING,
            win32::FILE_FLAG_BACKUP_SEMANTICS | win32::FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if raw == win32::INVALID_HANDLE_VALUE || raw.is_null() {
        return Err(format!(
            "failed to open {} for sandbox ACL: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `CreateFileW` returned a fresh valid handle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: an all-zero `ByHandleFileInformation` is valid to initialize.
    let mut info: win32::ByHandleFileInformation = unsafe { zeroed() };
    // SAFETY: `handle` is open and `info` is writable.
    if unsafe { win32::GetFileInformationByHandle(handle.as_raw_handle(), &raw mut info) } == 0 {
        return Err(format!(
            "failed to inspect {} for sandbox ACL: {}",
            path.display(),
            io::Error::last_os_error()
        ));
    }
    if info.dw_file_attributes & win32::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!(
            "sandbox refuses reparse point or symlink at {}",
            path.display()
        ));
    }
    let is_dir = info.dw_file_attributes & win32::FILE_ATTRIBUTE_DIRECTORY != 0;
    if is_dir != expect_dir {
        return Err(format!(
            "sandbox path {} has unexpected file type",
            path.display()
        ));
    }
    if require_persistent_acls {
        let mut fs_flags = 0u32;
        // SAFETY: `handle` is open and `fs_flags` is writable.
        if unsafe {
            win32::GetVolumeInformationByHandleW(
                handle.as_raw_handle(),
                ptr::null_mut(),
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut fs_flags,
                ptr::null_mut(),
                0,
            )
        } == 0
        {
            return Err(format!(
                "failed to verify ACL support on volume for {}: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        if fs_flags & win32::FILE_PERSISTENT_ACLS == 0 {
            return Err(format!(
                "volume for {} does not enforce NTFS ACLs; refusing to run unsandboxed",
                path.display()
            ));
        }
    }
    Ok(handle)
}

fn expand_generic_rights(mask: u32) -> u32 {
    let mut expanded = mask;
    if mask & win32::GENERIC_ALL != 0 {
        expanded |=
            win32::FILE_GENERIC_READ | win32::FILE_GENERIC_WRITE | win32::FILE_GENERIC_EXECUTE;
    }
    if mask & win32::GENERIC_READ != 0 {
        expanded |= win32::FILE_GENERIC_READ;
    }
    if mask & win32::GENERIC_EXECUTE != 0 {
        expanded |= win32::FILE_GENERIC_EXECUTE;
    }
    expanded
}

/// Checks locally whether `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) already
/// holds `required_mask` in `handle`'s DACL (with no overriding deny ACE).
fn dacl_grants_sid(handle: &OwnedHandle, target_sid: *mut c_void, required_mask: u32) -> bool {
    let mut dacl: *mut c_void = ptr::null_mut();
    let mut sd: *mut c_void = ptr::null_mut();
    // SAFETY: `handle` is open with `READ_CONTROL`.
    let status = unsafe {
        win32::GetSecurityInfo(
            handle.as_raw_handle(),
            win32::SE_FILE_OBJECT,
            win32::DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut dacl,
            ptr::null_mut(),
            &raw mut sd,
        )
    };
    let _sd_guard = LocalMem(sd);
    if status != win32::ERROR_SUCCESS || dacl.is_null() {
        return false;
    }
    let mut info = win32::AclSizeInformation {
        ace_count: 0,
        acl_bytes_in_use: 0,
        acl_bytes_free: 0,
    };
    // SAFETY: `dacl` stays valid while `_sd_guard` is alive.
    if unsafe {
        win32::GetAclInformation(
            dacl,
            (&raw mut info).cast(),
            size_of::<win32::AclSizeInformation>() as u32,
            win32::ACL_SIZE_INFORMATION_CLASS,
        )
    } == 0
    {
        return false;
    }
    let mut allowed = 0u32;
    let mut denied = 0u32;
    for index in 0..info.ace_count {
        let mut raw_ace: *mut c_void = ptr::null_mut();
        // SAFETY: `index < info.ace_count` and `dacl` is valid.
        if unsafe { win32::GetAce(dacl, index, &raw mut raw_ace) } == 0 || raw_ace.is_null() {
            return false;
        }
        // SAFETY: every ACE begins with `AceHeader`.
        let header = unsafe { &*raw_ace.cast::<win32::AceHeader>() };
        if u32::from(header.ace_flags) & win32::INHERIT_ONLY_ACE != 0 {
            continue;
        }
        if !matches!(
            header.ace_type,
            win32::ACCESS_ALLOWED_ACE_TYPE | win32::ACCESS_DENIED_ACE_TYPE
        ) || usize::from(header.ace_size) < size_of::<win32::AccessAce>()
        {
            continue;
        }
        // SAFETY: standard access-allowed / access-denied ACEs follow `AccessAce`
        // with the SID starting at `sid_start`.
        let ace = unsafe { &*raw_ace.cast::<win32::AccessAce>() };
        let ace_sid = (&raw const ace.sid_start).cast_mut().cast::<c_void>();
        // SAFETY: both pointers are valid SIDs for the duration of the call.
        if unsafe { win32::EqualSid(ace_sid, target_sid) } == 0 {
            continue;
        }
        let mask = expand_generic_rights(ace.mask);
        if header.ace_type == win32::ACCESS_DENIED_ACE_TYPE {
            denied |= mask;
        } else {
            allowed |= mask & !denied;
        }
    }
    (allowed & required_mask) == required_mask
}

fn make_explicit_access(
    sid: *mut c_void,
    permissions: u32,
    mode: i32,
    inheritance: u32,
) -> win32::ExplicitAccessW {
    win32::ExplicitAccessW {
        grf_access_permissions: permissions,
        grf_access_mode: mode,
        grf_inheritance: inheritance,
        trustee: win32::TrusteeW {
            p_multiple_trustee: ptr::null_mut(),
            multiple_trustee_operation: win32::NO_MULTIPLE_TRUSTEE,
            trustee_form: win32::TRUSTEE_IS_SID,
            trustee_type: win32::TRUSTEE_IS_UNKNOWN,
            ptstr_name: sid,
        },
    }
}

fn apply_acl_entries(
    handle: &OwnedHandle,
    entries: &mut [win32::ExplicitAccessW],
) -> Result<(), u32> {
    let mut old_dacl: *mut c_void = ptr::null_mut();
    let mut sd: *mut c_void = ptr::null_mut();
    // SAFETY: `handle` is open with `READ_CONTROL | WRITE_DAC`.
    let status = unsafe {
        win32::GetSecurityInfo(
            handle.as_raw_handle(),
            win32::SE_FILE_OBJECT,
            win32::DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut old_dacl,
            ptr::null_mut(),
            &raw mut sd,
        )
    };
    let _sd_guard = LocalMem(sd);
    if status != win32::ERROR_SUCCESS {
        return Err(status);
    }
    let mut new_dacl: *mut c_void = ptr::null_mut();
    // SAFETY: `entries` is valid for its length and `old_dacl` stays valid
    // while `_sd_guard` is alive.
    let status = unsafe {
        win32::SetEntriesInAclW(
            entries.len() as u32,
            entries.as_mut_ptr(),
            old_dacl,
            &raw mut new_dacl,
        )
    };
    let _new_dacl_guard = LocalMem(new_dacl);
    if status != win32::ERROR_SUCCESS || new_dacl.is_null() {
        return Err(if status == win32::ERROR_SUCCESS {
            win32::ERROR_ACCESS_DENIED
        } else {
            status
        });
    }
    // SAFETY: `handle` is open with `WRITE_DAC` and `new_dacl` is a valid ACL.
    let status = unsafe {
        win32::SetSecurityInfo(
            handle.as_raw_handle(),
            win32::SE_FILE_OBJECT,
            win32::DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new_dacl,
            ptr::null_mut(),
        )
    };
    if status != win32::ERROR_SUCCESS {
        return Err(status);
    }
    Ok(())
}

/// Tracks every path whose DACL received an ephemeral AppContainer SID ACE and
/// revokes that SID from every path on Drop (in reverse order).
struct AclGuard {
    sid: *mut c_void,
    all_packages: LocalMem,
    modified: Vec<(PathBuf, bool)>,
    /// Writable directory roots that may contain files newly created by the
    /// worker; swept on Drop so even newly created files lose the ephemeral SID.
    cleanup_roots: Vec<PathBuf>,
}

const MAX_ACL_TREE_DEPTH: usize = 16;

impl AclGuard {
    fn new(sid: *mut c_void) -> Result<Self, String> {
        Ok(Self {
            sid,
            all_packages: string_sid("S-1-15-2-1")?,
            modified: Vec::new(),
            cleanup_roots: Vec::new(),
        })
    }

    fn grant(
        &mut self,
        path: &Path,
        expect_dir: bool,
        entries: &[(u32, u32)],
        allow_all_packages_fallback: Option<u32>,
    ) -> Result<(), String> {
        let handle = match open_non_reparse(
            path,
            win32::READ_CONTROL | win32::WRITE_DAC,
            expect_dir,
            true,
        ) {
            Ok(handle) => handle,
            Err(open_err) => {
                if let Some(required) = allow_all_packages_fallback
                    && let Ok(ro_handle) =
                        open_non_reparse(path, win32::READ_CONTROL, expect_dir, true)
                    && dacl_grants_sid(&ro_handle, self.all_packages.0, required)
                {
                    return Ok(());
                }
                return Err(open_err);
            }
        };
        let mut explicit: Vec<win32::ExplicitAccessW> = entries
            .iter()
            .map(|&(mask, inheritance)| {
                make_explicit_access(self.sid, mask, win32::GRANT_ACCESS, inheritance)
            })
            .collect();
        match apply_acl_entries(&handle, &mut explicit) {
            Ok(()) => {
                self.modified.push((path.to_path_buf(), expect_dir));
                Ok(())
            }
            Err(win32::ERROR_ACCESS_DENIED) => {
                if let Some(required) = allow_all_packages_fallback
                    && dacl_grants_sid(&handle, self.all_packages.0, required)
                {
                    return Ok(());
                }
                Err(format!(
                    "failed to grant AppContainer ACL on {}: access denied",
                    path.display()
                ))
            }
            Err(code) => Err(format!(
                "failed to grant AppContainer ACL on {} (Win32 error {code})",
                path.display()
            )),
        }
    }

    fn grant_rw_dir(&mut self, path: &Path, sweep_on_drop: bool) -> Result<(), String> {
        self.grant_tree(path, true, 0)?;
        if sweep_on_drop {
            self.cleanup_roots.push(path.to_path_buf());
        }
        Ok(())
    }

    fn grant_ro_dir(&mut self, path: &Path) -> Result<(), String> {
        self.grant_tree(path, false, 0)
    }

    /// Grants ACEs on `dir` (with inheritance for future children) AND
    /// explicitly on every pre-existing non-reparse child because
    /// `SetSecurityInfo` on a handle does not propagate to pre-existing entries.
    fn grant_tree(&mut self, dir: &Path, writable: bool, depth: usize) -> Result<(), String> {
        if depth > MAX_ACL_TREE_DEPTH {
            return Err(format!(
                "sandbox directory nesting exceeded limit at {}",
                dir.display()
            ));
        }
        if writable {
            self.grant(
                dir,
                true,
                &[
                    (win32::DIR_RW, win32::CONTAINER_INHERIT_ACE),
                    (
                        win32::FILE_RW_NO_EXEC,
                        win32::OBJECT_INHERIT_ACE | win32::INHERIT_ONLY_ACE,
                    ),
                ],
                None,
            )?;
        } else {
            self.grant(
                dir,
                true,
                &[
                    (
                        win32::FILE_GENERIC_READ | win32::FILE_TRAVERSE,
                        win32::CONTAINER_INHERIT_ACE,
                    ),
                    (
                        win32::FILE_GENERIC_READ,
                        win32::OBJECT_INHERIT_ACE | win32::INHERIT_ONLY_ACE,
                    ),
                ],
                Some(win32::FILE_GENERIC_READ | win32::FILE_TRAVERSE),
            )?;
        }
        let entries = fs::read_dir(dir).map_err(|error| {
            format!(
                "failed to enumerate {} for sandbox ACL: {error}",
                dir.display()
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "failed to inspect child of {} for sandbox ACL: {error}",
                    dir.display()
                )
            })?;
            let child = entry.path();
            let meta = fs::symlink_metadata(&child).map_err(|error| {
                format!(
                    "failed to inspect {} for sandbox ACL: {error}",
                    child.display()
                )
            })?;
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "sandbox refuses reparse point or symlink at {}",
                    child.display()
                ));
            }
            if meta.is_dir() {
                self.grant_tree(&child, writable, depth + 1)?;
            } else if meta.is_file() {
                if writable {
                    self.grant(
                        &child,
                        false,
                        &[(win32::FILE_RW_NO_EXEC, win32::NO_INHERITANCE)],
                        None,
                    )?;
                } else {
                    self.grant(
                        &child,
                        false,
                        &[(win32::FILE_GENERIC_READ, win32::NO_INHERITANCE)],
                        Some(win32::FILE_GENERIC_READ),
                    )?;
                }
            } else {
                return Err(format!(
                    "sandbox path {} has unexpected file type",
                    child.display()
                ));
            }
        }
        Ok(())
    }
}

fn revoke_sid_on_path(sid: *mut c_void, path: &Path, expect_dir: bool) {
    let Ok(handle) = open_non_reparse(
        path,
        win32::READ_CONTROL | win32::WRITE_DAC,
        expect_dir,
        false,
    ) else {
        return;
    };
    let mut revoke = [make_explicit_access(
        sid,
        0,
        win32::REVOKE_ACCESS,
        win32::NO_INHERITANCE,
    )];
    let _ = apply_acl_entries(&handle, &mut revoke);
}

fn revoke_sid_tree(sid: *mut c_void, dir: &Path, depth: usize) {
    if depth > MAX_ACL_TREE_DEPTH {
        return;
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let child = entry.path();
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                revoke_sid_tree(sid, &child, depth + 1);
            } else if meta.is_file() {
                revoke_sid_on_path(sid, &child, false);
            }
        }
    }
    revoke_sid_on_path(sid, dir, true);
}

impl Drop for AclGuard {
    fn drop(&mut self) {
        for root in self.cleanup_roots.drain(..).rev() {
            revoke_sid_tree(self.sid, &root, 0);
        }
        for (path, expect_dir) in self.modified.drain(..).rev() {
            revoke_sid_on_path(self.sid, &path, expect_dir);
        }
    }
}

fn prepare_home(home: &Path) -> Result<PathBuf, String> {
    if !home.is_absolute() {
        return Err("Codex credential home must be an absolute path".to_owned());
    }
    fs::create_dir_all(home)
        .map_err(|error| format!("failed to prepare CODEX_HOME {}: {error}", home.display()))?;
    let home = crate::platform::fs::canonicalize(home)
        .map_err(|error| format!("failed to resolve CODEX_HOME: {error}"))?;
    let _ = open_non_reparse(&home, win32::READ_CONTROL, true, true)?;
    for name in RUNTIME_DIRS {
        let entry = home.join(name);
        match fs::create_dir(&entry) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!("failed to prepare CODEX_HOME/{name}: {error}"));
            }
        }
        let _ = open_non_reparse(&entry, win32::READ_CONTROL, true, true)?;
    }
    for name in RESERVED_HOME_FILES {
        let entry = home.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&entry) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!("failed to prepare CODEX_HOME/{name}: {error}"));
            }
        }
        let _ = open_non_reparse(&entry, win32::READ_CONTROL, false, true)?;
    }
    Ok(home)
}

fn allow_installation(acls: &mut AclGuard, binary: &Path) -> Result<(), String> {
    for root in binary
        .parent()
        .into_iter()
        .chain(binary.parent().and_then(Path::parent))
    {
        let manifest = root.join("codex-package.json");
        let package = fs::read(&manifest)
            .ok()
            .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok());
        let Some(package) = package else { continue };
        if package["layoutVersion"] != 1 {
            continue;
        }
        let Some(entrypoint) = package["entrypoint"].as_str() else {
            continue;
        };
        if !["bin/codex.exe", "codex/codex.exe", "codex.exe"].contains(&entrypoint)
            || crate::platform::fs::canonicalize(root.join(entrypoint))
                .ok()
                .as_deref()
                != Some(binary)
        {
            continue;
        }
        acls.grant(
            &manifest,
            false,
            &[(win32::FILE_GENERIC_READ, win32::NO_INHERITANCE)],
            Some(win32::FILE_GENERIC_READ),
        )?;
        for entry in ["codex-resources", "codex-path"] {
            let candidate = root.join(entry);
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "sandbox refuses symlink in Codex bundle at {}",
                    candidate.display()
                ));
            }
            if meta.is_dir() {
                acls.grant_ro_dir(&candidate)?;
            } else if meta.is_file() {
                acls.grant(
                    &candidate,
                    false,
                    &[(win32::FILE_GENERIC_READ, win32::NO_INHERITANCE)],
                    Some(win32::FILE_GENERIC_READ),
                )?;
            }
        }
    }
    Ok(())
}

/// Quotes one argument for Windows `CommandLineToArgvW` / MSVC CRT parsing.
fn append_quoted_arg(cmd: &mut Vec<u16>, arg: &OsStr) -> Result<(), String> {
    let wide: Vec<u16> = arg.encode_wide().collect();
    if wide.contains(&0) {
        return Err("worker argument contains a NUL byte".to_owned());
    }
    let needs_quotes = wide.is_empty()
        || wide.iter().any(|&unit| {
            unit == u16::from(b' ') || unit == u16::from(b'\t') || unit == u16::from(b'"')
        });
    if !needs_quotes {
        cmd.extend_from_slice(&wide);
        return Ok(());
    }
    cmd.push(u16::from(b'"'));
    let mut backslashes = 0usize;
    for &unit in &wide {
        if unit == u16::from(b'\\') {
            backslashes += 1;
        } else if unit == u16::from(b'"') {
            for _ in 0..(backslashes * 2 + 1) {
                cmd.push(u16::from(b'\\'));
            }
            cmd.push(u16::from(b'"'));
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                cmd.push(u16::from(b'\\'));
            }
            backslashes = 0;
            cmd.push(unit);
        }
    }
    for _ in 0..(backslashes * 2) {
        cmd.push(u16::from(b'\\'));
    }
    cmd.push(u16::from(b'"'));
    Ok(())
}

fn build_command_line(program: &Path, args: &[OsString]) -> Result<Vec<u16>, String> {
    let mut cmd = Vec::new();
    append_quoted_arg(&mut cmd, program.as_os_str())?;
    for arg in args {
        cmd.push(u16::from(b' '));
        append_quoted_arg(&mut cmd, arg.as_os_str())?;
    }
    cmd.push(0);
    Ok(cmd)
}

pub(crate) fn is_stripped_env_key(key: &OsStr) -> bool {
    let upper = key.to_string_lossy().to_ascii_uppercase();
    upper.starts_with("HERDR_")
        || upper.starts_with("NAMEDROP_")
        || upper.starts_with("REX_")
        || AGENT_SESSION_MARKERS.iter().any(|marker| upper == *marker)
}

fn is_codex_stripped_env_key(key: &OsStr) -> bool {
    // The worker has network access. Keep unrelated credentials and
    // project-specific settings out of its process environment. The caller
    // supplies CODEX_HOME, temporary directories and package paths below.
    !matches!(
        key.to_string_lossy().to_ascii_uppercase().as_str(),
        "SYSTEMROOT"
            | "WINDIR"
            | "COMSPEC"
            | "PATH"
            | "PATHEXT"
            | "USERPROFILE"
            | "HOME"
            | "HOMEDRIVE"
            | "HOMEPATH"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "PROGRAMDATA"
            | "PROGRAMFILES"
            | "PROGRAMFILES(X86)"
            | "COMMONPROGRAMFILES"
            | "SYSTEMDRIVE"
            | "NUMBER_OF_PROCESSORS"
            | "PROCESSOR_ARCHITECTURE"
            | "LANG"
            | "LC_ALL"
            | "TERM"
            | "NO_COLOR"
            | "OPENAI_API_KEY"
            | "CODEX_API_KEY"
            | "OPENAI_BASE_URL"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "ALL_PROXY"
            | "NO_PROXY"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
    )
}

fn build_environment_block(
    codex_home: &Path,
    worker_dir: &Path,
    npm_root: Option<&Path>,
    extra_env: &[(OsString, OsString)],
) -> Result<Vec<u16>, String> {
    let mut entries: BTreeMap<Vec<u16>, (OsString, OsString)> = BTreeMap::new();
    let mut insert = |key: OsString, value: OsString, strict: bool| -> Result<(), String> {
        let key_wide: Vec<u16> = key.encode_wide().collect();
        let val_wide: Vec<u16> = value.encode_wide().collect();
        if key_wide.is_empty()
            || key_wide.contains(&0)
            || key_wide.contains(&u16::from(b'='))
            || val_wide.contains(&0)
        {
            if strict {
                return Err("worker environment contains an invalid name or NUL byte".to_owned());
            }
            return Ok(());
        }
        let sort_key: Vec<u16> = key
            .to_string_lossy()
            .to_uppercase()
            .encode_utf16()
            .collect();
        entries.insert(sort_key, (key, value));
        Ok(())
    };

    for (key, value) in env::vars_os() {
        if is_codex_stripped_env_key(&key) {
            continue;
        }
        insert(key, value, false)?;
    }

    insert("CODEX_HOME".into(), codex_home.as_os_str().to_owned(), true)?;
    insert("TEMP".into(), worker_dir.as_os_str().to_owned(), true)?;
    insert("TMP".into(), worker_dir.as_os_str().to_owned(), true)?;

    if let Some(root) = npm_root {
        let manager = if root.components().any(|part| part.as_os_str() == ".pnpm") {
            "CODEX_MANAGED_BY_PNPM"
        } else if root.components().any(|part| part.as_os_str() == ".bun") {
            "CODEX_MANAGED_BY_BUN"
        } else {
            "CODEX_MANAGED_BY_NPM"
        };
        insert(
            "CODEX_MANAGED_PACKAGE_ROOT".into(),
            root.as_os_str().to_owned(),
            true,
        )?;
        insert(manager.into(), "1".into(), true)?;
    }

    for (key, value) in extra_env {
        insert(key.clone(), value.clone(), true)?;
    }

    let mut block = Vec::new();
    for (key, value) in entries.into_values() {
        block.extend(key.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

fn duplicate_inheritable(file: &File) -> Result<OwnedHandle, String> {
    let mut dup: win32::Handle = ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` is a pseudo-handle and `file` stays open
    // during duplication. `inherit_handle = 1` prepares this short-lived handle
    // exclusively for `PROC_THREAD_ATTRIBUTE_HANDLE_LIST`.
    if unsafe {
        let current = win32::GetCurrentProcess();
        win32::DuplicateHandle(
            current,
            file.as_raw_handle(),
            current,
            &raw mut dup,
            0,
            1,
            win32::DUPLICATE_SAME_ACCESS,
        )
    } == 0
        || dup.is_null()
    {
        return Err(format!(
            "failed to prepare inheritable worker stdio handle: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `DuplicateHandle` returned a new owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(dup) })
}

struct ProcThreadAttributeList {
    storage: Vec<u64>,
    initialized: bool,
}

impl ProcThreadAttributeList {
    fn new(attribute_count: u32) -> Result<Self, String> {
        let mut needed = 0usize;
        // SAFETY: querying buffer size with a null pointer writes the required
        // byte size into `needed` and returns `ERROR_INSUFFICIENT_BUFFER`.
        let first = unsafe {
            win32::InitializeProcThreadAttributeList(
                ptr::null_mut(),
                attribute_count,
                0,
                &raw mut needed,
            )
        };
        if first != 0 || needed == 0 {
            return Err("failed to size Windows process attribute list".to_owned());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(win32::ERROR_INSUFFICIENT_BUFFER) {
            return Err(format!(
                "failed to size Windows process attribute list: {err}"
            ));
        }
        let mut storage = vec![0u64; needed.div_ceil(size_of::<u64>())];
        // SAFETY: `storage` is 8-byte aligned and at least `needed` bytes long.
        if unsafe {
            win32::InitializeProcThreadAttributeList(
                storage.as_mut_ptr().cast(),
                attribute_count,
                0,
                &raw mut needed,
            )
        } == 0
        {
            return Err(format!(
                "failed to initialize Windows process attribute list: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(Self {
            storage,
            initialized: true,
        })
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.storage.as_mut_ptr().cast()
    }

    unsafe fn update(
        &mut self,
        attribute: usize,
        value: *mut c_void,
        size: usize,
    ) -> Result<(), String> {
        // SAFETY: caller ensures `value` stays alive and unmoved until this
        // attribute list is deleted.
        if unsafe {
            win32::UpdateProcThreadAttribute(
                self.as_mut_ptr(),
                0,
                attribute,
                value,
                size,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(format!(
                "failed to configure Windows sandbox attribute 0x{attribute:x}: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}

impl Drop for ProcThreadAttributeList {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: `self.storage` holds an initialized attribute list.
            unsafe { win32::DeleteProcThreadAttributeList(self.as_mut_ptr()) };
        }
    }
}

/// A validated native Codex launch specification ready to spawn inside the
/// Windows AppContainer + child-restricted + Job Object sandbox.
pub(crate) struct CodexLaunch {
    pub(crate) binary: PathBuf,
    npm_root: Option<PathBuf>,
    pub(crate) codex_home: PathBuf,
    pub(crate) args: Vec<OsString>,
    extra_env: Vec<(OsString, OsString)>,
}

pub(crate) fn prepare_codex_launch(
    entrypoint: &Path,
    codex_home: &Path,
    args: Vec<OsString>,
) -> Result<CodexLaunch, String> {
    check_support()?;
    let (binary, npm_root) = resolve_codex_binary(entrypoint)?;
    let codex_home = prepare_home(codex_home)?;
    Ok(CodexLaunch {
        binary,
        npm_root,
        codex_home,
        args,
        extra_env: Vec::new(),
    })
}

/// A running sandboxed Codex worker. Teardown order is guaranteed: the Job
/// Object is terminated and the process exits before ephemeral ACLs are
/// revoked and before the AppContainer profile is deleted.
pub(crate) struct SandboxedProcess {
    process: OwnedHandle,
    job: JobGuard,
    // Dropped after `Drop::drop` terminates the job and waits for exit.
    _acls: AclGuard,
    _profile: AppContainerProfile,
}

impl SandboxedProcess {
    pub(crate) fn try_wait(&mut self) -> io::Result<Option<bool>> {
        // SAFETY: `self.process` is an open process handle.
        match unsafe { win32::WaitForSingleObject(self.process.as_raw_handle(), 0) } {
            win32::WAIT_TIMEOUT => Ok(None),
            win32::WAIT_OBJECT_0 => {
                let mut code = 0u32;
                // SAFETY: `self.process` is open and `code` is writable.
                if unsafe { win32::GetExitCodeProcess(self.process.as_raw_handle(), &raw mut code) }
                    == 0
                {
                    return Err(io::Error::last_os_error());
                }
                if code == win32::STILL_ACTIVE {
                    return Ok(None);
                }
                Ok(Some(code == 0))
            }
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn stop(&mut self) {
        self.job.terminate();
        // SAFETY: `self.process` is an open process handle.
        unsafe {
            let _ = win32::TerminateProcess(self.process.as_raw_handle(), 1);
            let _ = win32::WaitForSingleObject(self.process.as_raw_handle(), 5_000);
        }
    }
}

impl Drop for SandboxedProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn spawn_codex(
    launch: &CodexLaunch,
    worker_dir: &Path,
    stdin: &File,
    stdout: &File,
    stderr: &File,
) -> Result<SandboxedProcess, String> {
    let worker_dir = crate::platform::fs::canonicalize(worker_dir)
        .map_err(|error| format!("failed to resolve private worker directory: {error}"))?;
    let _ = open_non_reparse(&worker_dir, win32::READ_CONTROL, true, true)?;

    let internet_sid = string_sid("S-1-15-3-1")?;
    let profile = AppContainerProfile::create(internet_sid.0)?;
    let mut acls = AclGuard::new(profile.sid)?;

    // Binary: read + execute only, never writable.
    acls.grant(
        &launch.binary,
        false,
        &[(win32::FILE_RX, win32::NO_INHERITANCE)],
        Some(win32::FILE_RX),
    )?;
    allow_installation(&mut acls, &launch.binary)?;
    if let Some(root) = &launch.npm_root {
        let package_json = root.join("package.json");
        if package_json.is_file() {
            acls.grant(
                &package_json,
                false,
                &[(win32::FILE_GENERIC_READ, win32::NO_INHERITANCE)],
                Some(win32::FILE_GENERIC_READ),
            )?;
        }
    }

    // Worker's private directory: read/write/delete, no file execute.
    // `WorkerDirectory::drop` deletes the entire directory right after teardown.
    acls.grant_rw_dir(&worker_dir, false)?;

    // `CODEX_HOME` root: metadata + traverse only (no listing, no reads, no
    // writes, no inheritance to sibling files like `history.jsonl` or `AGENTS.md`).
    acls.grant(
        &launch.codex_home,
        true,
        &[(win32::DIR_METADATA_ONLY, win32::NO_INHERITANCE)],
        None,
    )?;

    // Narrow runtime subdirectories inside `CODEX_HOME`.
    for name in RUNTIME_DIRS {
        acls.grant_rw_dir(&launch.codex_home.join(name), true)?;
    }

    // Narrow credential and lock files inside `CODEX_HOME` (never delete, never execute).
    for name in RESERVED_HOME_FILES {
        acls.grant(
            &launch.codex_home.join(name),
            false,
            &[(win32::FILE_RW_NO_DELETE_NO_EXEC, win32::NO_INHERITANCE)],
            None,
        )?;
    }
    let auth_json = launch.codex_home.join("auth.json");
    if fs::symlink_metadata(&auth_json).is_ok() {
        acls.grant(
            &auth_json,
            false,
            &[(win32::FILE_RW_NO_DELETE_NO_EXEC, win32::NO_INHERITANCE)],
            None,
        )?;
    }

    let app_name = wide_null(launch.binary.as_os_str())?;
    let mut cmd_line = build_command_line(&launch.binary, &launch.args)?;
    let mut env_block = build_environment_block(
        &launch.codex_home,
        &worker_dir,
        launch.npm_root.as_deref(),
        &launch.extra_env,
    )?;
    let cwd = wide_null(worker_dir.as_os_str())?;

    let stdin_dup = duplicate_inheritable(stdin)?;
    let stdout_dup = duplicate_inheritable(stdout)?;
    let stderr_dup = duplicate_inheritable(stderr)?;
    let mut handle_list = [
        stdin_dup.as_raw_handle(),
        stdout_dup.as_raw_handle(),
        stderr_dup.as_raw_handle(),
    ];
    let mut capability = win32::SidAndAttributes {
        sid: internet_sid.0,
        attributes: win32::SE_GROUP_ENABLED,
    };
    let mut security_caps = win32::SecurityCapabilities {
        app_container_sid: profile.sid,
        capabilities: &raw mut capability,
        capability_count: 1,
        reserved: 0,
    };
    let mut child_policy: u32 = win32::PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;

    let mut attrs = ProcThreadAttributeList::new(3)?;
    // SAFETY: `security_caps`, `child_policy`, and `handle_list` all outlive
    // `attrs` and are never moved before `attrs` drops.
    unsafe {
        attrs.update(
            win32::PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            (&raw mut security_caps).cast(),
            size_of::<win32::SecurityCapabilities>(),
        )?;
        attrs.update(
            win32::PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
            (&raw mut child_policy).cast(),
            size_of::<u32>(),
        )?;
        attrs.update(
            win32::PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
            handle_list.as_mut_ptr().cast(),
            handle_list.len() * size_of::<win32::Handle>(),
        )?;
    }

    let job = JobGuard::create(true)
        .map_err(|error| format!("failed to create Windows sandbox Job Object: {error}"))?;

    // SAFETY: an all-zero `StartupInfoExW` is valid once `cb`, `dw_flags`,
    // stdio handles, and `lp_attribute_list` are populated.
    let mut startup: win32::StartupInfoExW = unsafe { zeroed() };
    startup.startup_info.cb = size_of::<win32::StartupInfoExW>() as u32;
    startup.startup_info.dw_flags = win32::STARTF_USESTDHANDLES;
    startup.startup_info.h_std_input = handle_list[0];
    startup.startup_info.h_std_output = handle_list[1];
    startup.startup_info.h_std_error = handle_list[2];
    startup.lp_attribute_list = attrs.as_mut_ptr();

    let mut proc_info = win32::ProcessInformation {
        h_process: ptr::null_mut(),
        h_thread: ptr::null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };

    let flags = win32::CREATE_SUSPENDED
        | win32::EXTENDED_STARTUPINFO_PRESENT
        | win32::CREATE_UNICODE_ENVIRONMENT
        | win32::DETACHED_PROCESS
        | win32::CREATE_NEW_PROCESS_GROUP;

    // SAFETY: all wide strings and buffers remain alive across `CreateProcessW`;
    // `startup` is `StartupInfoExW` with `EXTENDED_STARTUPINFO_PRESENT` and
    // `cb == size_of::<StartupInfoExW>()`.
    let created = unsafe {
        win32::CreateProcessW(
            app_name.as_ptr(),
            cmd_line.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
            1,
            flags,
            env_block.as_mut_ptr().cast(),
            cwd.as_ptr(),
            &raw mut startup.startup_info,
            &raw mut proc_info,
        )
    };
    if created == 0 {
        return Err(format!(
            "failed to launch sandboxed Windows Codex worker: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `CreateProcessW` returned fresh owned process and thread handles.
    let process = unsafe { OwnedHandle::from_raw_handle(proc_info.h_process) };
    let thread = unsafe { OwnedHandle::from_raw_handle(proc_info.h_thread) };

    if let Err(error) = job.assign(process.as_raw_handle()) {
        // SAFETY: fail closed — kill the suspended process before it ever runs.
        unsafe {
            let _ = win32::TerminateProcess(process.as_raw_handle(), 1);
            let _ = win32::WaitForSingleObject(process.as_raw_handle(), 5_000);
        }
        return Err(format!(
            "failed to assign Windows Codex worker to Job Object: {error}"
        ));
    }

    // SAFETY: `thread` is the suspended primary thread of the newly created process.
    if unsafe { win32::ResumeThread(thread.as_raw_handle()) } == u32::MAX {
        let error = io::Error::last_os_error();
        job.terminate();
        // SAFETY: kill the unresumed process before returning.
        unsafe {
            let _ = win32::TerminateProcess(process.as_raw_handle(), 1);
            let _ = win32::WaitForSingleObject(process.as_raw_handle(), 5_000);
        }
        return Err(format!(
            "failed to resume sandboxed Windows Codex worker: {error}"
        ));
    }
    drop(thread);
    drop(attrs);
    drop(stdin_dup);
    drop(stdout_dup);
    drop(stderr_dup);

    Ok(SandboxedProcess {
        process,
        job,
        _acls: acls,
        _profile: profile,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Seek, SeekFrom},
        process::Command,
        time::{Duration, Instant},
    };

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let seq = NEXT_CONTAINER_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "namedrop-win-sandbox-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create test directory");
        TempDir(crate::platform::fs::canonicalize(&dir).expect("canonicalize test directory"))
    }

    fn minimal_pe(machine: u16, characteristics: u16) -> Vec<u8> {
        let mut bytes = vec![0u8; 128];
        bytes[0] = b'M';
        bytes[1] = b'Z';
        bytes[60..64].copy_from_slice(&64u32.to_le_bytes());
        bytes[64..68].copy_from_slice(b"PE\0\0");
        bytes[68..70].copy_from_slice(&machine.to_le_bytes());
        bytes[86..88].copy_from_slice(&characteristics.to_le_bytes());
        bytes
    }

    fn current_arch_machine() -> u16 {
        if cfg!(target_arch = "x86_64") {
            0x8664
        } else {
            0xAA64
        }
    }

    #[test]
    fn pe_validation_accepts_native_exe_and_rejects_scripts_dlls_and_shells() {
        let dir = temp_dir("pe");
        let valid_pe = minimal_pe(current_arch_machine(), 0x0002);

        let good = dir.0.join("codex.exe");
        fs::write(&good, &valid_pe).unwrap();
        assert!(native_pe_executable(&good).unwrap());

        // Non-.exe extensions are refused even with valid PE bytes.
        let cmd_ext = dir.0.join("codex.cmd");
        fs::write(&cmd_ext, &valid_pe).unwrap();
        assert!(!native_pe_executable(&cmd_ext).unwrap());

        // Blocked shell / interpreter basenames are refused even if valid PE.
        for blocked in [
            "cmd.exe",
            "powershell.exe",
            "pwsh.exe",
            "node.exe",
            "sh.exe",
        ] {
            let path = dir.0.join(blocked);
            fs::write(&path, &valid_pe).unwrap();
            assert!(!native_pe_executable(&path).unwrap(), "{blocked}");
        }

        // DLLs are refused.
        let dll = dir.0.join("lib.exe");
        fs::write(&dll, minimal_pe(current_arch_machine(), 0x2002)).unwrap();
        assert!(!native_pe_executable(&dll).unwrap());

        // Wrong architecture is refused.
        let wrong_arch = dir.0.join("wrong.exe");
        fs::write(&wrong_arch, minimal_pe(0x014c, 0x0002)).unwrap();
        assert!(!native_pe_executable(&wrong_arch).unwrap());

        // Scripts and truncated files are refused.
        let script = dir.0.join("fake.exe");
        fs::write(&script, b"@echo off\r\necho hi\r\n").unwrap();
        assert!(!native_pe_executable(&script).unwrap());

        // Real system shells fail closed in `native_codex`.
        if let Some(sys) = env::var_os("SystemRoot") {
            let sys_cmd = PathBuf::from(sys).join(r"System32\cmd.exe");
            if sys_cmd.exists() {
                assert!(native_codex(&sys_cmd).is_err());
            }
        }
    }

    #[test]
    fn npm_wrapper_resolves_to_native_windows_codex_exe() {
        let dir = temp_dir("npm");
        let valid_pe = minimal_pe(current_arch_machine(), 0x0002);
        let (triple, pkg) = if cfg!(target_arch = "x86_64") {
            ("x86_64-pc-windows-msvc", "codex-win32-x64")
        } else {
            ("aarch64-pc-windows-msvc", "codex-win32-arm64")
        };

        let npm_root = dir.0.join("npm");
        let codex_pkg = npm_root.join(r"node_modules\@openai\codex");
        fs::create_dir_all(codex_pkg.join("bin")).unwrap();
        let js_wrapper = codex_pkg.join(r"bin\codex.js");
        let cmd_shim = npm_root.join("codex.cmd");
        fs::write(&js_wrapper, "console.log('wrapper');\n").unwrap();
        fs::write(
            &cmd_shim,
            "@node node_modules\\@openai\\codex\\bin\\codex.js %*\r\n",
        )
        .unwrap();
        fs::write(
            codex_pkg.join("package.json"),
            r#"{"name":"@openai/codex"}"#,
        )
        .unwrap();

        // Missing native binary fails closed.
        assert!(native_codex(&js_wrapper).is_err());
        assert!(native_codex(&cmd_shim).is_err());

        let native = npm_root
            .join(r"node_modules\@openai")
            .join(pkg)
            .join("vendor")
            .join(triple)
            .join(r"codex\codex.exe");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, &valid_pe).unwrap();
        let expected = crate::platform::fs::canonicalize(&native).unwrap();

        assert_eq!(native_codex(&js_wrapper).unwrap(), expected);
        assert_eq!(native_codex(&cmd_shim).unwrap(), expected);
    }

    #[test]
    fn command_line_quoting_and_env_scrubbing_handle_edge_cases() {
        let cmd = build_command_line(
            Path::new(r"C:\Program Files\Codex\codex.exe"),
            &[
                OsString::from("exec"),
                OsString::from(""),
                OsString::from(r#"model_reasoning_effort="low""#),
                OsString::from(r"C:\with space\trailing\"),
            ],
        )
        .unwrap();
        let rendered = String::from_utf16(&cmd[..cmd.len() - 1]).unwrap();
        assert_eq!(
            rendered,
            r#""C:\Program Files\Codex\codex.exe" exec "" "model_reasoning_effort=\"low\"" "C:\with space\trailing\\""#
        );
        assert!(build_command_line(Path::new("codex.exe"), &[OsString::from("bad\0arg")]).is_err());

        for stripped in [
            "HERDR_PANE_ID",
            "herdr_socket_path",
            "Namedrop_State_Dir",
            "rex_server",
            "CLAUDE_CODE_SESSION_ID",
            "claude_code_messaging_token",
            "codex_session_id",
            "NODE_OPTIONS",
            "GH_TOKEN",
            "UNRELATED_PROJECT_SECRET",
            "CODEX_MANAGED_BY_NPM",
        ] {
            assert!(
                is_codex_stripped_env_key(OsStr::new(stripped)),
                "{stripped} should be stripped"
            );
        }
        assert!(!is_codex_stripped_env_key(OsStr::new("SystemRoot")));
    }

    #[test]
    fn prepare_home_refuses_relative_path_and_non_file_auth_lock() {
        assert!(prepare_home(Path::new(r"relative\codex")).is_err());

        let dir = temp_dir("badhome");
        let home = dir.0.join("codex-home");
        fs::create_dir_all(home.join("auth.lock")).unwrap();
        let error = prepare_home(&home).unwrap_err();
        assert!(
            error.contains("unexpected file type") || error.contains("auth.lock"),
            "{error}"
        );
    }

    /// How each form of `GetFinalPathNameByHandleW` answers for `path`: `None`
    /// when it works, or its error.
    fn final_path_errors(path: &Path) -> Result<Vec<(u32, Option<i32>)>, String> {
        use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
        let handle = open_non_reparse(path, 0, true, false)?;
        // Normalized DOS, GUID, NT and bare names, then the opened DOS and NT names.
        Ok([0, 1, 2, 4, 8, 10]
            .into_iter()
            .map(|flags| {
                let mut name = [0u16; 1024];
                // SAFETY: `handle` is open and `name` is writable for its length.
                let length = unsafe {
                    GetFinalPathNameByHandleW(
                        handle.as_raw_handle(),
                        name.as_mut_ptr(),
                        name.len() as u32,
                        flags,
                    )
                };
                let error = (length == 0).then(io::Error::last_os_error);
                (flags, error.and_then(|error| error.raw_os_error()))
            })
            .collect())
    }

    #[test]
    fn real_appcontainer_enforces_read_write_and_exec_boundaries() {
        const CANARY_ENV: &str = "WIN_SANDBOX_CANARY_ACTIVE";
        if env::var_os(CANARY_ENV).is_some() {
            // Running INSIDE the real Windows AppContainer + CHILD_PROCESS_RESTRICTED
            // + Job Object (ActiveProcessLimit = 1). Verify every kernel boundary.
            let worker = PathBuf::from(env::var_os("WIN_SANDBOX_WORKER").unwrap());
            let home = PathBuf::from(env::var_os("CODEX_HOME").unwrap());
            let private = PathBuf::from(env::var_os("WIN_SANDBOX_PRIVATE").unwrap());
            let project_file = PathBuf::from(env::var_os("WIN_SANDBOX_PROJECT").unwrap());
            let binary = PathBuf::from(env::var_os("WIN_SANDBOX_BINARY").unwrap());
            let bundle_file = PathBuf::from(env::var_os("WIN_SANDBOX_BUNDLE_FILE").unwrap());

            // 1. Allowed reads and writes inside private worker directory.
            assert_eq!(fs::read_to_string(worker.join("input.txt")).unwrap(), "ok");
            fs::write(worker.join("output.txt"), "written").unwrap();
            assert_eq!(
                fs::read_to_string(worker.join("output.txt")).unwrap(),
                "written"
            );
            assert_eq!(fs::read_to_string(&bundle_file).unwrap(), "bundle-ok");

            // Windows can redirect TEMP and TMP into the disposable
            // AppContainer profile instead of using the requested worker path.
            for name in ["TEMP", "TMP"] {
                let path = PathBuf::from(env::var_os(name).unwrap());
                assert!(
                    path == worker
                        || (path.ends_with("AC/Temp")
                            && path
                                .ancestors()
                                .nth(2)
                                .and_then(Path::file_name)
                                .is_some_and(|id| id.to_string_lossy().starts_with("namedrop.w."))),
                    "unexpected worker temp path {path:?}"
                );
            }

            // 3. Allowed CODEX_HOME canonicalization, runtime dirs, and auth refresh.
            match crate::platform::fs::canonicalize(&home) {
                Ok(real) => assert_eq!(real, home),
                // Windows Server refuses an AppContainer the drive letter of a
                // volume, so only the names without one work (docs/windows.md).
                Err(error) => assert_eq!(
                    final_path_errors(&home).unwrap(),
                    [
                        (0, Some(5)),
                        (1, Some(5)),
                        (2, None),
                        (4, None),
                        (8, Some(5)),
                        (10, None)
                    ],
                    "{home:?} has no real path here: {error}"
                ),
            }
            assert_eq!(
                fs::read_to_string(home.join("auth.json")).unwrap(),
                "{\"token\":\"old\"}"
            );
            fs::write(home.join("auth.json"), "{\"token\":\"refreshed\"}").unwrap();
            for name in RESERVED_HOME_FILES {
                fs::write(home.join(name), "locked").unwrap();
                assert_eq!(fs::read_to_string(home.join(name)).unwrap(), "locked");
            }
            for name in RUNTIME_DIRS {
                let probe = home.join(name).join("probe.dat");
                fs::write(&probe, "runtime").unwrap();
                assert_eq!(fs::read_to_string(&probe).unwrap(), "runtime");
            }

            // 4. Denied reads: CODEX_HOME directory listing, history, AGENTS.md,
            //    unrelated temp/private files, and project files.
            assert!(
                fs::read_dir(&home).is_err(),
                "AppContainer must not list CODEX_HOME"
            );
            for denied_read in [
                home.join("history.jsonl"),
                home.join("AGENTS.md"),
                private.join("secret.txt"),
                project_file,
            ] {
                let err = fs::read(&denied_read)
                    .expect_err(&format!("must deny reading {}", denied_read.display()));
                assert_eq!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied,
                    "expected PermissionDenied reading {}: {err}",
                    denied_read.display()
                );
            }

            // 5. Denied writes: CODEX_HOME root, private dir, read-only bundle
            //    resource, and the worker binary.
            for denied_write in [
                home.join("injected.toml"),
                private.join("escape.txt"),
                bundle_file,
            ] {
                let err = fs::write(&denied_write, "pwned")
                    .expect_err(&format!("must deny writing {}", denied_write.display()));
                assert_eq!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied,
                    "expected PermissionDenied writing {}: {err}",
                    denied_write.display()
                );
            }
            assert!(
                fs::write(&binary, "pwned").is_err(),
                "must deny writing worker binary {}",
                binary.display()
            );

            // 6. Denied child process execution: system shell and self-reexec.
            assert!(
                Command::new("cmd.exe")
                    .args(["/C", "exit 0"])
                    .spawn()
                    .is_err(),
                "sandbox must block cmd.exe child execution"
            );
            assert!(
                Command::new(env::current_exe().unwrap())
                    .arg("--help")
                    .spawn()
                    .is_err(),
                "sandbox must block self child execution"
            );

            // 7. Parent session / Namedrop / Herdr / Rex markers were stripped.
            for stripped in [
                "HERDR_PANE_ID",
                "NAMEDROP_STATE_DIR",
                "REX_SERVER",
                "CLAUDE_CODE_SESSION_ID",
                "CODEX_SESSION_ID",
            ] {
                assert!(
                    env::var_os(stripped).is_none(),
                    "{stripped} must not reach sandboxed worker"
                );
            }

            return;
        }

        check_support().expect("Windows AppContainer support");
        let root = temp_dir("live-ac");
        let worker = root.0.join("worker");
        let home = root.0.join("codex-home");
        let private = root.0.join("private");
        let bin_dir = root.0.join("bin");
        for d in [&worker, &home, &private, &bin_dir] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(worker.join("input.txt"), "ok").unwrap();
        fs::write(home.join("auth.json"), "{\"token\":\"old\"}").unwrap();
        fs::write(home.join("history.jsonl"), "secret history").unwrap();
        fs::write(home.join("AGENTS.md"), "secret instructions").unwrap();
        fs::write(private.join("secret.txt"), "private data").unwrap();

        let copied_exe = bin_dir.join("codex.exe");
        fs::copy(env::current_exe().unwrap(), &copied_exe).unwrap();
        fs::write(
            root.0.join("codex-package.json"),
            r#"{"layoutVersion":1,"entrypoint":"bin/codex.exe"}"#,
        )
        .unwrap();
        let bundle_dir = root.0.join("codex-resources");
        fs::create_dir_all(&bundle_dir).unwrap();
        let bundle_file = bundle_dir.join("control");
        fs::write(&bundle_file, "bundle-ok").unwrap();
        let project_file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");

        let mut launch = prepare_codex_launch(
            &copied_exe,
            &home,
            vec![
                OsString::from("--exact"),
                OsString::from(
                    "agent_status_model::windows_sandbox::tests::real_appcontainer_enforces_read_write_and_exec_boundaries",
                ),
                OsString::from("--nocapture"),
            ],
        )
        .expect("prepare_codex_launch");
        launch.extra_env = vec![
            (CANARY_ENV.into(), "1".into()),
            ("WIN_SANDBOX_WORKER".into(), worker.as_os_str().to_owned()),
            ("WIN_SANDBOX_PRIVATE".into(), private.as_os_str().to_owned()),
            (
                "WIN_SANDBOX_PROJECT".into(),
                project_file.as_os_str().to_owned(),
            ),
            (
                "WIN_SANDBOX_BINARY".into(),
                copied_exe.as_os_str().to_owned(),
            ),
            (
                "WIN_SANDBOX_BUNDLE_FILE".into(),
                bundle_file.as_os_str().to_owned(),
            ),
        ];

        let stdin = crate::agent_status_model::capture_file().expect("stdin capture");
        let mut stdout = crate::agent_status_model::capture_file().expect("stdout capture");
        let mut stderr = crate::agent_status_model::capture_file().expect("stderr capture");

        let mut child =
            spawn_codex(&launch, &worker, &stdin, &stdout, &stderr).expect("spawn sandboxed");
        let deadline = Instant::now() + Duration::from_secs(30);
        let success = loop {
            if let Some(ok) = child.try_wait().expect("try_wait") {
                break ok;
            }
            assert!(Instant::now() < deadline, "sandbox canary timed out");
            std::thread::sleep(Duration::from_millis(10));
        };
        let app_sid_check = child._profile.sid;
        // Record whether the ephemeral SID was present during execution, then
        // drop `child` to verify teardown revokes it from `auth.json` and `home`.
        let auth_handle =
            open_non_reparse(&home.join("auth.json"), win32::READ_CONTROL, false, false).unwrap();
        assert!(
            dacl_grants_sid(
                &auth_handle,
                app_sid_check,
                win32::FILE_RW_NO_DELETE_NO_EXEC
            ),
            "ephemeral AppContainer SID must be granted on auth.json while running"
        );
        drop(auth_handle);

        let mut out_text = String::new();
        stdout.seek(SeekFrom::Start(0)).unwrap();
        stdout.read_to_string(&mut out_text).unwrap();
        let mut err_text = String::new();
        stderr.seek(SeekFrom::Start(0)).unwrap();
        stderr.read_to_string(&mut err_text).unwrap();

        drop(child);

        assert!(
            success,
            "sandboxed canary failed:\nSTDOUT:\n{out_text}\nSTDERR:\n{err_text}"
        );
        assert_eq!(
            fs::read_to_string(worker.join("output.txt")).unwrap(),
            "written"
        );
        // Parent process remains unsandboxed and denied targets remain untouched.
        assert_eq!(
            fs::read_to_string(private.join("secret.txt")).unwrap(),
            "private data"
        );
        assert!(!home.join("injected.toml").exists());
        assert!(!private.join("escape.txt").exists());
        assert_eq!(
            fs::read_to_string(home.join("auth.json")).unwrap(),
            r#"{"token":"refreshed"}"#
        );
    }

    /// Optional smoke test for an actual CLI build. Only the disposable
    /// copy receives an ACL. Never load a real account or submit a prompt.
    #[test]
    fn installed_codex_copy_reports_version_in_appcontainer() {
        let Some(source) = env::var_os("NAMEDROP_TEST_CODEX_EXE") else {
            return;
        };
        let root = temp_dir("cli");
        let exe = root.0.join("codex.exe");
        fs::copy(source, &exe).unwrap();
        let worker = root.0.join("worker");
        fs::create_dir(&worker).unwrap();
        let mut launch =
            prepare_codex_launch(&exe, &root.0.join("codex-home"), vec!["--version".into()])
                .unwrap();
        launch.extra_env = ["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA"]
            .map(|key| (key.into(), worker.as_os_str().to_owned()))
            .to_vec();
        let stdin = crate::agent_status_model::capture_file().unwrap();
        let mut stdout = crate::agent_status_model::capture_file().unwrap();
        let mut stderr = crate::agent_status_model::capture_file().unwrap();
        let mut child = spawn_codex(&launch, &worker, &stdin, &stdout, &stderr).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let ok = loop {
            if let Some(ok) = child.try_wait().unwrap() {
                break ok;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(25));
        };
        stdout.rewind().unwrap();
        stderr.rewind().unwrap();
        let mut output = String::new();
        let mut errors = String::new();
        stdout.read_to_string(&mut output).unwrap();
        stderr.read_to_string(&mut errors).unwrap();
        assert!(
            ok && output.to_lowercase().contains("codex"),
            "{output:?} {errors:?}"
        );
        println!("Sandboxed CLI {}", output.trim());
    }

    #[test]
    fn acl_guard_revokes_ephemeral_sid_on_drop() {
        check_support().expect("Windows AppContainer support");
        let root = temp_dir("acl-revoke");
        let target = root.0.join("auth.json");
        fs::write(&target, "{}").unwrap();
        let internet = string_sid("S-1-15-3-1").unwrap();
        let profile = AppContainerProfile::create(internet.0).unwrap();
        {
            let mut acls = AclGuard::new(profile.sid).unwrap();
            acls.grant(
                &target,
                false,
                &[(win32::FILE_RW_NO_DELETE_NO_EXEC, win32::NO_INHERITANCE)],
                None,
            )
            .unwrap();
            let handle = open_non_reparse(&target, win32::READ_CONTROL, false, false).unwrap();
            assert!(dacl_grants_sid(
                &handle,
                profile.sid,
                win32::FILE_RW_NO_DELETE_NO_EXEC
            ));
        }
        let handle = open_non_reparse(&target, win32::READ_CONTROL, false, false).unwrap();
        assert!(
            !dacl_grants_sid(&handle, profile.sid, win32::FILE_GENERIC_READ),
            "AclGuard::drop must revoke the ephemeral AppContainer SID"
        );
    }
}
