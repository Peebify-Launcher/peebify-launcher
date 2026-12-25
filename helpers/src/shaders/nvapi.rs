// ------------ NVIDIA Driver Settings ------------
// Reads and sets the global NVIDIA shader cache size through System32's nvapi64.dll (MiB; 0 off, all ones unlimited,
// absent the default). Saving needs admin rights.

use core::ffi::c_void;

pub const UNLIMITED: u32 = 0xFFFF_FFFF;
const MIB: u64 = 1 << 20;

const CACHE_SETTING_NAME: &str = "Shader disk cache maximum size";
const KNOWN_CACHE_ID: u32 = 0x00AC_8497;
const SETTING_SIZE: usize = 12320;
const OFF_ID: usize = 4100;
const OFF_TYPE: usize = 4104;
const OFF_IS_PREDEFINED: usize = 4112;
const OFF_CURRENT: usize = 8220;
const VALUES_SIZE: usize = 12 + 4100 * 101;
const NOT_FOUND: i32 = -160;
const INVALID_USER_PRIVILEGE: i32 = -137;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    pub raw: u32,
    pub is_default: bool,
}

impl Limit {
    // Gives the cache limit in bytes, or none when it is unlimited.
    pub fn bytes(self) -> Option<u64> {
        (self.raw != UNLIMITED).then(|| self.raw as u64 * MIB)
    }

    // Tells whether the limit turns the shader cache off.
    pub fn off(self) -> bool {
        self.raw == 0
    }
}

