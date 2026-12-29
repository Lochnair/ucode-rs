//! Synchronization primitives that compile to zero-cost single-threaded types by default,
//! or `Arc` + `parking_lot::ReentrantMutex` when the `send` feature is enabled.

use ucode_sys as sys;

/// Marker trait equal to `Send` when the `send` feature is enabled, and unconstrained otherwise.
#[cfg(feature = "send")]
pub trait MaybeSend: Send {}

#[cfg(feature = "send")]
impl<T: Send + ?Sized> MaybeSend for T {}

/// Marker trait equal to `Send` when the `send` feature is enabled, and unconstrained otherwise.
#[cfg(not(feature = "send"))]
pub trait MaybeSend {}

#[cfg(not(feature = "send"))]
impl<T: ?Sized> MaybeSend for T {}

#[cfg(feature = "send")]
pub(crate) type VmRc<T> = std::sync::Arc<T>;

#[cfg(not(feature = "send"))]
pub(crate) type VmRc<T> = std::rc::Rc<T>;

#[inline]
pub(crate) fn vm_rc_as_ptr<T>(rc: &VmRc<T>) -> *const T {
    VmRc::as_ptr(rc)
}

#[inline]
pub(crate) fn vm_rc_ptr_eq<T>(a: &VmRc<T>, b: &VmRc<T>) -> bool {
    VmRc::ptr_eq(a, b)
}

/// Clone a `VmRc<T>` from a raw pointer previously obtained via `vm_rc_as_ptr`.
///
/// # Safety
/// `ptr` must point to a live `VmRc<T>` allocation with strong count >= 1.
#[inline]
pub(crate) unsafe fn vm_rc_clone_from_raw<T>(ptr: *const T) -> VmRc<T> {
    VmRc::increment_strong_count(ptr);
    VmRc::from_raw(ptr)
}

#[cfg(feature = "send")]
pub(crate) struct VmLock(parking_lot::ReentrantMutex<()>);

#[cfg(feature = "send")]
pub(crate) type VmLockGuard<'a> = parking_lot::ReentrantMutexGuard<'a, ()>;

#[cfg(feature = "send")]
impl VmLock {
    pub(crate) fn new() -> Self {
        Self(parking_lot::ReentrantMutex::new(()))
    }

    #[inline]
    pub(crate) fn lock(&self) -> VmLockGuard<'_> {
        self.0.lock()
    }
}

#[cfg(not(feature = "send"))]
pub(crate) struct VmLock;

#[cfg(not(feature = "send"))]
pub(crate) struct VmLockGuard<'a>(std::marker::PhantomData<&'a ()>);

#[cfg(not(feature = "send"))]
impl VmLock {
    pub(crate) fn new() -> Self {
        Self
    }

    #[inline]
    pub(crate) fn lock(&self) -> VmLockGuard<'_> {
        VmLockGuard(std::marker::PhantomData)
    }
}

/// Execute `f` while holding the VM's re-entrant lock (no-op when `send` is disabled).
///
/// # Safety
/// `vm_ptr` must be a valid, live `uc_vm_t` whose `reserved` field holds a valid `*const VmInner`.
#[inline]
pub(crate) unsafe fn with_vm_lock<R>(vm_ptr: *const sys::uc_vm_t, f: impl FnOnce() -> R) -> R {
    #[cfg(feature = "send")]
    {
        let inner_ptr = sys::uc_shim_vm_get_reserved(vm_ptr) as *const crate::vm::VmInner;
        debug_assert!(!inner_ptr.is_null(), "VmInner missing from uc_vm_t.reserved");
        let _guard = (*inner_ptr).lock();
        f()
    }
    #[cfg(not(feature = "send"))]
    {
        let _ = vm_ptr;
        f()
    }
}
