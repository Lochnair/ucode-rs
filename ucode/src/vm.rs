use std::any::TypeId;
use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::{Arc, Mutex};

use ucode_sys as sys;

use crate::error::{Error, Exception, Result};
use crate::sync::{vm_rc_as_ptr, vm_rc_clone_from_raw, vm_rc_ptr_eq, VmLock, VmLockGuard, VmRc};
use crate::value::{RootedValue, Value};

const ROOT_TABLE_KEY: &CStr = c"__ucode_rs_roots__";

/// Configuration options for creating a [`Vm`].
#[derive(Debug, Clone)]
pub struct VmConfig {
    /// Parse scripts in raw mode (no `{% ... %}` template tags required). Default: `true`.
    pub raw_mode: bool,
    /// Enable strict variable declarations. Default: `false`.
    pub strict_declarations: bool,
    /// Strip leading whitespace before template blocks. Default: `false`.
    pub lstrip_blocks: bool,
    /// Trim trailing newline after template blocks. Default: `false`.
    pub trim_blocks: bool,
    /// Load the `ucode` standard library into the global scope. Default: `true`.
    pub load_stdlib: bool,
    /// Enable automatic garbage collection with the given allocation interval (`None` to disable).
    /// Default: `Some(1000)` (`UC_GC_DEFAULT_INTERVAL`).
    pub gc_interval: Option<u16>,
    /// Additional module search paths (e.g. `"/usr/share/ucode/*.uc"`).
    pub module_search_paths: Vec<String>,
}

impl Default for VmConfig {
    fn default() -> Self {
        Self {
            raw_mode: true,
            strict_declarations: false,
            lstrip_blocks: false,
            trim_blocks: false,
            load_stdlib: true,
            gc_interval: Some(unsafe { sys::uc_shim_gc_default_interval() }),
            module_search_paths: Vec::new(),
        }
    }
}

/// Shared state backing [`BreakHandle`], decoupling watchdog interruption from the VM
/// execution mutex while preventing teardown races with `uc_vm_free`.
struct BreakState {
    vm_ptr: Mutex<Option<*mut sys::uc_vm_t>>,
}

// SAFETY: `vm_ptr` is only accessed while holding the `BreakState` mutex, solely to invoke
// `uc_vm_break_request(vm)` before `VmInner::drop` sets it to `None` and calls `uc_vm_free`.
unsafe impl Send for BreakState {}
unsafe impl Sync for BreakState {}

/// A thread-safe handle (`Clone + Send + Sync`) for interrupting a running `ucode` script
/// from another thread (such as a watchdog timer).
///
/// Calling [`BreakHandle::request_break`] never blocks on VM execution, and is a safe no-op
/// if the [`Vm`] has already been dropped.
#[derive(Clone)]
pub struct BreakHandle {
    state: Arc<BreakState>,
}

impl BreakHandle {
    /// Returns `true` if the linked `libucode` supports `uc_vm_break_request`.
    ///
    /// Upstream `ucode` (including the `vendored` feature and OpenWrt SNAPSHOT) returns `true`.
    /// Older packaged `libucode` builds such as OpenWrt 25.12.7 do not provide
    /// `uc_vm_break_request`, in which case this returns `false` and [`Self::request_break`]
    /// is a no-op.
    pub fn is_supported() -> bool {
        unsafe { sys::uc_shim_has_break() }
    }

    /// Request that the associated [`Vm`] interrupt execution at the next bytecode boundary
    /// and return [`Error::Break`].
    ///
    /// Safe to call from any thread at any time, including after the [`Vm`] has been dropped.
    /// If [`Self::is_supported`] is `false`, this is a no-op.
    pub fn request_break(&self) {
        let guard = self.state.vm_ptr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(vm_ptr) = *guard {
            unsafe {
                sys::uc_shim_break_request(vm_ptr);
            }
        }
    }
}

