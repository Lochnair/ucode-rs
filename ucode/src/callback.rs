use std::any::Any;
use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use ucode_sys as sys;

use crate::error::{Error, Result};
use crate::sync::MaybeSend;
use crate::value::{RootedValue, Value};
use crate::vm::{Context, Vm};

pub(crate) const RUST_CLOSURE_TYPE: &CStr = c"__ucode_rs_closure__";

#[cfg(feature = "send")]
pub(crate) type CallbackFn<'a> =
    Box<dyn for<'ctx> FnMut(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + Send + 'a>;

#[cfg(not(feature = "send"))]
pub(crate) type CallbackFn<'a> =
    Box<dyn for<'ctx> FnMut(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + 'a>;

#[cfg(feature = "send")]
type ScopeSlot = std::sync::Arc<parking_lot::Mutex<Option<CallbackFn<'static>>>>;

#[cfg(not(feature = "send"))]
type ScopeSlot = std::rc::Rc<RefCell<Option<CallbackFn<'static>>>>;

#[cfg(feature = "send")]
struct ClosureBox {
    inner: parking_lot::Mutex<CallbackFn<'static>>,
}

#[cfg(not(feature = "send"))]
struct ClosureBox {
    inner: RefCell<CallbackFn<'static>>,
}

impl ClosureBox {
    fn new(cb: CallbackFn<'static>) -> Self {
        #[cfg(feature = "send")]
        {
            Self {
                inner: parking_lot::Mutex::new(cb),
            }
        }
        #[cfg(not(feature = "send"))]
        {
            Self {
                inner: RefCell::new(cb),
            }
        }
    }

    fn call<'ctx>(&self, ctx: &'ctx mut Context<'_>) -> Result<Value<'ctx>> {
        #[cfg(feature = "send")]
        {
            let Some(mut f) = self.inner.try_lock() else {
                return Err(Error::runtime("re-entrant call to Rust closure"));
            };
            f(ctx)
        }
        #[cfg(not(feature = "send"))]
        {
            let Ok(mut f) = self.inner.try_borrow_mut() else {
                return Err(Error::runtime("re-entrant call to Rust closure"));
            };
            f(ctx)
        }
    }
}

/// Format a Rust panic payload into a readable message.
pub(crate) fn format_panic_payload(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        format!("Rust panic: {s}")
    } else if let Some(s) = payload.downcast_ref::<String>() {
        format!("Rust panic: {s}")
    } else {
        "Rust panic".to_string()
    }
}

/// Raise a Rust [`Error`] as a `ucode` exception (or break/exit signal) on `vm_ptr`.
pub(crate) unsafe fn raise_error_on_vm(vm_ptr: *mut sys::uc_vm_t, err: &Error) {
    match err {
        Error::Break => {
            // Re-arm break_requested so the outer uc_vm_execute_chunk exits with STATUS_BREAK
            // instead of turning Break into a Runtime exception.
            sys::uc_shim_set_break_requested(vm_ptr, true);
            return;
        }
        Error::Exit(code) => {
            (*vm_ptr).arg.s32 = *code;
            sys::uc_shim_raise_exception(vm_ptr, sys::EXCEPTION_EXIT, c"".as_ptr());
            return;
        }
        _ => {}
    }

    let kind = err.exception_type_raw();
    let msg = match err {
        Error::Exception(ex) => ex.message.as_str(),
        other => {
            let formatted = other.to_string();
            let cmsg = CString::new(formatted.replace('\0', "\\0"))
                .unwrap_or_else(|_| CString::new("Rust error").unwrap());
            sys::uc_shim_raise_exception(vm_ptr, kind, cmsg.as_ptr());
            return;
        }
    };
    let cmsg = CString::new(msg.replace('\0', "\\0"))
        .unwrap_or_else(|_| CString::new("Rust error").unwrap());
    sys::uc_shim_raise_exception(vm_ptr, kind, cmsg.as_ptr());
}

/// Raise a `ucode` runtime exception from a plain `&str`.
pub(crate) unsafe fn raise_str_on_vm(
    vm_ptr: *mut sys::uc_vm_t,
    kind: sys::uc_exception_type_t,
    msg: &str,
) {
    let cmsg = CString::new(msg.replace('\0', "\\0"))
        .unwrap_or_else(|_| CString::new("error").unwrap());
    sys::uc_shim_raise_exception(vm_ptr, kind, cmsg.as_ptr());
}

unsafe extern "C" fn closure_free(data: *mut libc::c_void) {
    if data.is_null() {
        return;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(data as *mut ClosureBox));
    }));
    if res.is_err() {
        // Unwinding across an extern "C" boundary is UB; abort cleanly.
        std::process::abort();
    }
}

