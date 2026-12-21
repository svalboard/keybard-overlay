//! The single-instance lock, compatible with Qt's `QLockFile`.
//!
//! The Python Keybard Overlay (PySide6) takes `QLockFile(folder / 'host.lock')` with
//! `setStaleLockTime(0)` and `tryLock(0)`. This app and that one must never run at once, so
//! each must see the other's lock as held, and either must take over a lock left by a crashed
//! process. This file reproduces QLockFile's protocol (Qt 6, `qlockfile.cpp`,
//! `qlockfile_win.cpp`, `qlockfile_unix.cpp`):
//!
//! * The lock file holds five lines: `pid`, the process name (the executable's file name; on
//!   Windows without its extension), the host name (`%COMPUTERNAME%` on Windows,
//!   `gethostname` elsewhere), the machine id (`QSysInfo::machineUniqueId`: the registry's
//!   `MachineGuid` on Windows, `/etc/machine-id` on Linux) and the boot id
//!   (`QSysInfo::bootUniqueId`: empty on Windows, `/proc/sys/kernel/random/boot_id` on
//!   Linux), each followed by `\n`.
//! * Windows: the file is created with `CREATE_NEW` and share mode `FILE_SHARE_READ` only, and
//!   the handle is kept open while locked. Others can read it, but nobody can delete it (no
//!   `FILE_SHARE_DELETE`), so a live lock can't be removed as stale. Qt 6.11 does not use
//!   `FILE_FLAG_DELETE_ON_CLOSE` (checked: a killed holder leaves its file behind), so neither
//!   does this. Unlock closes the handle, then deletes the file.
//! * Unix: `O_CREAT | O_EXCL`, then `flock(LOCK_EX | LOCK_NB)`; a stale file is removed only
//!   while holding its `flock`. (Qt also takes an `fcntl` record lock, for network file
//!   systems; this does not.)
//! * An existing file is stale when it names this host (or no host; the machine id decides
//!   when both sides have one) and either a different boot id, or a process that isn't
//!   running or runs a different executable (a reused pid). Stale files are removed under a
//!   `<name>.rmlock` lock, as Qt does, then the lock is tried again. A file that can't be
//!   parsed is never stale with a stale-lock time of 0: Qt treats it as held, and so does this.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A held lock; released (file closed and deleted) on drop.
#[derive(Debug)]
pub struct InstanceLock {
    path: PathBuf,
    file: Option<File>,
}

/// The parsed contents of a lock file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockInfo {
    pub pid: i64,
    pub appname: String,
    pub hostname: String,
    pub hostid: String,
    pub bootid: String,
}

enum Attempt {
    Locked(File),
    /// Someone else's file is there.
    Held,
    /// No permission, or an unexpected error: give up.
    Failed,
}

