/// Lightweight local time & date formatting via `libc::localtime_r` + `vexel-i18n`.
pub fn local_clock_strings() -> (String, String) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let time_str = vexel_i18n::format_time(tm.tm_hour.max(0) as u32, tm.tm_min.max(0) as u32);
        let date_str = vexel_i18n::format_date(
            tm.tm_year + 1900,
            (tm.tm_mon + 1).max(1) as u32,
            tm.tm_mday.max(1) as u32,
        );
        (time_str, date_str)
    }
}
