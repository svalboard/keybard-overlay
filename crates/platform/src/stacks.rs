//! Every thread's stack, by name, for the log when the app hangs (core `watchdog`) or a board scan
//! is held up. Python's `watchdog.stacks` reads its threads' frames directly; a native program
//! has to stop each thread for a moment and walk its stack.
//!
//! * Windows (x86-64): each thread of this process is suspended in turn, its frames are walked
//!   with the system's unwinder into a buffer made beforehand (nothing is allocated while a
//!   thread is stopped: it may hold the heap's lock), and it is resumed at once. The walk runs on
//!   a helper thread; if it doesn't finish within two seconds the stopped thread is resumed
//!   anyway and no walk is tried again. Frames are named through dbghelp: system DLLs by their
//!   exports, this program by its symbols when its .pdb is beside it, else as `module+offset`.
//! * Linux: each thread's name, state and kernel wait channel (/proc), no frames.
//! * macOS: each thread is named only.
//!
//! Module names never include their folder (it holds the user's name).

use std::sync::atomic::{AtomicU64, Ordering};

static MAIN: AtomicU64 = AtomicU64::new(0);

/// The calling thread's system ID.
pub fn current_thread() -> u64 {
    #[cfg(windows)]
    {
        u64::from(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() })
    }
    #[cfg(target_os = "linux")]
    {
        unsafe { libc::syscall(libc::SYS_gettid) as u64 }
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let mut id: u64 = 0;
        #[cfg(target_os = "macos")]
        unsafe {
            libc::pthread_threadid_np(0, &mut id);
        }
        id
    }
}

/// Call on the app's main (window) thread: it is named "main" in the stacks.
pub fn mark_main_thread() {
    MAIN.store(current_thread(), Ordering::Relaxed);
}

/// Every thread's stack but the calling thread's (and `skip`), most recent call first, under its
/// name.
pub fn all(skip: &[u64]) -> String {
    let me = current_thread();
    imp::capture(&|id, _name| id != me && !skip.contains(&id))
}

/// Only the stacks of threads named `name`.
pub fn named(name: &str) -> String {
    let me = current_thread();
    imp::capture(&|id, thread| id != me && thread == name)
}