/// Heap-pinned VM state shared between [`Vm`] and [`RootedValue`].
///
/// Both `vm` (`uc_vm_t`) and `config` (`uc_parse_config_t`) are heap-allocated inside `Box`
/// and never moved after `uc_vm_init`, satisfying `libucode`'s intrusive GC list pointers.
pub(crate) struct VmInner {
    lock: VmLock,
    vm: Box<UnsafeCell<sys::uc_vm_t>>,
    config: Box<UnsafeCell<sys::uc_parse_config_t>>,
    break_state: Arc<BreakState>,
    root_free_slots: RefCell<Vec<usize>>,
    root_next_slot: Cell<usize>,
    /// `ucv_resource_type_add` stores the raw `const char *` name pointer without copying.
    /// We keep all registered `CString`s alive here until after `uc_vm_free`.
    restype_names: RefCell<Vec<CString>>,
    /// Maps registered `UserData::type_name()` -> Rust `TypeId` to prevent colliding
    /// resource types from reusing another type's destructor (`userdata_free::<A>`).
    userdata_types: RefCell<HashMap<String, TypeId>>,
    closure_type_registered: Cell<bool>,
}

// SAFETY: When `feature = "send"` is enabled, every operation accessing `uc_vm_t` or any
// interior-mutable field of `VmInner` serializes through `self.lock` (`ReentrantMutex`), and
// all Rust closures / `UserData` stored in the VM are required to be `Send`.
#[cfg(feature = "send")]
unsafe impl Send for VmInner {}
#[cfg(feature = "send")]
unsafe impl Sync for VmInner {}

impl VmInner {
    pub(crate) fn new(cfg: VmConfig) -> Self {
        let config_box = Box::new(UnsafeCell::new(unsafe { sys::uc_default_parse_config }));
        unsafe {
            let c = &mut *config_box.get();
            c.raw_mode = cfg.raw_mode;
            c.strict_declarations = cfg.strict_declarations;
            c.lstrip_blocks = cfg.lstrip_blocks;
            c.trim_blocks = cfg.trim_blocks;
            c.setup_signal_handlers = false;
            c.module_search_path = sys::uc_search_path_t {
                count: 0,
                entries: ptr::null_mut(),
            };
            c.force_dynlink_list = sys::uc_search_path_t {
                count: 0,
                entries: ptr::null_mut(),
            };
            for path in &cfg.module_search_paths {
                if let Ok(cpath) = CString::new(path.as_str()) {
                    sys::uc_shim_search_path_add(&mut c.module_search_path, cpath.as_ptr());
                }
            }
        }

        let vm_box = Box::new(UnsafeCell::new(unsafe {
            MaybeUninit::<sys::uc_vm_t>::zeroed().assume_init()
        }));

        let vm_ptr = vm_box.get();
        unsafe {
            let cfg_ptr = config_box.get();
            sys::uc_vm_init(vm_ptr, cfg_ptr);

            // Silence default stderr exception printing; we extract structured errors instead.
            sys::uc_vm_exception_handler_set(vm_ptr, None);

            if cfg.load_stdlib {
                let scope = sys::uc_vm_scope_get(vm_ptr);
                sys::uc_stdlib_load(scope);
            }

            if let Some(interval) = cfg.gc_interval {
                sys::uc_vm_gc_start(vm_ptr, interval);
            }

            // Initialize the VM-registry-backed root table for RootedValue handles.
            let roots = sys::ucv_array_new(vm_ptr);
            sys::uc_vm_registry_set(vm_ptr, ROOT_TABLE_KEY.as_ptr(), roots);
        }

        let break_state = Arc::new(BreakState {
            vm_ptr: Mutex::new(Some(vm_ptr)),
        });

        Self {
            lock: VmLock::new(),
            vm: vm_box,
            config: config_box,
            break_state,
            root_free_slots: RefCell::new(Vec::new()),
            root_next_slot: Cell::new(0),
            restype_names: RefCell::new(Vec::new()),
            userdata_types: RefCell::new(HashMap::new()),
            closure_type_registered: Cell::new(false),
        }
    }

