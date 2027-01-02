//! Hands freed memory back to Windows after work that held a lot of it for a moment.
//!
//! The heap returns a large block at once, a small one only when its whole page is free; the pages between stay with
//! this process. `HeapOptimizeResources` asks every heap to let go of what it keeps ready. It moves nothing that is in
//! use and leaves the working set alone. Elsewhere than on Windows this does nothing.

/// Asks the heaps to give back what they keep, and logs the private memory before and after. `what` names the work
/// that just ended. Call it after that work's large values are dropped, and off the async workers.
#[cfg(target_os = "windows")]
pub fn after(what: &'static str) {
    let before = match private_mb() {
        Ok(mb) => mb,
        Err(error) => return tracing::debug!(what, %error, "memory could not be read"),
    };
    if let Err(error) = optimize_heaps() {
        return tracing::debug!(what, %error, "memory not given back");
    }
    match private_mb() {
        Ok(after_mb) => tracing::info!(what, before_mb = before, after_mb, "memory given back"),
        Err(error) => tracing::debug!(what, %error, "memory could not be read"),
    }
}

#[cfg(not(target_os = "windows"))]
pub fn after(_what: &'static str) {}

/// The private bytes of this process, in whole MB.
#[cfg(target_os = "windows")]
fn private_mb() -> windows::core::Result<u64> {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;

    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: size,
        ..Default::default()
    };
    // SAFETY: the pointer is to a live local of `size` bytes, which begins with the fields of
    // PROCESS_MEMORY_COUNTERS; the call writes at most `size` bytes. The handle of this process needs no closing.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            std::ptr::from_mut(&mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )?;
    }
    Ok(counters.PrivateUsage as u64 / (1024 * 1024))
}

/// `HeapOptimizeResources` on every heap of this process.
#[cfg(target_os = "windows")]
fn optimize_heaps() -> windows::core::Result<()> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
    use windows::Win32::System::SystemServices::HEAP_OPTIMIZE_RESOURCES_INFORMATION;

    let information = HEAP_OPTIMIZE_RESOURCES_INFORMATION { Version: 1, Flags: 0 };
    // SAFETY: a null handle means every heap of this process for this class; `information` is a live local of the size
    // given, only read during the call. Blocks in use are not touched.
    unsafe {
        HeapSetInformation(
            HANDLE::default(),
            HeapOptimizeResources,
            Some(std::ptr::from_ref(&information).cast()),
            std::mem::size_of::<HEAP_OPTIMIZE_RESOURCES_INFORMATION>(),
        )
    }
}