fn label(id: u64, name: &str) -> String {
    if id == MAIN.load(Ordering::Relaxed) {
        "main".to_string()
    } else if name.is_empty() {
        format!("thread {id}")
    } else {
        name.to_string()
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod imp {
    use super::label;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_FULL_AMD64, GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind,
        SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS, SYMOPT_UNDNAME, SymFromAddrW, SymInitializeW,
        SymSetOptions, UNW_FLAG_NHANDLER,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentProcessId, GetThreadDescription, OpenThread, ResumeThread,
        SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
    };
    use windows::core::PCWSTR;

    const FRAMES: usize = 48;

    /// Set once a walk didn't finish: never stop a thread again.
    static BROKEN: AtomicBool = AtomicBool::new(false);
    /// dbghelp is single-threaded: one symbol lookup at a time.
    static SYMBOLS: Mutex<bool> = Mutex::new(false);

    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    struct Target {
        id: u64,
        name: String,
        handle: isize,
        frames: [u64; FRAMES],
        count: usize,
        walked: bool,
    }

    fn threads() -> Vec<u32> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
                return out;
            };
            let pid = GetCurrentProcessId();
            let mut entry = THREADENTRY32 {
                dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
                ..Default::default()
            };
            let mut ok = Thread32First(snap, &mut entry).is_ok();
            while ok {
                if entry.th32OwnerProcessID == pid {
                    out.push(entry.th32ThreadID);
                }
                ok = Thread32Next(snap, &mut entry).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }

    fn description(handle: HANDLE) -> String {
        unsafe {
            match GetThreadDescription(handle) {
                Ok(text) if !text.is_null() => {
                    let name = text.to_string().unwrap_or_default();
                    let _ = LocalFree(Some(HLOCAL(text.0.cast())));
                    name
                }
                _ => String::new(),
            }
        }
    }

    /// Walks a stopped thread's stack. Nothing here allocates.
    unsafe fn walk(handle: HANDLE, frames: &mut [u64; FRAMES]) -> usize {
        let mut ctx: Aligned = unsafe { std::mem::zeroed() };
        ctx.0.ContextFlags = CONTEXT_FULL_AMD64;
        if unsafe { GetThreadContext(handle, &mut ctx.0) }.is_err() {
            return 0;
        }
        let mut count = 0;
        while count < FRAMES {
            let pc = ctx.0.Rip;
            if pc == 0 {
                break;
            }
            frames[count] = pc;
            count += 1;
            let mut base = 0u64;
            let function = unsafe { RtlLookupFunctionEntry(pc, &mut base, None) };
            if function.is_null() {
                // A leaf function: the return address is on top of the stack.
                let sp = ctx.0.Rsp;
                if sp == 0 || !sp.is_multiple_of(8) {
                    break;
                }
                ctx.0.Rip = unsafe { *(sp as *const u64) };
                ctx.0.Rsp = sp + 8;
            } else {
                let mut data = std::ptr::null_mut();
                let mut frame = 0u64;
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        base,
                        pc,
                        function,
                        &mut ctx.0,
                        &mut data,
                        &mut frame,
                        None,
                    )
                };
            }
        }
        count
    }

    fn module_of(address: u64) -> Option<(String, u64)> {
        unsafe {
            let mut module = Default::default();
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                PCWSTR(address as *const u16),
                &mut module,
            )
            .ok()?;
            let mut path = [0u16; 520];
            let len = GetModuleFileNameW(Some(module), &mut path) as usize;
            let full = String::from_utf16_lossy(&path[..len]);
            let file = full.rsplit(['\\', '/']).next().unwrap_or("").to_string();
            Some((file, address - module.0 as u64))
        }
    }

    fn symbol(address: u64) -> Option<(String, u64)> {
        let mut ready = SYMBOLS.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let process = GetCurrentProcess();
            if !*ready {
                SymSetOptions(SYMOPT_UNDNAME | SYMOPT_DEFERRED_LOADS);
                let dir: Vec<u16> = std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(|d| d.as_os_str().to_owned()))
                    .map(|d| {
                        use std::os::windows::ffi::OsStrExt;
                        d.encode_wide().chain([0]).collect()
                    })
                    .unwrap_or_else(|| vec![0]);
                // The program's own folder is searched for its .pdb.
                let _ = SymInitializeW(process, PCWSTR(dir.as_ptr()), true);
                *ready = true;
            }
            // SYMBOL_INFOW with room for a 255-character name after it.
            let mut buffer = vec![0u64; (std::mem::size_of::<SYMBOL_INFOW>() + 512) / 8 + 1];
            let info = buffer.as_mut_ptr() as *mut SYMBOL_INFOW;
            (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = 255;
            let mut displacement = 0u64;
            SymFromAddrW(process, address, Some(&mut displacement), info).ok()?;
            let len = ((*info).NameLen as usize).min(255);
            let name = std::slice::from_raw_parts((*info).Name.as_ptr(), len);
            Some((String::from_utf16_lossy(name), displacement))
        }
    }

    pub fn describe(address: u64) -> String {
        // The return address points after the call: name the call itself.
        let at = address.saturating_sub(1);
        let module = module_of(at);
        match (symbol(at), &module) {
            (Some((name, off)), Some((file, _))) => format!("{file}!{name}+0x{:x}", off + 1),
            (Some((name, off)), None) => format!("{name}+0x{:x}", off + 1),
            (None, Some((file, off))) => format!("{file}+0x{:x}", off + 1),
            (None, None) => "(unknown code)".to_string(),
        }
    }

    pub fn capture(want: &dyn Fn(u64, &str) -> bool) -> String {
        let mut targets = Vec::new();
        for id in threads() {
            let handle = unsafe {
                OpenThread(
                    THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION,
                    false,
                    id,
                )
            };
            let Ok(handle) = handle else { continue };
            let name = label(u64::from(id), &description(handle));
            if !want(u64::from(id), &name) {
                let _ = unsafe { CloseHandle(handle) };
                continue;
            }
            targets.push(Target {
                id: u64::from(id),
                name,
                handle: handle.0 as isize,
                frames: [0; FRAMES],
                count: 0,
                walked: false,
            });
        }
        if !BROKEN.load(Ordering::SeqCst) && !targets.is_empty() {
            targets = walk_all(targets);
        }
        // Threads with the same stack (a pool's idle workers) are written once.
        let mut stacks: Vec<(String, Vec<String>)> = Vec::new();
        for target in &targets {
            let mut frames: Vec<String> = target.frames[..target.count]
                .iter()
                .map(|&pc| format!("  {}", describe(pc)))
                .collect();
            if !target.walked {
                frames.push("  (stack not read)".to_string());
            }
            let frames = frames.join("\n");
            let who = format!("\"{}\" ({})", target.name, target.id);
            match stacks.iter_mut().find(|(f, _)| *f == frames) {
                Some((_, names)) => names.push(who),
                None => stacks.push((frames, vec![who])),
            }
            let _ = unsafe { CloseHandle(HANDLE(target.handle as *mut _)) };
        }
        let mut out = Vec::new();
        for (frames, names) in stacks {
            out.push(match names.len() {
                1 => format!("Thread {}:", names[0]),
                n => format!(
                    "Thread {} and {} more with the same stack: {}:",
                    names[0],
                    n - 1,
                    names[1..].join(", ")
                ),
            });
            if !frames.is_empty() {
                out.push(frames);
            }
        }
        out.join("\n")
    }

    /// Walks each target on a helper thread; resumes a thread left stopped after two seconds.
    fn walk_all(targets: Vec<Target>) -> Vec<Target> {
        let stopped = Arc::new(AtomicIsize::new(0));
        let (tx, rx) = mpsc::channel();
        let helper_stopped = stopped.clone();
        let ids: Vec<(u64, String, isize)> = targets
            .iter()
            .map(|t| (t.id, t.name.clone(), t.handle))
            .collect();
        let spawned = std::thread::Builder::new()
            .name("stack-walk".into())
            .spawn(move || {
                let mut targets = targets;
                let me = super::current_thread();
                for target in targets.iter_mut() {
                    if target.id == me {
                        continue;
                    }
                    let handle = HANDLE(target.handle as *mut _);
                    helper_stopped.store(target.handle, Ordering::SeqCst);
                    if unsafe { SuspendThread(handle) } == u32::MAX {
                        helper_stopped.store(0, Ordering::SeqCst);
                        continue;
                    }
                    target.count = unsafe { walk(handle, &mut target.frames) };
                    target.walked = true;
                    if helper_stopped
                        .compare_exchange(target.handle, 0, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        unsafe { ResumeThread(handle) };
                    }
                }
                let _ = tx.send(targets);
            });
        if spawned.is_err() {
            return Vec::new();
        }
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(targets) => targets,
            Err(_) => {
                BROKEN.store(true, Ordering::SeqCst);
                let handle = stopped.swap(0, Ordering::SeqCst);
                if handle != 0 {
                    unsafe { ResumeThread(HANDLE(handle as *mut _)) };
                }
                // The walk is stuck; the handles stay with it. Name the threads only.
                ids.into_iter()
                    .map(|(id, name, _)| Target {
                        id,
                        name,
                        handle: 0,
                        frames: [0; FRAMES],
                        count: 0,
                        walked: false,
                    })
                    .collect()
            }
        }
    }
}

