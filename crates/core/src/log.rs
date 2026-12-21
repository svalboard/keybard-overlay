//! Timestamped lines about the overlay's health: to the console, and to overlay.log in the
//! app's data folder, so a vanished overlay leaves a trace after the console is gone.
//! Never a web address, a window title or anything typed. Port of `keybard_host/log.py`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Bytes; past this the file moves to overlay.log.1 (the older half) and a new one starts.
pub const LIMIT: u64 = 512 * 1024;

static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Where lines go from now on (None: the console only).
pub fn set_file(path: Option<&Path>) {
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = path.map(Path::to_path_buf);
}

pub fn file() -> Option<PathBuf> {
    FILE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The local time as `YYYY-MM-DD HH:MM:SS`, as Python's `time.strftime` writes it.
pub fn timestamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let (date, time) = civil(now + local_offset(now));
    format!("{date} {time}")
}

/// Seconds east of UTC at `utc` (the computer's time zone).
fn local_offset(utc: i64) -> i64 {
    #[cfg(windows)]
    {
        let _ = utc;
        #[repr(C)]
        struct SystemTime([u16; 8]);
        #[repr(C)]
        struct TimeZoneInformation {
            bias: i32,
            standard_name: [u16; 32],
            standard_date: SystemTime,
            standard_bias: i32,
            daylight_name: [u16; 32],
            daylight_date: SystemTime,
            daylight_bias: i32,
        }
        unsafe extern "system" {
            fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
        }
        let mut info: TimeZoneInformation = unsafe { std::mem::zeroed() };
        let which = unsafe { GetTimeZoneInformation(&mut info) };
        let bias = info.bias
            + match which {
                1 => info.standard_bias,
                2 => info.daylight_bias,
                _ => 0,
            };
        -i64::from(bias) * 60
    }
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn localtime_r(time: *const i64, out: *mut Tm) -> *mut Tm;
        }
        // Only tm_gmtoff is read; the struct is larger than every platform's `struct tm`.
        #[repr(C)]
        struct Tm {
            fields: [i32; 9],
            gmtoff: i64,
            zone: *const u8,
            spare: [u64; 4],
        }
        let mut tm: Tm = unsafe { std::mem::zeroed() };
        let t = utc;
        if unsafe { localtime_r(&t, &mut tm) }.is_null() {
            return 0;
        }
        tm.gmtoff
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = utc;
        0
    }
}

/// A Unix time as ("YYYY-MM-DD", "HH:MM:SS").
pub fn civil(secs: i64) -> (String, String) {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{:02}:{:02}:{:02}", rest / 3600, rest / 60 % 60, rest % 60),
    )
}

/// Writes one line (a timestamp, then `message`) to the console and the log file.
pub fn log(message: &str) {
    let line = format!("{} {message}", timestamp());
    eprintln!("{line}");
    if let Some(path) = file() {
        append(&path, &line);
    }
}

/// Appends a line to `path`, first moving a file past [`LIMIT`] to `<name>.1`.
pub fn append(path: &Path, line: &str) {
    // One writer at a time: the watchdog and the app's threads may log at once.
    static WRITE: Mutex<()> = Mutex::new(());
    let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LIMIT) {
        let mut old = path.as_os_str().to_owned();
        old.push(".1");
        let _ = std::fs::rename(path, PathBuf::from(old));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_dates() {
        assert_eq!(civil(0), ("1970-01-01".into(), "00:00:00".into()));
        assert_eq!(
            civil(1_796_000_000),
            ("2026-11-30".into(), "00:53:20".into())
        );
        assert_eq!(civil(951_782_400), ("2000-02-29".into(), "00:00:00".into()));
    }

    #[test]
    fn timestamp_shape() {
        let t = timestamp();
        assert_eq!(t.len(), 19, "{t}");
        assert_eq!(&t[4..5], "-");
        assert_eq!(&t[10..11], " ");
    }

    #[test]
    fn rolls_over_past_the_limit() {
        let dir = std::env::temp_dir().join(format!("kbo-log-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("overlay.log");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(dir.join("overlay.log.1"));
        std::fs::write(&path, vec![b'x'; LIMIT as usize + 1]).unwrap();
        append(&path, "after");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert_eq!(
            std::fs::metadata(dir.join("overlay.log.1")).unwrap().len(),
            LIMIT + 1
        );
        append(&path, "again");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\nagain\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