impl InstanceLock {
    /// Takes the lock at `path` without waiting, as `QLockFile::tryLock(0)` with
    /// `setStaleLockTime(0)`: None while another process (this app or Qt's) holds it.
    pub fn try_lock(path: impl AsRef<Path>) -> Option<InstanceLock> {
        try_lock_with(path.as_ref(), Duration::ZERO, 0)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            drop(self.file.take());
            // Someone reading the lock file right now prevents deleting it on Windows: retry
            // for up to half a second, as Qt does.
            for _ in 0..500 {
                if std::fs::remove_file(&self.path).is_ok() || !self.path.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        #[cfg(not(windows))]
        {
            // Remove while still holding the flock, then close.
            let _ = std::fs::remove_file(&self.path);
            drop(self.file.take());
        }
    }
}

fn try_lock_with(path: &Path, stale_after: Duration, depth: u32) -> Option<InstanceLock> {
    // Qt loops until the timeout (0 here): try, and when a stale file was removed, try again.
    for _ in 0..4 {
        match create(path) {
            Attempt::Locked(file) => {
                return Some(InstanceLock {
                    path: path.to_path_buf(),
                    file: Some(file),
                });
            }
            Attempt::Failed => return None,
            Attempt::Held => {
                if depth > 1 || !is_apparently_stale(path, stale_after) {
                    return None;
                }
                // Ensure two processes don't remove it at the same time. Qt's rmlock uses the
                // default stale-lock time of 30 s.
                let mut rm_name = path.as_os_str().to_owned();
                rm_name.push(".rmlock");
                let rmlock =
                    try_lock_with(Path::new(&rm_name), Duration::from_secs(30), depth + 1)?;
                let removed = is_apparently_stale(path, stale_after) && remove_stale(path);
                drop(rmlock);
                if !removed {
                    return None;
                }
            }
        }
    }
    None
}

/// The lock file's contents for this process.
pub fn lock_file_contents() -> String {
    let pid = std::process::id();
    format!(
        "{pid}\n{}\n{}\n{}\n{}\n",
        process_name(pid as i64).unwrap_or_default(),
        machine_name(),
        machine_unique_id(),
        boot_unique_id()
    )
}

fn create(path: &Path) -> Attempt {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(::windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o666);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Attempt::Held,
        // ERROR_SHARING_VIOLATION
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(32) => return Attempt::Held,
        // ERROR_ACCESS_DENIED: a read-only file, or one still in use by another process. Qt
        // assumes the latter when the file exists, since it never creates one read-only.
        Err(e) if cfg!(windows) && e.raw_os_error() == Some(5) && path.exists() => {
            return Attempt::Held;
        }
        Err(_) => return Attempt::Failed,
    };
    #[cfg(unix)]
    {
        // Ensure nobody else can delete the file while we have it. Qt carries on (with a
        // warning) when the file system has no flock, and so does this.
        let _ = file.try_lock();
    }
    if file
        .write_all(lock_file_contents().as_bytes())
        .and_then(|_| file.sync_all())
        .is_err()
    {
        // Partition full: Qt reports an unknown error and keeps nothing.
        drop(file);
        let _ = std::fs::remove_file(path);
        return Attempt::Failed;
    }
    Attempt::Locked(file)
}

/// Reads a lock file the way Qt does: None when the pid line is missing or not a positive number.
pub fn read_info(path: &Path) -> Option<LockInfo> {
    let mut text = Vec::new();
    File::open(path).ok()?.read_to_end(&mut text).ok()?;
    let text = String::from_utf8_lossy(&text);
    // Qt reads in text mode: CRLF counts as LF.
    let text = text.replace("\r\n", "\n");
    // Qt's readLine() then chop(1): the last character goes even when a final line has no
    // newline.
    let mut lines = text
        .split_inclusive('\n')
        .map(|l| &l[..l.len() - l.chars().last().map_or(0, char::len_utf8)]);
    let mut next = || lines.next().unwrap_or("").to_string();
    let pid_line = next();
    if pid_line.is_empty() {
        return None;
    }
    let (appname, hostname, hostid, bootid) = (next(), next(), next(), next());
    let pid: i64 = pid_line.trim().parse().ok()?;
    if pid <= 0 {
        return None;
    }
    Some(LockInfo {
        pid,
        appname,
        hostname,
        hostid,
        bootid,
    })
}

fn is_apparently_stale(path: &Path, stale_after: Duration) -> bool {
    if let Some(info) = read_info(path) {
        let mut same_host = info.hostname.is_empty() || info.hostname == machine_name();
        if !info.hostid.is_empty() {
            // Override with the host ID, if we know it.
            let ours = machine_unique_id();
            if !ours.is_empty() {
                same_host = ours == info.hostid;
            }
        }
        if same_host {
            // If we've rebooted, then the lock is definitely stale.
            if !info.bootid.is_empty() && info.bootid != boot_unique_id() {
                return true;
            }
            if !process_running(info.pid, &info.appname) {
                return true;
            }
        }
    }
    if stale_after.is_zero() {
        return false;
    }
    let Ok(modified) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return false;
    };
    let age = match SystemTime::now().duration_since(modified) {
        Ok(age) => age,
        Err(e) => e.duration(), // a time in the future: Qt compares the absolute age
    };
    age > stale_after
}

