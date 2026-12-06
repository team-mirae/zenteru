//! Local date and time for the status bar: `2026-12-06 14:05 KST`.

use std::ffi::{CStr, c_char, c_int, c_long};

#[repr(C)]
struct Tm {
    tm_sec: c_int,
    tm_min: c_int,
    tm_hour: c_int,
    tm_mday: c_int,
    tm_mon: c_int,
    tm_year: c_int,
    tm_wday: c_int,
    tm_yday: c_int,
    tm_isdst: c_int,
    tm_gmtoff: c_long,
    tm_zone: *const c_char,
}

unsafe extern "C" {
    fn time(t: *mut i64) -> i64;
    fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
}

/// ("2026-12-06 14:05 KST", minutes since the epoch).
pub fn now() -> (String, i64) {
    unsafe {
        let t = time(std::ptr::null_mut());
        let mut tm: Tm = std::mem::zeroed();
        localtime_r(&t, &mut tm);
        let zone = if tm.tm_zone.is_null() { String::new() } else { CStr::from_ptr(tm.tm_zone).to_string_lossy().into_owned() };
        let s = format!("{:04}-{:02}-{:02} {:02}:{:02} {zone}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min);
        (s.trim_end().to_string(), t / 60)
    }
}

/// Local "14:05", for "saved 14:05".
pub fn hhmm() -> String {
    let (s, _) = now();
    s.split(' ').nth(1).unwrap_or("").to_string()
}
