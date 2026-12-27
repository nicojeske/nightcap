//! What a `no_std` library has to bring itself: an allocator, a lock and a panic handler, all from libc.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::ops::{Deref, DerefMut};

struct Malloc;

// SAFETY: malloc's memory is aligned to 16 bytes; larger alignments go through posix_memalign
unsafe impl GlobalAlloc for Malloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: plain libc allocation
        unsafe {
            if layout.align() <= 16 {
                return libc::malloc(layout.size()).cast();
            }
            let mut p: *mut c_void = core::ptr::null_mut();
            if libc::posix_memalign(&mut p, layout.align(), layout.size()) != 0 {
                return core::ptr::null_mut();
            }
            p.cast()
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _: Layout) {
        // SAFETY: allocated by malloc or posix_memalign
        unsafe { libc::free(ptr.cast()) }
    }
}

#[cfg_attr(not(test), global_allocator)]
#[allow(dead_code)]
static ALLOCATOR: Malloc = Malloc;

#[cfg(not(test))]
#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: abort never returns
    unsafe { libc::abort() }
}

// The precompiled `alloc` is built for unwinding and names the unwinding personality; nothing unwinds with
// `panic = "abort"`, but an undefined symbol would keep the loader from loading the library. Hidden, so it
// stays the library's own.
#[cfg(all(not(test), any(target_arch = "x86_64", target_arch = "x86")))]
core::arch::global_asm!(
    ".text",
    ".globl rust_eh_personality",
    ".hidden rust_eh_personality",
    "rust_eh_personality:",
    "ud2",
);

pub struct Mutex<T> {
    lock: UnsafeCell<libc::pthread_mutex_t>,
    value: UnsafeCell<T>,
}

// SAFETY: the value is only reached while the pthread mutex is held
unsafe impl<T> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self {
        Mutex { lock: UnsafeCell::new(libc::PTHREAD_MUTEX_INITIALIZER), value: UnsafeCell::new(value) }
    }

    pub fn lock(&self) -> Guard<'_, T> {
        // SAFETY: a statically initialised mutex that never moves
        unsafe { libc::pthread_mutex_lock(self.lock.get()) };
        Guard(self)
    }
}

pub struct Guard<'a, T>(&'a Mutex<T>);

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the lock is held
        unsafe { &*self.0.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the lock is held
        unsafe { &mut *self.0.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: locked by this guard
        unsafe { libc::pthread_mutex_unlock(self.0.lock.get()) };
    }
}