fn remove_stale(path: &Path) -> bool {
    #[cfg(windows)]
    {
        // Fails while the holder still has it open, so a live lock is never removed.
        std::fs::remove_file(path).is_ok()
    }
    #[cfg(not(windows))]
    {
        let Ok(file) = OpenOptions::new().write(true).open(path) else {
            return false;
        };
        file.try_lock().is_ok() && std::fs::remove_file(path).is_ok()
    }
}

// --- What Qt writes and compares, per platform ---

/// QLockFile's host name: `%COMPUTERNAME%` on Windows (Qt avoids QSysInfo there because it
/// resolves names), `gethostname` elsewhere.
pub fn machine_name() -> String {
    #[cfg(windows)]
    {
        std::env::var("COMPUTERNAME").unwrap_or_default()
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: the buffer is valid for its length; gethostname NUL-terminates within it.
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
        if !ok {
            return String::new();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }
    #[cfg(not(any(windows, unix)))]
    {
        String::new()
    }
}

/// `QSysInfo::machineUniqueId()`: Windows' MachineGuid, Linux's machine-id. Empty on macOS
/// (Qt reads IOPlatformUUID there; with ours empty, the host name decides).
pub fn machine_unique_id() -> String {
    #[cfg(windows)]
    {
        crate::windows::registry::machine_guid().unwrap_or_default()
    }
    #[cfg(target_os = "linux")]
    {
        [
            "/var/lib/dbus/machine-id",
            "/usr/local/var/lib/dbus/machine-id",
            "/etc/machine-id",
            "/usr/local/etc/machine-id",
        ]
        .iter()
        .find_map(|p| {
            std::fs::read_to_string(p)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_default()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        String::new()
    }
}

/// `QSysInfo::bootUniqueId()`: empty on Windows (Qt has none there), the kernel's boot_id on
/// Linux, empty on macOS (Qt reads kern.bootsessionuuid; the pid check still applies).
pub fn boot_unique_id() -> String {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "linux"))]
    {
        String::new()
    }
}