#[cfg(all(windows, not(target_arch = "x86_64")))]
mod imp {
    pub fn capture(_want: &dyn Fn(u64, &str) -> bool) -> String {
        "(thread stacks are read on x86-64 only)".to_string()
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::label;

    /// Each thread's name, state and the kernel call it waits in.
    pub fn capture(want: &dyn Fn(u64, &str) -> bool) -> String {
        let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
            return String::new();
        };
        let mut out = Vec::new();
        let mut ids: Vec<u64> = tasks
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .collect();
        ids.sort();
        for id in ids {
            let read = |file: &str| {
                std::fs::read_to_string(format!("/proc/self/task/{id}/{file}"))
                    .unwrap_or_default()
                    .trim()
                    .to_string()
            };
            let name = label(id, &read("comm"));
            if !want(id, &name) {
                continue;
            }
            let stat = read("stat");
            let state = stat
                .rsplit_once(") ")
                .and_then(|(_, rest)| rest.split(' ').next())
                .unwrap_or("?")
                .to_string();
            let wchan = read("wchan");
            out.push(format!(
                "Thread \"{name}\" ({id}): state {state}, waiting in {}",
                if wchan.is_empty() || wchan == "0" {
                    "-"
                } else {
                    &wchan
                }
            ));
        }
        out.join("\n")
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn capture(_want: &dyn Fn(u64, &str) -> bool) -> String {
        "(thread stacks are read on Windows only)".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_blocked_threads_stack_is_read() {
        let (started_tx, started) = mpsc::channel();
        let (release, wait) = mpsc::channel::<()>();
        let handle = std::thread::Builder::new()
            .name("kbo-blocked".into())
            .spawn(move || {
                started_tx.send(()).unwrap();
                let _ = wait.recv_timeout(Duration::from_secs(20));
            })
            .unwrap();
        started.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let text = named("kbo-blocked");
        release.send(()).unwrap();
        handle.join().unwrap();
        if cfg!(target_os = "macos") {
            // macOS names no threads yet: the log says so.
            assert_eq!(text, "(thread stacks are read on Windows only)");
            return;
        }
        assert!(text.contains("Thread \"kbo-blocked\""), "{text}");
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            // Waiting in the kernel: the innermost frame is in ntdll.
            let lines: Vec<&str> = text.lines().collect();
            assert!(lines.len() > 3, "{text}");
            assert!(lines[1].contains("ntdll.dll"), "{text}");
            assert!(!text.contains("Users"), "no folders: {text}");
        }
        // Every thread: this test's own thread is left out, others are there.
        let everything = all(&[]);
        assert!(everything.contains("Thread \""), "{everything}");
    }
}
#[cfg(all(test, windows, target_arch = "x86_64"))]
mod symtest {
    /// With the .pdb beside the program (a test build), its own frames are named.
    #[test]
    fn names_own_code() {
        let f = names_own_code as fn() as usize as u64;
        let named = super::imp::describe(f + 1);
        assert!(
            named.contains("!keybard_overlay_platform::stacks::symtest::names_own_code+0x1"),
            "{named}"
        );
    }
}