    #[inline]
    pub(crate) fn lock(&self) -> VmLockGuard<'_> {
        self.lock.lock()
    }

    #[inline]
    pub(crate) fn vm_ptr(&self) -> *mut sys::uc_vm_t {
        self.vm.get()
    }

    #[inline]
    pub(crate) fn config_ptr(&self) -> *mut sys::uc_parse_config_t {
        self.config.get()
    }

    /// Store a value in the VM registry root array and return its slot index.
    pub(crate) fn insert_root(&self, raw: *mut sys::uc_value_t) -> usize {
        let _guard = self.lock();
        let slot = if let Some(s) = self.root_free_slots.borrow_mut().pop() {
            s
        } else {
            let s = self.root_next_slot.get();
            self.root_next_slot.set(s + 1);
            s
        };

        unsafe {
            let roots = sys::uc_vm_registry_get(self.vm_ptr(), ROOT_TABLE_KEY.as_ptr());
            debug_assert!(!roots.is_null(), "root table missing from VM registry");
            let owned = sys::ucv_get(raw);
            let ok = sys::ucv_array_set(roots, slot, owned);
            if !ok {
                sys::ucv_put(owned);
                panic!("failed to store value in VM root table");
            }
        }
        slot
    }

    /// Clear a root slot and return it to the free list.
    pub(crate) fn remove_root(&self, slot: usize) {
        let _guard = self.lock();
        unsafe {
            let roots = sys::uc_vm_registry_get(self.vm_ptr(), ROOT_TABLE_KEY.as_ptr());
            if !roots.is_null() {
                sys::ucv_array_set(roots, slot, ptr::null_mut());
            }
        }
        self.root_free_slots.borrow_mut().push(slot);
    }

    /// Intern a resource type name so its `const char *` pointer remains valid for the VM's lifetime.
    pub(crate) fn intern_restype_name(&self, name: &str) -> Result<*const libc::c_char> {
        let _guard = self.lock();
        let cstr = CString::new(name)
            .map_err(|_| Error::Conversion("resource type name contains interior NUL".into()))?;
        let mut names = self.restype_names.borrow_mut();
        if let Some(existing) = names.iter().find(|s| s.as_c_str() == cstr.as_c_str()) {
            return Ok(existing.as_ptr());
        }
        let ptr = cstr.as_ptr();
        names.push(cstr);
        Ok(ptr)
    }

    pub(crate) fn lookup_userdata_type(&self, name: &str) -> Option<TypeId> {
        let _guard = self.lock();
        self.userdata_types.borrow().get(name).copied()
    }

    pub(crate) fn record_userdata_type(&self, name: &str, type_id: TypeId) {
        let _guard = self.lock();
        self.userdata_types
            .borrow_mut()
            .insert(name.to_string(), type_id);
    }

    pub(crate) fn is_closure_type_registered(&self) -> bool {
        let _guard = self.lock();
        self.closure_type_registered.get()
    }

    pub(crate) fn mark_closure_type_registered(&self) {
        let _guard = self.lock();
        self.closure_type_registered.set(true);
    }
}

impl Drop for VmInner {
    fn drop(&mut self) {
        // Detach BreakHandle first so no watchdog thread can call `uc_vm_break_request`
        // concurrently with `uc_vm_break_cleanup` / `uc_vm_free`.
        {
            let mut guard = self
                .break_state
                .vm_ptr
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *guard = None;
        }
        unsafe {
            sys::uc_shim_vm_set_reserved(self.vm_ptr(), ptr::null_mut());
            // Free the VM first while `config` and `restype_names` are still alive.
            sys::uc_vm_free(self.vm_ptr());
            let c = &mut *self.config_ptr();
            sys::uc_shim_search_path_free(&mut c.module_search_path);
            sys::uc_shim_search_path_free(&mut c.force_dynlink_list);
        }
    }
}

/// An exclusive handle to an active `uc_vm_t` used inside Rust callbacks and from
/// [`Vm::ctx`].
///
/// Both argument accessors ([`Context::arg`], [`Context::args`]) and value constructors
/// borrow `&self`, while [`Context::call`] requires `&mut self` and takes [`RootedValue`]
/// handles. This guarantees at compile time that no unrooted [`Value`] (including children
/// extracted from callback arguments) can survive across a `ucode` call or GC cycle.
///
/// Always `!Send` and `!Sync`.
pub struct Context<'vm> {
    pub(crate) vm_ptr: *mut sys::uc_vm_t,
    pub(crate) nargs: usize,
    pub(crate) _guard: Option<VmLockGuard<'vm>>,
    pub(crate) _marker: PhantomData<(&'vm mut (), *const ())>,
}

impl<'vm> Context<'vm> {
    #[inline]
    pub(crate) unsafe fn from_raw(vm_ptr: *mut sys::uc_vm_t, nargs: usize) -> Self {
        Self {
            vm_ptr,
            nargs,
            _guard: None,
            _marker: PhantomData,
        }
    }