/// The name QLockFile records for a process: on Windows the executable's file name up to its
/// last dot; on Linux its file name (without a " (deleted)" suffix); on macOS `proc_name`.
pub fn process_name(pid: i64) -> Option<String> {
    #[cfg(windows)]
    {
        let image = crate::windows::process_image(pid as u32)?;
        let name = image.rsplit('\\').next().unwrap_or(&image);
        Some(match name.rfind('.') {
            Some(i) => name[..i].to_string(),
            None => name.to_string(),
        })
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(target) = std::fs::read_link(format!("/proc/{pid}/exe")) else {
            // The pid is gone: an invalid name, so the comparison fails.
            return Some("/ERROR/".to_string());
        };
        let target = target.to_string_lossy().into_owned();
        let target = target.strip_suffix(" (deleted)").unwrap_or(&target);
        Some(target.rsplit('/').next().unwrap_or(target).to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 1024];
        // SAFETY: the buffer is valid for its length.
        let n = unsafe {
            libc::proc_name(
                pid as libc::c_int,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        (n > 0).then(|| String::from_utf8_lossy(&buf[..n as usize]).into_owned())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// QLockFilePrivate::isProcessRunning: the pid is alive and runs the named executable.
pub fn process_running(pid: i64, appname: &str) -> bool {
    #[cfg(windows)]
    {
        if !crate::windows::process_alive(pid as u32) {
            return false;
        }
    }
    #[cfg(unix)]
    {
        // SAFETY: kill with signal 0 only checks for the process.
        let gone = unsafe { libc::kill(pid as libc::pid_t, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if gone {
            return false;
        }
    }
    match process_name(pid) {
        // PID got reused by a different application.
        Some(name) if !name.is_empty() && name != appname => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kbo-lock-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A pid that has exited: a short child process, waited for.
    fn dead_pid() -> u32 {
        let mut child = if cfg!(windows) {
            std::process::Command::new("cmd")
                .args(["/c", "exit"])
                .spawn()
                .unwrap()
        } else {
            std::process::Command::new("true").spawn().unwrap()
        };
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn a_second_lock_on_one_file_fails_until_the_first_is_released() {
        let dir = temp_folder("two");
        let path = dir.join("host.lock");
        let first = InstanceLock::try_lock(&path).expect("first lock");
        assert!(InstanceLock::try_lock(&path).is_none());
        assert!(InstanceLock::try_lock(&path).is_none());
        let info = read_info(&path).unwrap();
        assert_eq!(info.pid, std::process::id() as i64);
        assert_eq!(info.hostname, machine_name());
        drop(first);
        assert!(!path.exists(), "released: the file is gone");
        let again = InstanceLock::try_lock(&path).expect("free again");
        drop(again);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_file_has_qts_five_lines() {
        let text = lock_file_contents();
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines.len(), 6, "{text:?}"); // five lines, each ending in \n
        assert_eq!(lines[0], std::process::id().to_string());
        let exe = std::env::current_exe().unwrap();
        let name = if cfg!(windows) {
            exe.file_stem()
        } else {
            exe.file_name()
        }
        .unwrap()
        .to_string_lossy()
        .into_owned();
        // macOS cuts a process's name short (a test program's name is long enough to show it).
        assert!(
            !lines[1].is_empty() && name.starts_with(lines[1]),
            "{:?} and {name:?}",
            lines[1]
        );
        assert_eq!(lines[2], machine_name());
        assert_eq!(lines[3], machine_unique_id());
        assert_eq!(lines[4], boot_unique_id());
        assert_eq!(lines[5], "");
        if cfg!(windows) {
            assert!(!lines[3].is_empty(), "MachineGuid");
            assert_eq!(lines[4], "");
        }
    }

    #[test]
    fn a_stale_lock_from_a_dead_process_is_taken_over() {
        let dir = temp_folder("stale");
        let path = dir.join("host.lock");
        let pid = dead_pid();
        let stale = format!(
            "{pid}\npython\n{}\n{}\n{}\n",
            machine_name(),
            machine_unique_id(),
            boot_unique_id()
        );
        std::fs::write(&path, stale).unwrap();
        let lock = InstanceLock::try_lock(&path).expect("stale lock taken over");
        assert_eq!(read_info(&path).unwrap().pid, std::process::id() as i64);
        assert!(!dir.join("host.lock.rmlock").exists());
        drop(lock);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_reused_pid_running_another_program_is_stale() {
        let dir = temp_folder("reused");
        let path = dir.join("host.lock");
        // This process is alive but isn't "python".
        let text = format!("{}\npython\n{}\n\n\n", std::process::id(), machine_name());
        std::fs::write(&path, text).unwrap();
        assert!(InstanceLock::try_lock(&path).is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_live_holder_left_on_disk_is_respected() {
        let dir = temp_folder("live");
        let path = dir.join("host.lock");
        // This very process, named as it is: running, so held (even with no open handle).
        let name = process_name(std::process::id() as i64).unwrap();
        std::fs::write(
            &path,
            format!("{}\n{name}\n{}\n\n\n", std::process::id(), machine_name()),
        )
        .unwrap();
        assert!(InstanceLock::try_lock(&path).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn another_hosts_lock_or_an_unreadable_one_is_held() {
        let dir = temp_folder("other");
        let path = dir.join("host.lock");
        let pid = dead_pid();
        std::fs::write(&path, format!("{pid}\npython\nANOTHER-PC\n\n\n")).unwrap();
        assert!(
            InstanceLock::try_lock(&path).is_none(),
            "another host: its pid means nothing here"
        );
        std::fs::write(
            &path,
            format!("{pid}\npython\n{}\nanother-machine-id\n\n", machine_name()),
        )
        .unwrap();
        // Where there is a machine id. On macOS this app writes none yet, so the host name decides.
        if !machine_unique_id().is_empty() {
            assert!(
                InstanceLock::try_lock(&path).is_none(),
                "the machine id decides"
            );
        }
        std::fs::remove_file(&path).ok();
        for garbage in ["", "\n", "abc\npython\n", "0\npython\n", "-5\n"] {
            std::fs::write(&path, garbage).unwrap();
            assert!(
                InstanceLock::try_lock(&path).is_none(),
                "{garbage:?}: Qt keeps it as held"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_info_matches_qt_parsing() {
        let dir = temp_folder("parse");
        let path = dir.join("x.lock");
        std::fs::write(
            &path,
            b"122088\npython\nSVDK\n202cde26-8b1a-4318-8245-e50cd45a8feb\n\n",
        )
        .unwrap();
        assert_eq!(
            read_info(&path),
            Some(LockInfo {
                pid: 122088,
                appname: "python".into(),
                hostname: "SVDK".into(),
                hostid: "202cde26-8b1a-4318-8245-e50cd45a8feb".into(),
                bootid: String::new()
            })
        );
        // Files from before Qt 5.10 have three lines.
        std::fs::write(&path, b"7\napp\nhost\n").unwrap();
        assert_eq!(
            read_info(&path).map(|i| (i.pid, i.hostname, i.hostid)),
            Some((7, "host".into(), String::new()))
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Both directions against a real QLockFile. Needs a Python with PySide6: set
    /// `KBO_QT_PYTHON` to its python.exe and run with `--ignored`.
    #[test]
    #[ignore]
    fn qt_lock_interop() {
        use std::io::BufRead;
        use std::process::{Command, Stdio};
        let python = std::env::var("KBO_QT_PYTHON").expect("KBO_QT_PYTHON");
        let dir = temp_folder("qt");
        let script = dir.join("qlock.py");
        std::fs::write(
            &script,
            r#"
import os, sys, time
from PySide6.QtCore import QLockFile
path, mode = sys.argv[1], sys.argv[2]
lock = QLockFile(path); lock.setStaleLockTime(0)
ok = lock.tryLock(0)
print('locked' if ok else 'refused', flush=True)
if ok and mode == 'crash': os._exit(3)
if ok and mode == 'hold': sys.stdin.readline()
if ok: lock.unlock()
"#,
        )
        .unwrap();
        let qt = |path: &Path, mode: &str| {
            Command::new(&python)
                .args(["-I", "-B"])
                .arg(&script)
                .arg(path)
                .arg(mode)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        };
        let first_line = |child: &mut std::process::Child| {
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.as_mut().unwrap())
                .read_line(&mut line)
                .unwrap();
            line.trim().to_string()
        };

        // 1. Ours held: Qt's tryLock fails; released: Qt's succeeds.
        let a = dir.join("a.lock");
        let ours = InstanceLock::try_lock(&a).unwrap();
        let mut child = qt(&a, "try");
        assert_eq!(first_line(&mut child), "refused");
        child.wait().unwrap();
        drop(ours);
        let mut child = qt(&a, "try");
        assert_eq!(first_line(&mut child), "locked");
        child.wait().unwrap();

        // 2. Qt's held: ours fails; released: ours succeeds.
        let b = dir.join("b.lock");
        let mut holder = qt(&b, "hold");
        assert_eq!(first_line(&mut holder), "locked");
        assert!(
            InstanceLock::try_lock(&b).is_none(),
            "a live Qt lock is held"
        );
        holder.stdin.as_mut().unwrap().write_all(b"\n").unwrap();
        holder.wait().unwrap();
        assert!(InstanceLock::try_lock(&b).is_some());

        // 3. A Qt process that died holding the lock: ours takes it over.
        let c = dir.join("c.lock");
        let mut crashed = qt(&c, "crash");
        assert_eq!(first_line(&mut crashed), "locked");
        crashed.wait().unwrap();
        assert!(c.exists(), "Qt leaves its file behind");
        let taken = InstanceLock::try_lock(&c).expect("stale Qt lock taken over");
        drop(taken);

        // 4. Ours left by a dead process (written as ours would be, with a dead pid): Qt takes it.
        let d = dir.join("d.lock");
        let ours = lock_file_contents();
        let (_, rest) = ours.split_once('\n').unwrap();
        std::fs::write(&d, format!("{}\n{rest}", dead_pid())).unwrap();
        let mut child = qt(&d, "try");
        assert_eq!(first_line(&mut child), "locked");
        child.wait().unwrap();

        std::fs::remove_dir_all(&dir).ok();
    }
}