unsafe extern "C" fn closure_trampoline(
    vm_ptr: *mut sys::uc_vm_t,
    nargs: usize,
) -> *mut sys::uc_value_t {
    let data = sys::uc_shim_fn_thisval(vm_ptr, RUST_CLOSURE_TYPE.as_ptr());
    if data.is_null() {
        raise_str_on_vm(vm_ptr, sys::EXCEPTION_TYPE, "invalid Rust closure receiver");
        return ptr::null_mut();
    }

    let closure_box = &*(data as *const ClosureBox);

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let mut ctx = Context::from_raw(vm_ptr, nargs);
        let val = closure_box.call(&mut ctx)?;
        val.assert_same_vm(vm_ptr);
        Ok(val.into_raw())
    }));

    match outcome {
        Ok(Ok(raw)) => raw,
        Ok(Err(err)) => {
            raise_error_on_vm(vm_ptr, &err);
            ptr::null_mut()
        }
        Err(payload) => {
            let msg = format_panic_payload(payload);
            raise_str_on_vm(vm_ptr, sys::EXCEPTION_RUNTIME, &msg);
            ptr::null_mut()
        }
    }
}

impl Vm {
    pub(crate) fn ensure_closure_type(&self) {
        let _guard = self.inner.lock();
        if self.inner.is_closure_type_registered() {
            return;
        }
        unsafe {
            let vm_ptr = self.inner.vm_ptr();
            let proto = sys::ucv_object_new(vm_ptr);
            let call_fn = sys::ucv_cfunction_new(c"__call__".as_ptr(), Some(closure_trampoline));
            sys::ucv_object_add(proto, c"__call__".as_ptr(), call_fn);
            sys::uc_shim_set_constant(proto, true);
            // RUST_CLOSURE_TYPE is a &'static CStr, so its pointer outlives the VM.
            sys::ucv_resource_type_add(
                vm_ptr,
                RUST_CLOSURE_TYPE.as_ptr(),
                proto,
                Some(closure_free),
            );
        }
        self.inner.mark_closure_type_registered();
    }

    fn create_closure_box(&self, cb: CallbackFn<'static>) -> Value<'_> {
        let _guard = self.inner.lock();
        self.ensure_closure_type();
        let boxed = Box::new(ClosureBox::new(cb));
        let raw_data = Box::into_raw(boxed) as *mut libc::c_void;
        unsafe {
            let res = sys::uc_shim_resource_create(
                self.inner.vm_ptr(),
                RUST_CLOSURE_TYPE.as_ptr(),
                raw_data,
            );
            if res.is_null() {
                drop(Box::from_raw(raw_data as *mut ClosureBox));
                panic!("failed to create Rust closure resource");
            }
            Value::from_owned(self.inner.vm_ptr(), res)
        }
    }

    /// Wrap a `'static` Rust `Fn` closure as a callable `ucode` value.
    ///
    /// Uses `libucode`'s native `__call__` metamethod on `UC_RESOURCE`, so the returned
    /// value can be called directly from `ucode` scripts (`f(a, b)`) with zero wrapper
    /// bytecode overhead.
    pub fn create_function<F>(&self, f: F) -> Value<'_>
    where
        F: for<'ctx> Fn(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + MaybeSend + 'static,
    {
        self.create_closure_box(Box::new(f))
    }

    /// Wrap a `'static` Rust `FnMut` closure as a callable `ucode` value.
    ///
    /// Re-entrant calls into the same `FnMut` closure are caught and converted into a
    /// `ucode` runtime exception rather than causing aliased `&mut` UB.
    pub fn create_function_mut<F>(&self, f: F) -> Value<'_>
    where
        F: for<'ctx> FnMut(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + MaybeSend + 'static,
    {
        self.create_closure_box(Box::new(f))
    }

    /// Execute a closure with a [`Scope`] that allows registering non-`'static` Rust callbacks
    /// borrowing local stack state (`'env`).
    ///
    /// When the scope exits (normally or via panic), every scoped callback is detached so
    /// any callback stashed in `global` or elsewhere raises an expired-scope `ucode` exception
    /// instead of dereferencing dangling stack borrows.
    pub fn scope<'env, R, F>(&mut self, f: F) -> R
    where
        F: FnOnce(&mut Scope<'_, 'env>) -> R,
    {
        let mut scope = Scope {
            vm: self,
            slots: RefCell::new(Vec::new()),
            _env: PhantomData,
        };
        f(&mut scope)
    }
}

/// A scope for creating non-`'static` Rust callbacks that borrow stack data for `'env`.
///
/// Invariant in `'env` to prevent lifetime smuggling.
pub struct Scope<'vm, 'env> {
    vm: &'vm mut Vm,
    slots: RefCell<Vec<ScopeSlot>>,
    _env: PhantomData<fn(&'env ()) -> &'env ()>,
}

impl<'vm, 'env> Scope<'vm, 'env> {
    /// Wrap a non-`'static` `Fn` closure borrowing `'env` as a callable `ucode` value.
    pub fn create_function<F>(&self, f: F) -> Value<'_>
    where
        F: for<'ctx> Fn(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + MaybeSend + 'env,
    {
        self.create_function_mut(f)
    }