    /// Number of arguments passed to the current Rust callback (`0` outside callbacks).
    #[inline]
    pub fn arg_count(&self) -> usize {
        self.nargs
    }

    /// Fetch the `i`-th argument passed to the current Rust callback, borrowing `&self`.
    ///
    /// Returns `None` if `i >= self.arg_count()`.
    #[inline]
    pub fn arg(&self, i: usize) -> Option<Value<'_>> {
        if i >= self.nargs {
            return None;
        }
        unsafe {
            let raw = sys::uc_shim_fn_arg(self.vm_ptr, self.nargs, i);
            Some(Value::from_borrowed(self.vm_ptr, raw))
        }
    }

    /// Collect all arguments passed to the current Rust callback, borrowing `&self`.
    pub fn args(&self) -> Vec<Value<'_>> {
        (0..self.nargs)
            .map(|i| unsafe {
                let raw = sys::uc_shim_fn_arg(self.vm_ptr, self.nargs, i);
                Value::from_borrowed(self.vm_ptr, raw)
            })
            .collect()
    }

    fn clone_vm_inner(&self) -> VmRc<VmInner> {
        unsafe {
            let ptr = sys::uc_shim_vm_get_reserved(self.vm_ptr) as *const VmInner;
            assert!(
                !ptr.is_null(),
                "VmInner pointer missing from uc_vm_t.reserved"
            );
            vm_rc_clone_from_raw(ptr)
        }
    }

    /// Root a [`Value`] so it survives [`Context::call`] and garbage collection.
    ///
    /// # Panics
    /// Panics if `value` belongs to a different [`Vm`].
    pub fn root(&self, value: &Value<'_>) -> RootedValue {
        value.assert_same_vm(self.vm_ptr);
        RootedValue::new(self.clone_vm_inner(), value.as_raw())
    }

    /// Borrow a [`RootedValue`] as a short-lived [`Value`] tied to this `Context`.
    ///
    /// # Panics
    /// Panics if `rooted` belongs to a different [`Vm`].
    pub fn unroot(&self, rooted: &RootedValue) -> Value<'_> {
        assert_eq!(
            rooted.vm.vm_ptr(),
            self.vm_ptr,
            "RootedValue belongs to a different Vm instance"
        );
        unsafe { Value::from_borrowed(self.vm_ptr, rooted.raw) }
    }

    #[inline]
    pub fn null(&self) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, ptr::null_mut()) }
    }

    #[inline]
    pub fn bool(&self, b: bool) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_boolean_new(b)) }
    }

    #[inline]
    pub fn i64(&self, n: i64) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_int64_new(n)) }
    }

    #[inline]
    pub fn u64(&self, n: u64) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_uint64_new(n)) }
    }

    #[inline]
    pub fn f64(&self, n: f64) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_double_new(n)) }
    }

    #[inline]
    pub fn string(&self, s: &str) -> Value<'_> {
        self.bytes(s.as_bytes())
    }

    #[inline]
    pub fn bytes(&self, b: &[u8]) -> Value<'_> {
        unsafe {
            Value::from_owned(
                self.vm_ptr,
                sys::ucv_string_new_length(b.as_ptr() as *const libc::c_char, b.len()),
            )
        }
    }

    #[inline]
    pub fn array(&self) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_array_new(self.vm_ptr)) }
    }

    #[inline]
    pub fn array_with_capacity(&self, len: usize) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_array_new_length(self.vm_ptr, len)) }
    }

    #[inline]
    pub fn object(&self) -> Value<'_> {
        unsafe { Value::from_owned(self.vm_ptr, sys::ucv_object_new(self.vm_ptr)) }
    }

    #[inline]
    pub fn object_with_capacity(&self, size: usize) -> Value<'_> {
        unsafe {
            Value::from_owned(self.vm_ptr, sys::uc_shim_object_new_size(self.vm_ptr, size))
        }
    }

    /// Serialize a Rust value directly into a `ucode` [`Value`].
    pub fn to_value<T: serde::Serialize + ?Sized>(&self, value: &T) -> Result<Value<'_>> {
        crate::serde_impl::to_value(self, value)
    }

    /// Deserialize a Rust value directly from a `ucode` [`Value`].
    pub fn from_value<T: serde::de::DeserializeOwned>(&self, value: &Value<'_>) -> Result<T> {
        crate::serde_impl::from_value(value)
    }

    /// Borrow the global scope object.
    pub fn globals(&self) -> Value<'_> {
        unsafe { Value::from_borrowed(self.vm_ptr, sys::uc_vm_scope_get(self.vm_ptr)) }
    }

    /// Invoke a rooted callable `ucode` value with the given rooted arguments.
    ///
    /// Requires `&mut self` and [`RootedValue`] handles so no unrooted [`Value`] (including
    /// children extracted from callback arguments) can be held across a call or GC cycle.
    ///
    /// # Panics
    /// Panics if `func` or any element of `args` belongs to a different [`Vm`].
    pub fn call(&mut self, func: &RootedValue, args: &[&RootedValue]) -> Result<Value<'_>> {
        assert_eq!(
            func.vm.vm_ptr(),
            self.vm_ptr,
            "RootedValue belongs to a different Vm instance"
        );
        for a in args {
            assert_eq!(
                a.vm.vm_ptr(),
                self.vm_ptr,
                "RootedValue belongs to a different Vm instance"
            );
        }
        if args.len() > u16::MAX as usize {
            return Err(Error::runtime("too many arguments (max 65535)"));
        }
        unsafe {
            if !sys::uc_shim_is_callable(func.raw) {
                let tn = sys::ucv_typename(func.raw);
                let name = if tn.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(tn).to_string_lossy().into_owned()
                };
                return Err(Error::NotCallable(name));
            }
            let depth_before = (*self.vm_ptr).callframes.count;
            let stack_before = (*self.vm_ptr).stack.count;
            sys::uc_vm_stack_push(self.vm_ptr, sys::ucv_get(func.raw));
            for a in args {
                sys::uc_vm_stack_push(self.vm_ptr, sys::ucv_get(a.raw));
            }
            let ex = sys::uc_vm_call(self.vm_ptr, false, args.len());
            if ex != sys::EXCEPTION_NONE {
                if ex == sys::EXCEPTION_EXIT {
                    let code = (*self.vm_ptr).arg.s32;
                    return Err(Error::Exit(code));
                }
                return Err(Error::Exception(Exception::from_vm(self.vm_ptr)));
            }
            // `uc_vm_call` discards `STATUS_BREAK` from `uc_vm_execute_chunk` and leaves
            // interrupted frames on `vm->callframes`. Detect and unwind them cleanly!
            if (*self.vm_ptr).callframes.count > depth_before {
                sys::uc_shim_reset_frames_to_depth(self.vm_ptr, depth_before, stack_before);
                return Err(Error::Break);
            }
            let ret = sys::uc_vm_stack_pop(self.vm_ptr);
            Ok(Value::from_owned(self.vm_ptr, ret))
        }
    }
}

