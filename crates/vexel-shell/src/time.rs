/// Lightweight local time formatting (`HH:MM` and `DD.MM.YYYY`) via `libc::localtime_r`.
pub fn local_clock_strings() -> (String, String) {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        let time_str = format!("{:02}:{:02}", tm.tm_hour, tm.tm_min);
        let date_str = format!("{:02}.{:02}.{:04}", tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900);
        (time_str, date_str)
    }
}
