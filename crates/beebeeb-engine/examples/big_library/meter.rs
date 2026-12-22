//! What this process has used so far, from the operating system's own counters.

/// One reading. Memory is a level; reads and CPU count up from the start of the process.
#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    /// Windows: private bytes (what Task Manager calls the commit size). Linux: `RssAnon`.
    pub private_bytes: u64,
    /// The highest so far. Windows: of the private bytes. Linux: of the whole resident size (`VmHWM`).
    pub peak_bytes: u64,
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

    pub fn read() -> Reading {
        let io = std::fs::read_to_string("/proc/self/io").unwrap_or_default();
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        Reading {
            private_bytes: number(&status, "RssAnon:") * 1024,
            peak_bytes: number(&status, "VmHWM:") * 1024,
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

    pub fn read() -> Reading {
        let size = std::mem::size_of::<MemoryCounters>() as u32;
        let mut memory = MemoryCounters { size, ..Default::default() };
        let mut io = IO_COUNTERS::default();
        let mut handles = 0u32;
        // SAFETY: the pseudo-handle of this process; every struct outlives its call and `size` is the struct's own.
        unsafe {
            let me = GetCurrentProcess();
            let _ = K32GetProcessMemoryInfo(me, &mut memory, size);
            let _ = GetProcessIoCounters(me, &mut io);
            let _ = GetProcessHandleCount(me, &mut handles);
        }
        Reading {
            private_bytes: memory.private as u64,
            peak_bytes: memory.peak_pagefile as u64,
            handles: u64::from(handles),
            read_calls: io.ReadOperationCount,
            read_bytes: io.ReadTransferCount,
            cpu_ms: cpu_ms(),
        }
    }
}

pub use os::{cpu_ms, read};