/// Safe handle to a `libucode` virtual machine.
///
/// By default, `Vm` is `!Send` and `!Sync`. With the opt-in `send` feature enabled,
/// `Vm` is `Send` (and `!Sync`), serializing VM access with a re-entrant mutex.
pub struct Vm {
    pub(crate) inner: VmRc<VmInner>,
    // Cell<()> is Send + !Sync, ensuring Vm is always !Sync even when `send` is enabled.
    _not_sync: PhantomData<Cell<()>>,
}

impl Vm {
    /// Create a new `ucode` VM with default configuration (`raw_mode = true`, stdlib loaded).
    pub fn new() -> Self {
        Self::with_config(VmConfig::default())
    }

    /// Create a new `ucode` VM with custom configuration.
    pub fn with_config(config: VmConfig) -> Self {
        let inner = VmRc::new(VmInner::new(config));
        // Store a non-owning pointer to VmInner in `uc_vm_t.reserved` (unused by libucode)
        // so `Context::root` and `with_vm_lock` can access `VmInner` from C trampolines and `Value`.
        unsafe {
            sys::uc_shim_vm_set_reserved(
                inner.vm_ptr(),
                vm_rc_as_ptr(&inner) as *mut libc::c_void,
            );
        }
        Self {
            inner,
            _not_sync: PhantomData,
        }
    }

    /// Obtain a thread-safe [`BreakHandle`] (`Clone + Send + Sync`) that can interrupt
    /// runaway scripts on this VM from another thread.
    pub fn break_handle(&self) -> BreakHandle {
        BreakHandle {
            state: Arc::clone(&self.inner.break_state),
        }
    }

