//! What this process has used so far, from the operating system's own counters.

/// One reading. Memory is a level; reads and CPU count up from the start of the process.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    /// Windows: private bytes (what Task Manager calls the commit size). Linux: `RssAnon`.
    pub private_bytes: u64,
    /// Windows: open handles. Linux: open file descriptors.
    pub handles: u64,
    pub read_calls: u64,
    pub read_bytes: u64,
    pub cpu_ms: u64,
}

#[cfg(unix)]
mod os {
    use super::Reading;

    pub fn cpu_ms() -> u64 {
        // SAFETY: `usage` is a plain struct that outlives the call.
        let usage = unsafe {
            let mut usage: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut usage);
            usage
        };
        let ms = |t: libc::timeval| t.tv_sec as u64 * 1000 + t.tv_usec as u64 / 1000;
        ms(usage.ru_utime) + ms(usage.ru_stime)
    }

    /// The number after `field` in one of `/proc/self`'s text files.
    fn number(text: &str, field: &str) -> u64 {
        text.lines()
            .find_map(|line| line.strip_prefix(field))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    /// From here on the peak counts anew (`man proc`, `clear_refs`).
    pub fn forget_peak() {
        let _ = std::fs::write("/proc/self/clear_refs", "5");
    }

    /// The highest resident size since [`forget_peak`]: the kernel's own record, with the shared pages (the program
    /// itself, about 20 MB) in it. Read by hand: `read_to_string` would add several counted reads to every look.
    pub fn peak_now() -> u64 {
        let mut text = [0u8; 4096];
        let got = std::fs::File::open("/proc/self/status").and_then(|mut f| std::io::Read::read(&mut f, &mut text));
        number(&String::from_utf8_lossy(&text[..got.unwrap_or(0)]), "VmHWM:") * 1024
    }

    pub fn read() -> Reading {
        let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        Reading {
            private_bytes: number(&status, "RssAnon:") * 1024,
            handles: std::fs::read_dir("/proc/self/fd").map_or(0, |dir| dir.count() as u64),
            read_calls: number(&io, "syscr:"),
            read_bytes: number(&io, "rchar:"),
            cpu_ms: cpu_ms(),
        }
    }
}

#[cfg(windows)]
mod os {
    use super::Reading;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessHandleCount, GetProcessIoCounters, GetProcessTimes, IO_COUNTERS,
    };

    /// `PROCESS_MEMORY_COUNTERS_EX`. Declared here so the engine's own list of `windows` features does not grow for
    /// a test tool.
    #[repr(C)]
    #[derive(Default)]
    struct MemoryCounters {
        size: u32,
        page_faults: u32,
        peak_working_set: usize,
        working_set: usize,
        quota: [usize; 4],
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut MemoryCounters, size: u32) -> i32;
    }

    pub fn cpu_ms() -> u64 {
        let mut t = [FILETIME::default(); 4];
        let [made, ended, kernel, user] = &mut t;
        // SAFETY: the pseudo-handle of this process; the four structs outlive the call.
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), made, ended, kernel, user) };
        let ticks = |t: &FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        (ticks(&t[2]) + ticks(&t[3])) / 10_000
    }

    /// Windows keeps no peak that can be started anew: [`peak_now`] is called at every look and the caller keeps the
    /// highest, so a peak between two looks (50 ms) is not seen.
    pub fn forget_peak() {}

    pub fn peak_now() -> u64 {
        memory().private as u64
    }

    fn memory() -> MemoryCounters {
        let size = std::mem::size_of::<MemoryCounters>() as u32;
        let mut memory = MemoryCounters { size, ..Default::default() };
        // SAFETY: the pseudo-handle of this process; `memory` outlives the call and `size` is its own.
        let _ = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size) };
        memory
    }

    pub fn read() -> Reading {
        let mut io = IO_COUNTERS::default();
        let mut handles = 0u32;
        // SAFETY: the pseudo-handle of this process; both outlive their call.
        unsafe {
            let me = GetCurrentProcess();
            let _ = GetProcessIoCounters(me, &mut io);
            let _ = GetProcessHandleCount(me, &mut handles);
        }
        Reading {
            private_bytes: memory().private as u64,
            handles: u64::from(handles),
            read_calls: io.ReadOperationCount,
            read_bytes: io.ReadTransferCount,
            cpu_ms: cpu_ms(),
        }
    }
}

pub use os::{cpu_ms, forget_peak, peak_now, read};