    /// Wrap a non-`'static` `FnMut` closure borrowing `'env` as a callable `ucode` value.
    ///
    /// If the returned value is stashed (e.g. in `global`) and invoked after `Vm::scope`
    /// returns, it raises a `ucode` runtime exception (`"scoped Rust callback called after scope expired"`).
    pub fn create_function_mut<F>(&self, f: F) -> Value<'_>
    where
        F: for<'ctx> FnMut(&'ctx mut Context<'_>) -> Result<Value<'ctx>> + MaybeSend + 'env,
    {
        let boxed: CallbackFn<'env> = Box::new(f);
        // SAFETY: We erase `'env` to `'static` only to store the closure inside a slot tracked
        // by `self.slots`. `Scope::drop` unconditionally clears every slot to `None` (dropping
        // `boxed`) before `'env` can end, even when unwinding, aborting if a slot cannot be locked.
        let erased: CallbackFn<'static> = unsafe { std::mem::transmute(boxed) };

        #[cfg(feature = "send")]
        let slot: ScopeSlot = std::sync::Arc::new(parking_lot::Mutex::new(Some(erased)));
        #[cfg(not(feature = "send"))]
        let slot: ScopeSlot = std::rc::Rc::new(RefCell::new(Some(erased)));

        self.slots.borrow_mut().push(slot.clone());

        let slot_for_cb = slot;
        let wrapper: CallbackFn<'static> = Box::new(move |ctx| {
            #[cfg(feature = "send")]
            let mut guard = slot_for_cb
                .try_lock()
                .ok_or_else(|| Error::runtime("re-entrant call to scoped Rust callback"))?;
            #[cfg(not(feature = "send"))]
            let mut guard = slot_for_cb
                .try_borrow_mut()
                .map_err(|_| Error::runtime("re-entrant call to scoped Rust callback"))?;

            let cb = guard
                .as_mut()
                .ok_or_else(|| Error::runtime("scoped Rust callback called after scope expired"))?;
            cb(ctx)
        });

        self.vm.create_closure_box(wrapper)
    }

    /// Set a global variable on the VM.
    pub fn set_global(&self, name: &str, value: Value<'_>) -> bool {
        self.vm.set_global(name, value)
    }

    /// Get a global variable from the VM.
    pub fn get_global(&self, name: &str) -> Option<Value<'_>> {
        self.vm.get_global(name)
    }

    /// Root a value on the VM.
    pub fn root(&self, value: &Value<'_>) -> RootedValue {
        self.vm.root(value)
    }

    /// Evaluate a `ucode` script within this scope, returning a GC-rooted [`RootedValue`].
    pub fn eval_rooted(&mut self, source: &str) -> Result<RootedValue> {
        self.vm.eval_rooted(source)
    }

    /// Evaluate a `ucode` script within this scope, deserializing the result via `serde`.
    pub fn eval_into<T: serde::de::DeserializeOwned>(&mut self, source: &str) -> Result<T> {
        self.vm.eval_into(source)
    }

    /// Evaluate a `ucode` script within this scope.
    pub fn eval(&mut self, source: &str) -> Result<Value<'_>> {
        self.vm.eval(source)
    }

    /// Evaluate a named `ucode` script within this scope.
    pub fn eval_named(&mut self, name: &str, source: &str) -> Result<Value<'_>> {
        self.vm.eval_named(name, source)
    }

    /// Run a GC cycle within this scope.
    pub fn gc(&mut self) {
        self.vm.gc();
    }

    /// Access the underlying VM immutably.
    pub fn vm(&self) -> &Vm {
        self.vm
    }
}

impl Drop for Scope<'_, '_> {
    fn drop(&mut self) {
        // Drain in reverse (LIFO) order and guarantee every slot is cleared before `'env` ends.
        // If a slot were somehow still borrowed/locked, abort cleanly rather than allowing a
        // `'env` borrow to escape its lifetime.
        for slot in self.slots.get_mut().drain(..).rev() {
            #[cfg(feature = "send")]
            match slot.try_lock() {
                Some(mut guard) => *guard = None,
                None => std::process::abort(),
            }
            #[cfg(not(feature = "send"))]
            match slot.try_borrow_mut() {
                Ok(mut guard) => *guard = None,
                Err(_) => std::process::abort(),
            }
        }
    }
}