    /// Serialize a Rust value directly into a `ucode` [`Value`].
    pub fn to_value<T: serde::Serialize + ?Sized>(&self, value: &T) -> Result<Value<'_>> {
        let _guard = self.inner.lock();
        crate::serde_impl::to_value_raw(self.inner.vm_ptr(), value)
    }

    /// Deserialize a Rust value directly from a `ucode` [`Value`].
    pub fn from_value<T: serde::de::DeserializeOwned>(&self, value: &Value<'_>) -> Result<T> {
        let _guard = self.inner.lock();
        crate::serde_impl::from_value(value)
    }

    /// Deserialize a Rust value from a `ucode` [`Value`] with a custom recursion depth limit.
    pub fn from_value_with_max_depth<T: serde::de::DeserializeOwned>(
        &self,
        value: &Value<'_>,
        max_depth: usize,
    ) -> Result<T> {
        let _guard = self.inner.lock();
        crate::serde_impl::from_value_with_max_depth(value, max_depth)
    }

    /// Obtain an exclusive [`Context`] for executing calls or constructing values on this VM.
    ///
    /// Takes `&mut self` so no unrooted [`Value<'vm>`] can be held across [`Context::call`].
    #[inline]
    pub fn ctx(&mut self) -> Context<'_> {
        let guard = self.inner.lock();
        Context {
            vm_ptr: self.inner.vm_ptr(),
            nargs: 0,
            _guard: Some(guard),
            _marker: PhantomData,
        }
    }

    /// Root a short-lived [`Value`] so it survives garbage collection and VM execution.
    ///
    /// # Panics
    /// Panics if `value` belongs to a different [`Vm`].
    pub fn root(&self, value: &Value<'_>) -> RootedValue {
        value.assert_same_vm(self.inner.vm_ptr());
        RootedValue::new(VmRc::clone(&self.inner), value.as_raw())
    }

    /// Trigger a full mark-and-sweep garbage collection cycle.
    ///
    /// Takes `&mut self` so no unrooted [`Value<'vm>`] can be alive across the collection.
    pub fn gc(&mut self) {
        let _guard = self.inner.lock();
        unsafe {
            sys::ucv_gc(self.inner.vm_ptr());
        }
    }

    /// Enable automatic GC after every `interval` allocations.
    pub fn gc_start(&mut self, interval: u16) -> bool {
        let _guard = self.inner.lock();
        unsafe { sys::uc_vm_gc_start(self.inner.vm_ptr(), interval) }
    }

    /// Disable automatic GC.
    pub fn gc_stop(&mut self) -> bool {
        let _guard = self.inner.lock();
        unsafe { sys::uc_vm_gc_stop(self.inner.vm_ptr()) }
    }

    /// Return the global scope object (`global`).
    pub fn globals(&self) -> Value<'_> {
        let _guard = self.inner.lock();
        let vm_ptr = self.inner.vm_ptr();
        unsafe { Value::from_borrowed(vm_ptr, sys::uc_vm_scope_get(vm_ptr)) }
    }

    /// Set a global variable by name.
    ///
    /// # Panics
    /// Panics if `value` belongs to a different [`Vm`].
    pub fn set_global(&self, name: &str, value: Value<'_>) -> bool {
        let _guard = self.inner.lock();
        value.assert_same_vm(self.inner.vm_ptr());
        self.globals().object_set(name, value)
    }

    /// Get a global variable by name.
    pub fn get_global(&self, name: &str) -> Option<Value<'_>> {
        let _guard = self.inner.lock();
        self.globals().object_get(name)
    }

    /// Compile and execute a `ucode` script, returning a GC-rooted [`RootedValue`].
    pub fn eval_rooted(&mut self, source: &str) -> Result<RootedValue> {
        self.eval_named_rooted("[eval]", source)
    }

    /// Compile and execute a named `ucode` script, returning a GC-rooted [`RootedValue`].
    pub fn eval_named_rooted(&mut self, name: &str, source: &str) -> Result<RootedValue> {
        let inner = VmRc::clone(&self.inner);
        let _guard = inner.lock();
        let raw = {
            let val = self.eval_named(name, source)?;
            val.into_raw()
        };
        let rooted = RootedValue::new(VmRc::clone(&inner), raw);
        unsafe { sys::ucv_put(raw) };
        Ok(rooted)
    }

    /// Compile and execute a `ucode` script, directly deserializing the result via `serde`.
    pub fn eval_into<T: serde::de::DeserializeOwned>(&mut self, source: &str) -> Result<T> {
        self.eval_named_into("[eval]", source)
    }

    /// Compile and execute a named `ucode` script, directly deserializing the result via `serde`.
    pub fn eval_named_into<T: serde::de::DeserializeOwned>(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<T> {
        let inner = VmRc::clone(&self.inner);
        let _guard = inner.lock();
        let val = self.eval_named(name, source)?;
        crate::serde_impl::from_value(&val)
    }

    /// Compile and execute a `ucode` script, returning its result.
    ///
    /// Takes `&mut self` so unrooted [`Value`] handles cannot cross execution/GC boundaries.
    pub fn eval(&mut self, source: &str) -> Result<Value<'_>> {
        self.eval_named("[eval]", source)
    }

    /// Compile and execute a `ucode` script with a custom chunk name (used in stacktraces).
    pub fn eval_named(&mut self, name: &str, source: &str) -> Result<Value<'_>> {
        let _guard = self.inner.lock();
        let cname = CString::new(name)
            .map_err(|_| Error::InvalidSource("chunk name contains interior NUL".into()))?;

        // fmemopen(_, 0, "rb") can fail on macOS/glibc; mirror uc_source_new_slurp's "\n" fallback.
        let bytes = if source.is_empty() {
            b"\n".as_slice()
        } else {
            source.as_bytes()
        };

        unsafe {
            // uc_source_new_buffer takes ownership of a malloc'd buffer and frees it in uc_source_put.
            let buf = libc::malloc(bytes.len()) as *mut libc::c_char;
            if buf.is_null() {
                return Err(Error::InvalidSource("out of memory".into()));
            }
            ptr::copy_nonoverlapping(bytes.as_ptr() as *const libc::c_char, buf, bytes.len());

            let src = sys::uc_source_new_buffer(cname.as_ptr(), buf, bytes.len());
            if src.is_null() {
                libc::free(buf as *mut libc::c_void);
                return Err(Error::InvalidSource("uc_source_new_buffer failed".into()));
            }

            let mut err_ptr: *mut libc::c_char = ptr::null_mut();
            let prog = sys::uc_compile(self.inner.config_ptr(), src, &mut err_ptr);
            sys::uc_shim_source_put(src);

            if prog.is_null() {
                let msg = if err_ptr.is_null() {
                    "unknown compile error".to_string()
                } else {
                    let s = CStr::from_ptr(err_ptr).to_string_lossy().into_owned();
                    libc::free(err_ptr as *mut libc::c_void);
                    s
                };
                return Err(Error::Compile(msg));
            }

            if !err_ptr.is_null() {
                libc::free(err_ptr as *mut libc::c_void);
            }

            let vm_ptr = self.inner.vm_ptr();
            let mut retval: *mut sys::uc_value_t = ptr::null_mut();
            let status = sys::uc_vm_execute(vm_ptr, prog, &mut retval);

            match status {
                sys::STATUS_OK => {
                    sys::uc_shim_program_put(prog);
                    Ok(Value::from_owned(vm_ptr, retval))
                }
                sys::STATUS_EXIT => {
                    let code = if !retval.is_null() && sys::ucv_type(retval) == sys::UC_INTEGER {
                        let c = sys::ucv_int64_get(retval) as i32;
                        sys::ucv_put(retval);
                        c
                    } else {
                        sys::ucv_put(retval);
                        (*vm_ptr).arg.s32
                    };
                    sys::uc_shim_program_put(prog);
                    Err(Error::Exit(code))
                }
                status if sys::uc_shim_status_is_break(status) => {
                    sys::ucv_put(retval);
                    // STATUS_BREAK leaves interrupted callframes and stack slots behind for
                    // debugger resume; unwind them cleanly so subsequent eval() calls work.
                    sys::uc_shim_reset_after_break(vm_ptr);
                    sys::uc_shim_program_put(prog);
                    Err(Error::Break)
                }
                _ => {
                    sys::ucv_put(retval);
                    let ex = Exception::from_vm(vm_ptr);
                    sys::uc_shim_program_put(prog);
                    Err(Error::Exception(ex))
                }
            }
        }
    }

    /// Call a rooted callable `ucode` value with the given rooted arguments.
    pub fn call_rooted(&mut self, func: &RootedValue, args: &[&RootedValue]) -> Result<Value<'_>> {
        let _guard = self.inner.lock();
        assert!(
            vm_rc_ptr_eq(&func.vm, &self.inner),
            "RootedValue belongs to a different Vm instance"
        );
        for a in args {
            assert!(
                vm_rc_ptr_eq(&a.vm, &self.inner),
                "RootedValue belongs to a different Vm instance"
            );
        }

        if args.len() > u16::MAX as usize {
            return Err(Error::runtime("too many arguments (max 65535)"));
        }

        let vm_ptr = self.inner.vm_ptr();
        unsafe {
            if !sys::uc_shim_is_callable(func.raw) {
                let tn = sys::ucv_typename(func.raw);
                let name = if tn.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(tn).to_string_lossy().into_owned()
                };
                return Err(Error::NotCallable(name));
            }
            let depth_before = (*vm_ptr).callframes.count;
            let stack_before = (*vm_ptr).stack.count;
            sys::uc_vm_stack_push(vm_ptr, sys::ucv_get(func.raw));
            for a in args {
                sys::uc_vm_stack_push(vm_ptr, sys::ucv_get(a.raw));
            }
            let ex = sys::uc_vm_call(vm_ptr, false, args.len());
            if ex != sys::EXCEPTION_NONE {
                if ex == sys::EXCEPTION_EXIT {
                    let code = (*vm_ptr).arg.s32;
                    return Err(Error::Exit(code));
                }
                return Err(Error::Exception(Exception::from_vm(vm_ptr)));
            }
            // `uc_vm_call` discards `STATUS_BREAK` from `uc_vm_execute_chunk` and leaves
            // interrupted frames on `vm->callframes`. Detect and unwind them cleanly!
            if (*vm_ptr).callframes.count > depth_before {
                sys::uc_shim_reset_frames_to_depth(vm_ptr, depth_before, stack_before);
                return Err(Error::Break);
            }
            let ret = sys::uc_vm_stack_pop(vm_ptr);
            Ok(Value::from_owned(vm_ptr, ret))
        }
    }

    // Convenience value constructors (immutable `&self`, tied to VM lifetime & identity).
    #[inline]
    pub fn null(&self) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe { Value::from_owned(self.inner.vm_ptr(), ptr::null_mut()) }
    }

    #[inline]
    pub fn bool(&self, b: bool) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe { Value::from_owned(self.inner.vm_ptr(), sys::ucv_boolean_new(b)) }
    }

    #[inline]
    pub fn i64(&self, n: i64) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe { Value::from_owned(self.inner.vm_ptr(), sys::ucv_int64_new(n)) }
    }

    #[inline]
    pub fn u64(&self, n: u64) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe { Value::from_owned(self.inner.vm_ptr(), sys::ucv_uint64_new(n)) }
    }

    #[inline]
    pub fn f64(&self, n: f64) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe { Value::from_owned(self.inner.vm_ptr(), sys::ucv_double_new(n)) }
    }

    #[inline]
    pub fn string(&self, s: &str) -> Value<'_> {
        self.bytes(s.as_bytes())
    }

    #[inline]
    pub fn bytes(&self, b: &[u8]) -> Value<'_> {
        let _guard = self.inner.lock();
        unsafe {
            Value::from_owned(
                self.inner.vm_ptr(),
                sys::ucv_string_new_length(b.as_ptr() as *const libc::c_char, b.len()),
            )
        }
    }

    #[inline]
    pub fn array(&self) -> Value<'_> {
        let _guard = self.inner.lock();
        let vm_ptr = self.inner.vm_ptr();
        unsafe { Value::from_owned(vm_ptr, sys::ucv_array_new(vm_ptr)) }
    }

    #[inline]
    pub fn object(&self) -> Value<'_> {
        let _guard = self.inner.lock();
        let vm_ptr = self.inner.vm_ptr();
        unsafe { Value::from_owned(vm_ptr, sys::ucv_object_new(vm_ptr)) }
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}