// Words a failed driver call with its code and the driver's name for it when there is one.
fn failure_text(what: &str, code: i32, name: Option<&str>) -> String {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => format!("{what} failed: {code} {name}"),
        None => format!("{what} failed: {code}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum WriteError {
    NeedsAdministrator,
    Failed(String),
}

#[cfg(windows)]
pub use imp::{read_cache_limit, write_cache_limit};

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;

    use super::*;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

    type Query = unsafe extern "C" fn(u32) -> *const c_void;

    static LOADED: OnceLock<Api> = OnceLock::new();

    #[derive(Clone, Copy)]
    struct Api {
        query: Query,
    }

    // Gives the loaded NVIDIA driver interface, loading and initializing it once.
    fn api() -> Result<Api, String> {
        if let Some(api) = LOADED.get() {
            return Ok(*api);
        }
        let api = Api::load()?;
        Ok(*LOADED.get_or_init(|| api))
    }

    impl Api {
        // Loads nvapi64.dll from System32 and initializes it, saying when the PC has no NVIDIA driver.
        fn load() -> Result<Api, String> {
            let name = crate::common::wide("nvapi64.dll");
            let module = unsafe { LoadLibraryExW(name.as_ptr(), core::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
            if module.is_null() {
                return Err("this PC has no NVIDIA driver".into());
            }
            let query = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr() as *const u8) }
                .ok_or("the NVIDIA driver has no settings interface")?;
            let query: Query = unsafe { core::mem::transmute(query) };
            let api = Api { query };
            check(&api, unsafe { api.call::<unsafe extern "C" fn() -> i32>(0x0150_E828)?() }, "NvAPI_Initialize")?;
            Ok(api)
        }

        // Looks up a driver function by its interface id, failing when this driver lacks it.
        unsafe fn call<F: Copy>(&self, id: u32) -> Result<F, String> {
            let pointer = (self.query)(id);
            if pointer.is_null() {
                return Err(format!("the NVIDIA driver does not offer function {id:#x}"));
            }
            Ok(core::mem::transmute_copy(&pointer))
        }
    }

    // Asks the driver for its name of an error code, or none when it has none.
    fn error_name(api: &Api, code: i32) -> Option<String> {
        let mut text = [0u8; 64];
        let describe: unsafe extern "C" fn(i32, *mut u8) -> i32 = unsafe { api.call(0x6C2D_048C) }.ok()?;
        if unsafe { describe(code, text.as_mut_ptr()) } != 0 {
            return None;
        }
        let end = text.iter().position(|b| *b == 0).unwrap_or(text.len());
        Some(String::from_utf8_lossy(&text[..end]).into_owned())
    }

    // Words a failed driver call with its code and the driver's name for the error.
    fn failure(api: &Api, code: i32, what: &str) -> String {
        failure_text(what, code, error_name(api, code).as_deref())
    }

    // Passes a zero code and turns any other into a worded failure.
    fn check(api: &Api, code: i32, what: &str) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(failure(api, code, what))
        }
    }

    struct Session<'a> {
        api: &'a Api,
        session: *mut c_void,
        profile: *mut c_void,
    }

    impl<'a> Session<'a> {
        // Opens a driver settings session, loads the settings and takes the base profile.
        fn open(api: &'a Api) -> Result<Session<'a>, String> {
            unsafe {
                let mut session = core::ptr::null_mut();
                check(
                    api,
                    api.call::<unsafe extern "C" fn(*mut *mut c_void) -> i32>(0x0694_D52E)?(&mut session),
                    "NvAPI_DRS_CreateSession",
                )?;
                let mut opened = Session { api, session, profile: core::ptr::null_mut() };
                check(
                    api,
                    api.call::<unsafe extern "C" fn(*mut c_void) -> i32>(0x375D_BD6B)?(session),
                    "NvAPI_DRS_LoadSettings",
                )?;
                check(
                    api,
                    api.call::<unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> i32>(0xDA84_66A0)?(
                        session,
                        &mut opened.profile,
                    ),
                    "NvAPI_DRS_GetBaseProfile",
                )?;
                Ok(opened)
            }
        }

        // Saves the session's settings, telling when admin rights are needed.
        fn save(&self) -> Result<(), WriteError> {
            let save: unsafe extern "C" fn(*mut c_void) -> i32 =
                unsafe { self.api.call(0xFCBC_7E14) }.map_err(WriteError::Failed)?;
            match unsafe { save(self.session) } {
                0 => Ok(()),
                INVALID_USER_PRIVILEGE => Err(WriteError::NeedsAdministrator),
                code => Err(WriteError::Failed(failure(self.api, code, "NvAPI_DRS_SaveSettings"))),
            }
        }
    }

    impl Drop for Session<'_> {
        // Destroys the driver settings session.
        fn drop(&mut self) {
            if let Ok(destroy) = unsafe { self.api.call::<unsafe extern "C" fn(*mut c_void) -> i32>(0xDAD9_CFF8) } {
                unsafe { destroy(self.session) };
            }
        }
    }

    // Gives the driver's name for a setting id, or none when it has none.
    fn setting_name(api: &Api, id: u32) -> Option<String> {
        let mut name = vec![0u16; 2048];
        let get: unsafe extern "C" fn(u32, *mut u16) -> i32 = unsafe { api.call(0xD61C_BE6E) }.ok()?;
        (unsafe { get(id, name.as_mut_ptr()) } == 0)
            .then(|| String::from_utf16_lossy(&name[..name.iter().position(|c| *c == 0).unwrap_or(0)]))
    }

    // Finds the shader cache size setting id, trying the known id before searching every setting by name.
    fn cache_setting_id(api: &Api) -> Result<u32, String> {
        if setting_name(api, KNOWN_CACHE_ID).as_deref() == Some(CACHE_SETTING_NAME) {
            return Ok(KNOWN_CACHE_ID);
        }
        let mut ids = vec![0u32; 8192];
        let mut count = ids.len() as u32;
        let list: unsafe extern "C" fn(*mut u32, *mut u32) -> i32 = unsafe { api.call(0xF020_614A)? };
        check(api, unsafe { list(ids.as_mut_ptr(), &mut count) }, "NvAPI_DRS_EnumAvailableSettingIds")?;
        ids[..count as usize]
            .iter()
            .copied()
            .find(|id| setting_name(api, *id).as_deref().is_some_and(|n| n.eq_ignore_ascii_case(CACHE_SETTING_NAME)))
            .ok_or_else(|| "this NVIDIA driver has no shader cache size setting".to_string())
    }

    // Gives an empty setting record with its size and version filled in.
    fn fresh_setting() -> Vec<u8> {
        let mut setting = vec![0u8; SETTING_SIZE];
        setting[..4].copy_from_slice(&((SETTING_SIZE as u32) | (1 << 16)).to_le_bytes());
        setting
    }

    // Builds a setting record that holds one number for the setting id given.
    fn dword_setting(id: u32, value: u32) -> Vec<u8> {
        let mut setting = fresh_setting();
        setting[OFF_ID..OFF_ID + 4].copy_from_slice(&id.to_le_bytes());
        setting[OFF_TYPE..OFF_TYPE + 4].copy_from_slice(&0u32.to_le_bytes());
        setting[OFF_CURRENT..OFF_CURRENT + 4].copy_from_slice(&value.to_le_bytes());
        setting
    }

    // Reads a little-endian 32-bit number at an offset.
    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().expect("4 bytes"))
    }

    // Reads the driver's default value for a setting.
    fn driver_default(api: &Api, id: u32) -> Result<u32, String> {
        let mut values = vec![0u8; VALUES_SIZE];
        values[..4].copy_from_slice(&((VALUES_SIZE as u32) | (1 << 16)).to_le_bytes());
        let mut max = 100u32;
        let list: unsafe extern "C" fn(u32, *mut u32, *mut u8) -> i32 = unsafe { api.call(0x2EC3_9F90)? };
        check(api, unsafe { list(id, &mut max, values.as_mut_ptr()) }, "NvAPI_DRS_EnumAvailableSettingValues")?;
        Ok(word(&values, 12))
    }

    // Reads the global shader cache size, falling back to the driver default when none is set.
    pub fn read_cache_limit() -> Result<Limit, String> {
        let api = api()?;
        let id = cache_setting_id(&api)?;
        let session = Session::open(&api)?;
        let mut setting = fresh_setting();
        let get: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut u8) -> i32 =
            unsafe { api.call(0x73BF_8338)? };
        let code = unsafe { get(session.session, session.profile, id, setting.as_mut_ptr()) };
        if code == 0 && word(&setting, OFF_IS_PREDEFINED) == 0 {
            return Ok(Limit { raw: word(&setting, OFF_CURRENT), is_default: false });
        }
        if code != 0 && code != NOT_FOUND {
            return Err(failure(&api, code, "NvAPI_DRS_GetSetting"));
        }
        Ok(Limit { raw: driver_default(&api, id)?, is_default: true })
    }

    // Sets the global shader cache size, or with none removes it to restore the driver default.
    pub fn write_cache_limit(raw: Option<u32>) -> Result<(), WriteError> {
        let failed = |e: String| WriteError::Failed(e);
        let api = api().map_err(failed)?;
        let id = cache_setting_id(&api).map_err(failed)?;
        let session = Session::open(&api).map_err(failed)?;
        unsafe {
            match raw {
                Some(raw) => {
                    let mut setting = dword_setting(id, raw);
                    let set: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u8) -> i32 =
                        api.call(0x577D_D202).map_err(failed)?;
                    check(&api, set(session.session, session.profile, setting.as_mut_ptr()), "NvAPI_DRS_SetSetting")
                        .map_err(failed)?;
                }
                None => {
                    let delete: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) -> i32 =
                        api.call(0xE4A2_6362).map_err(failed)?;
                    let code = delete(session.session, session.profile, id);
                    if code != 0 && code != NOT_FOUND {
                        return Err(failed(failure(&api, code, "NvAPI_DRS_DeleteProfileSetting")));
                    }
                }
            }
        }
        session.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_size_in_mebibytes_and_unlimited_has_no_size() {
        assert_eq!(Limit { raw: 102_400, is_default: false }.bytes(), Some(100 * 1024 * MIB));
        assert_eq!(Limit { raw: UNLIMITED, is_default: true }.bytes(), None);
        assert!(Limit { raw: 0, is_default: false }.off());
    }

    #[test]
    fn a_driver_failure_names_the_call_the_code_and_the_drivers_word_for_it() {
        assert_eq!(
            failure_text("NvAPI_DRS_SaveSettings", -1, Some("NVAPI_ERROR")),
            "NvAPI_DRS_SaveSettings failed: -1 NVAPI_ERROR"
        );
        assert_eq!(failure_text("NvAPI_DRS_SaveSettings", -137, None), "NvAPI_DRS_SaveSettings failed: -137");
        assert_eq!(failure_text("NvAPI_Initialize", -6, Some("  ")), "NvAPI_Initialize failed: -6");
    }
}
