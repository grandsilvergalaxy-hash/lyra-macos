//! Non-Linux stub for `lyra-fairplay`'s Android/libhybris backend.
//!
//! Apple's Android FairPlay ELF `.so` libraries and `libhybris` cannot run natively on macOS
//! or other non-Linux platforms. This stub keeps the crate compiling while failing cleanly at
//! runtime if invoked.

use crate::ffi::{self, AuthCallback, DrmConfig};
use std::ffi::{c_char, c_int, c_uint, c_void};
use std::ptr;

pub(crate) fn set_offline_mode(_offline: bool) {}

pub(crate) fn reset_key_contexts() {}

pub fn api() -> ffi::Api {
    ffi::Api {
        drm_init,
        drm_shutdown,
        hybris_backend_init,
        hybris_fairplay_init,
        hybris_last_error,
        hybris_open_kd_ctx_from_uri,
        hybris_backend_decrypt,
        hybris_get_m3u8: None,
        hybris_free_string: None,
    }
}

unsafe extern "C" fn drm_init(_config: *const DrmConfig) -> c_int {
    -1
}

unsafe extern "C" fn drm_shutdown() {}

unsafe extern "C" fn hybris_backend_init(
    _linker: *const c_char,
    _lib64: *const c_char,
    _core: *const c_char,
) -> c_int {
    log::warn!("FairPlay/libhybris backend is not supported on this platform");
    -1
}

unsafe extern "C" fn hybris_fairplay_init(
    _base_dir: *const c_char,
    _device_info: *const c_char,
    _lib64: *const c_char,
    _user: *const c_char,
    _password: *const c_char,
    _auth: Option<AuthCallback>,
    _auth_data: *mut c_void,
) -> c_int {
    log::warn!("FairPlay/libhybris backend is not supported on this platform");
    -1
}

unsafe extern "C" fn hybris_last_error() -> *const c_char {
    c"FairPlay/libhybris is only supported on Linux".as_ptr()
}

unsafe extern "C" fn hybris_open_kd_ctx_from_uri(
    _adam: *const c_char,
    _uri: *const c_char,
    _epoch: *mut c_uint,
) -> *mut c_void {
    ptr::null_mut()
}

unsafe extern "C" fn hybris_backend_decrypt(
    _handle: *mut c_void,
    _epoch: c_uint,
    _data: *mut u8,
    _len: u32,
) -> c_int {
    -1
}
