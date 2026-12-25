use std::alloc::GlobalAlloc;
use std::alloc::Layout;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::Relaxed;

static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enable() {
    ENABLED.store(true, Relaxed);
}

/// Zeroes `size` bytes in a way the compiler can't drop, even when nothing reads them again.
unsafe fn clear(memory: *mut u8, size: usize) {
    unsafe {
        memory.write_bytes(0, size);
        std::arch::asm!("/* {0} */", in(reg) memory, options(nostack, preserves_flags));
    }
}

/// Clears the stack below the caller, where returned crypto calls leave copies of key schedules.
#[inline(never)]
pub fn clear_stack() {
    let mut below = std::mem::MaybeUninit::<[u8; 65_536]>::uninit();
    // SAFETY: the buffer is this frame's own memory.
    unsafe { clear(below.as_mut_ptr().cast(), 65_536) };
}

/// Clears heap memory as it is freed once enabled, so a reused runner keeps no native copy of an earlier callback's keys.
pub struct Wiping<A>(pub A);

// SAFETY: every method forwards to the inner allocator with the caller's own guarantees.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Wiping<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        if ENABLED.load(Relaxed) {
            unsafe { clear(memory, layout.size()) };
        }
        unsafe { self.0.dealloc(memory, layout) }
    }

    unsafe fn realloc(&self, memory: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if !ENABLED.load(Relaxed) {
            return unsafe { self.0.realloc(memory, layout, size) };
        }
        unsafe {
            let moved = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !moved.is_null() {
                moved.copy_from_nonoverlapping(memory, layout.size().min(size));
                self.dealloc(memory, layout);
            }
            moved
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::System;
    use std::sync::atomic::AtomicUsize;

    static CLEARED: AtomicUsize = AtomicUsize::new(0);

    struct Checked;

    unsafe impl GlobalAlloc for Checked {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
            let freed = unsafe { std::slice::from_raw_parts(memory, layout.size()) };
            if freed.iter().all(|byte| *byte == 0) {
                CLEARED.fetch_add(1, Relaxed);
            }
            unsafe { System.dealloc(memory, layout) }
        }
    }

    #[test]
    fn freed_and_moved_memory_is_cleared() {
        enable();
        let heap = Wiping(Checked);
        let layout = Layout::array::<u8>(32).unwrap();
        unsafe {
            let first = heap.alloc(layout);
            first.write_bytes(7, 32);
            let moved = heap.realloc(first, layout, 64);
            assert_eq!(CLEARED.load(Relaxed), 1);
            assert_eq!(std::slice::from_raw_parts(moved, 32), [7; 32]);
            moved.write_bytes(7, 64);
            heap.dealloc(moved, Layout::array::<u8>(64).unwrap());
        }
        assert_eq!(CLEARED.load(Relaxed), 2);
    }
}
