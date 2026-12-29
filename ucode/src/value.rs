use std::cell::Cell;
use std::ffi::CStr;
use std::fmt;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr;

use ucode_sys as sys;

use crate::sync::{vm_rc_ptr_eq, with_vm_lock, VmRc};
use crate::vm::VmInner;

/// High-level `ucode` value kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ValueType {
    Null,
    Integer,
    Boolean,
    String,
    Double,
    Array,
    Object,
    Regexp,
    CFunction,
    Closure,
    Upvalue,
    Resource,
    Program,
    Source,
    Unknown(u32),
}

impl ValueType {
    pub(crate) fn from_raw(raw: sys::uc_type_t) -> Self {
        match raw {
            sys::UC_NULL => Self::Null,
            sys::UC_INTEGER => Self::Integer,
            sys::UC_BOOLEAN => Self::Boolean,
            sys::UC_STRING => Self::String,
            sys::UC_DOUBLE => Self::Double,
            sys::UC_ARRAY => Self::Array,
            sys::UC_OBJECT => Self::Object,
            sys::UC_REGEXP => Self::Regexp,
            sys::UC_CFUNCTION => Self::CFunction,
            sys::UC_CLOSURE => Self::Closure,
            sys::UC_UPVALUE => Self::Upvalue,
            sys::UC_RESOURCE => Self::Resource,
            sys::UC_PROGRAM => Self::Program,
            sys::UC_SOURCE => Self::Source,
            other => Self::Unknown(other as u32),
        }
    }
}

/// A short-lived, owned reference to a `ucode` value tied to the VM lifetime `'vm`.
///
/// `Value<'vm>` owns one reference count on the underlying `uc_value_t *` and releases it on
/// `Drop`. Because VM execution (`Vm::eval`, `Vm::call`, `Vm::gc`) takes `&mut Vm`, an unrooted
/// `Value<'vm>` cannot be held across a garbage collection cycle. To keep a value alive across
/// GC or execution boundaries, root it with [`Vm::root`] to obtain a [`RootedValue`].
///
/// `!Send` and `!Sync` because `uc_vm_t` is strictly single-threaded.
pub struct Value<'vm> {
    pub(crate) raw: *mut sys::uc_value_t,
    /// Owning VM identity pointer used to reject cross-VM value mixing at runtime.
    pub(crate) vm_ptr: *const sys::uc_vm_t,
    // PhantomData<*const ()> guarantees !Send + !Sync; &'vm () ties lifetime to VM borrow.
    pub(crate) _marker: PhantomData<(&'vm (), *const ())>,
}

impl<'vm> Value<'vm> {
    /// Wrap a newly owned `uc_value_t *` (refcount already owned by caller).
    ///
    /// # Safety
    /// `raw` must be either `NULL` (representing `ucode` `null`) or a valid `uc_value_t *`
    /// belonging to `vm_ptr`, whose ownership is transferred to this `Value`.
    #[inline]
    pub(crate) unsafe fn from_owned(vm_ptr: *const sys::uc_vm_t, raw: *mut sys::uc_value_t) -> Self {
        Self {
            raw,
            vm_ptr,
            _marker: PhantomData,
        }
    }

    /// Wrap a borrowed `uc_value_t *`, incrementing its refcount with `ucv_get`.
    ///
    /// # Safety
    /// `raw` must be either `NULL` or a valid `uc_value_t *` belonging to `vm_ptr`.
    #[inline]
    pub(crate) unsafe fn from_borrowed(
        vm_ptr: *const sys::uc_vm_t,
        raw: *mut sys::uc_value_t,
    ) -> Self {
        Self {
            raw: sys::ucv_get(raw),
            vm_ptr,
            _marker: PhantomData,
        }
    }

    /// Assert that this `Value` belongs to `expected_vm`.
    #[inline]
    pub(crate) fn assert_same_vm(&self, expected_vm: *const sys::uc_vm_t) {
        assert_eq!(
            self.vm_ptr, expected_vm,
            "cannot use a ucode Value from one Vm inside another Vm"
        );
    }

    /// Consume this `Value`, transferring ownership of its refcount to C without calling `ucv_put`.
    #[inline]
    pub(crate) fn into_raw(self) -> *mut sys::uc_value_t {
        let raw = self.raw;
        std::mem::forget(self);
        raw
    }

    /// Deserialize this `ucode` value directly into a Rust type via `serde`.
    pub fn deserialize<T: serde::de::DeserializeOwned>(&self) -> crate::Result<T> {
        crate::serde_impl::from_value(self)
    }

    /// Deserialize this `ucode` value with a custom recursion depth limit.
    pub fn deserialize_with_max_depth<T: serde::de::DeserializeOwned>(
        &self,
        max_depth: usize,
    ) -> crate::Result<T> {
        crate::serde_impl::from_value_with_max_depth(self, max_depth)
    }

    /// Borrow the raw `uc_value_t *` without changing its refcount.
    #[inline]
    pub fn as_raw(&self) -> *mut sys::uc_value_t {
        self.raw
    }

    /// Return the `ucode` type of this value.
    #[inline]
    pub fn kind(&self) -> ValueType {
        ValueType::from_raw(unsafe { with_vm_lock(self.vm_ptr, || sys::ucv_type(self.raw)) })
    }

    /// Return the `ucode` type name (e.g. `"null"`, `"int"`, `"string"`, `"array"`, `"object"`).
    pub fn type_name(&self) -> &'static str {
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let ptr = sys::ucv_typename(self.raw);
                if ptr.is_null() {
                    "unknown"
                } else {
                    CStr::from_ptr(ptr).to_str().unwrap_or("unknown")
                }
            })
        }
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        self.kind() == ValueType::Null
    }

    #[inline]
    pub fn is_bool(&self) -> bool {
        self.kind() == ValueType::Boolean
    }

    #[inline]
    pub fn is_int(&self) -> bool {
        self.kind() == ValueType::Integer
    }

    /// Returns `true` if this value is an unsigned 64-bit integer (`ucv_is_u64`).
    #[inline]
    pub fn is_u64(&self) -> bool {
        unsafe { sys::uc_shim_is_u64(self.raw) }
    }

    #[inline]
    pub fn is_double(&self) -> bool {
        self.kind() == ValueType::Double
    }

    #[inline]
    pub fn is_string(&self) -> bool {
        self.kind() == ValueType::String
    }

    #[inline]
    pub fn is_array(&self) -> bool {
        self.kind() == ValueType::Array
    }

    #[inline]
    pub fn is_object(&self) -> bool {
        self.kind() == ValueType::Object
    }

    #[inline]
    pub fn is_resource(&self) -> bool {
        self.kind() == ValueType::Resource
    }

    #[inline]
    pub fn is_callable(&self) -> bool {
        unsafe { sys::uc_shim_is_callable(self.raw) }
    }

    #[inline]
    pub fn is_truish(&self) -> bool {
        unsafe { sys::ucv_is_truish(self.raw) }
    }

    /// Extract boolean if this value is a `UC_BOOLEAN`.
    pub fn as_bool(&self) -> Option<bool> {
        if self.is_bool() {
            Some(unsafe { sys::ucv_boolean_get(self.raw) })
        } else {
            None
        }
    }

    /// Extract signed 64-bit integer if this value is a `UC_INTEGER` that fits in `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        if !self.is_int() {
            return None;
        }
        if self.is_u64() {
            let u = unsafe { sys::ucv_uint64_get(self.raw) };
            i64::try_from(u).ok()
        } else {
            Some(unsafe { sys::ucv_int64_get(self.raw) })
        }
    }

    /// Extract unsigned 64-bit integer if this value is a non-negative `UC_INTEGER`.
    pub fn as_u64(&self) -> Option<u64> {
        if !self.is_int() {
            return None;
        }
        if self.is_u64() {
            Some(unsafe { sys::ucv_uint64_get(self.raw) })
        } else {
            let i = unsafe { sys::ucv_int64_get(self.raw) };
            u64::try_from(i).ok()
        }
    }

    /// Extract `f64` if this value is a `UC_DOUBLE`.
    pub fn as_f64(&self) -> Option<f64> {
        if self.is_double() {
            Some(unsafe { sys::ucv_double_get(self.raw) })
        } else {
            None
        }
    }

    /// Borrow the raw bytes of a `UC_STRING`.
    ///
    /// Works safely for both heap-allocated strings and tagged inline strings because
    /// `_ucv_string_get` returns a pointer into `&self.raw` for tagged strings, which
    /// stays valid for the lifetime of `&self`.
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if !self.is_string() {
            return None;
        }
        unsafe {
            // `_ucv_string_get` does not mutate `*uv`; it only takes its address for
            // tagged inline strings.
            let ptr = sys::_ucv_string_get(&self.raw as *const *mut sys::uc_value_t as *mut *mut sys::uc_value_t);
            if ptr.is_null() {
                return None;
            }
            let len = sys::ucv_string_length(self.raw);
            Some(std::slice::from_raw_parts(ptr as *const u8, len))
        }
    }

    /// Borrow a UTF-8 string slice if this value is a valid UTF-8 `UC_STRING`.
    pub fn as_str(&self) -> Option<&str> {
        self.as_bytes().and_then(|b| std::str::from_utf8(b).ok())
    }

    /// Length of a `UC_ARRAY`, or `None` if not an array.
    pub fn array_len(&self) -> Option<usize> {
        if self.is_array() {
            Some(unsafe { with_vm_lock(self.vm_ptr, || sys::ucv_array_length(self.raw)) })
        } else {
            None
        }
    }

    /// Get element at `index` of a `UC_ARRAY`.
    pub fn array_get(&self, index: usize) -> Option<Value<'vm>> {
        if !self.is_array() {
            return None;
        }
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let len = sys::ucv_array_length(self.raw);
                if index >= len {
                    return None;
                }
                let elem = sys::ucv_array_get(self.raw, index);
                Some(Value::from_borrowed(self.vm_ptr, elem))
            })
        }
    }

    /// Push a value onto a `UC_ARRAY`. Returns `false` if not a mutable array.
    ///
    /// # Panics
    /// Panics if `item` belongs to a different [`Vm`](crate::Vm).
    pub fn array_push(&self, item: Value<'vm>) -> bool {
        item.assert_same_vm(self.vm_ptr);
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                if !self.is_array() || sys::uc_shim_is_constant(self.raw) {
                    return false;
                }
                let raw_item = item.into_raw();
                // ucv_array_push takes ownership of raw_item on mutable UC_ARRAY.
                // Note: ucv_array_push returns `item` (which is NULL if item was null!),
                // so we already checked is_array && !is_constant above.
                sys::ucv_array_push(self.raw, raw_item);
                true
            })
        }
    }

    /// Set element at `index` of a `UC_ARRAY`. Returns `false` if not a mutable array.
    ///
    /// # Panics
    /// Panics if `item` belongs to a different [`Vm`](crate::Vm).
    pub fn array_set(&self, index: usize, item: Value<'vm>) -> bool {
        item.assert_same_vm(self.vm_ptr);
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                if !self.is_array() || sys::uc_shim_is_constant(self.raw) {
                    return false;
                }
                let raw_item = item.into_raw();
                let ok = sys::ucv_array_set(self.raw, index, raw_item);
                if !ok {
                    sys::ucv_put(raw_item);
                }
                ok
            })
        }
    }

    /// Number of entries in a `UC_OBJECT`, or `None` if not an object.
    pub fn object_len(&self) -> Option<usize> {
        if self.is_object() {
            Some(unsafe { with_vm_lock(self.vm_ptr, || sys::ucv_object_length(self.raw)) })
        } else {
            None
        }
    }

    /// Look up a key in a `UC_OBJECT`. Returns `None` if not an object or key does not exist.
    pub fn object_get(&self, key: &str) -> Option<Value<'vm>> {
        if !self.is_object() {
            return None;
        }
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let key_uv =
                    sys::ucv_string_new_length(key.as_ptr() as *const libc::c_char, key.len());
                let mut exists = false;
                let val = sys::ucv_object_lookup(self.raw, key_uv, &mut exists);
                sys::ucv_put(key_uv);
                if exists {
                    Some(Value::from_borrowed(self.vm_ptr, val))
                } else {
                    None
                }
            })
        }
    }

    /// Insert or replace a key-value pair in a `UC_OBJECT`.
    /// Supports arbitrary Rust `&str` keys (including keys with embedded NUL bytes).
    ///
    /// # Panics
    /// Panics if `value` belongs to a different [`Vm`](crate::Vm).
    pub fn object_set(&self, key: &str, value: Value<'vm>) -> bool {
        value.assert_same_vm(self.vm_ptr);
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                if !self.is_object() {
                    return false;
                }
                let key_uv =
                    sys::ucv_string_new_length(key.as_ptr() as *const libc::c_char, key.len());
                let val_uv = value.into_raw();
                // ucv_object_set takes ownership of key_uv and val_uv on success only.
                let ok = sys::ucv_object_set(self.raw, key_uv, val_uv);
                if !ok {
                    sys::ucv_put(key_uv);
                    sys::ucv_put(val_uv);
                }
                ok
            })
        }
    }

    /// Delete a key from a `UC_OBJECT`.
    pub fn object_delete(&self, key: &str) -> bool {
        if !self.is_object() {
            return false;
        }
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let key_uv =
                    sys::ucv_string_new_length(key.as_ptr() as *const libc::c_char, key.len());
                let ok = sys::ucv_object_unset(self.raw, key_uv);
                sys::ucv_put(key_uv);
                ok
            })
        }
    }

    /// Iterate over `(key, value)` pairs of a `UC_OBJECT` using `libucode`'s native
    /// `uc_object_iterator_t`.
    pub fn object_iter(&self) -> Option<ObjectIter<'_, 'vm>> {
        if !self.is_object() {
            return None;
        }
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                // Box the iterator so its address is stable while linked into `obj->iterators`.
                let mut iter_box = Box::new(MaybeUninit::<sys::uc_object_iterator_t>::zeroed());
                let ptr = sys::uc_object_iterator_init(iter_box.as_mut_ptr(), self.raw);
                if ptr.is_null() {
                    return None;
                }
                Some(ObjectIter {
                    iter: iter_box,
                    vm_ptr: self.vm_ptr,
                    _owner: PhantomData,
                })
            })
        }
    }
}

impl Clone for Value<'_> {
    fn clone(&self) -> Self {
        unsafe { with_vm_lock(self.vm_ptr, || Self::from_borrowed(self.vm_ptr, self.raw)) }
    }
}

impl Drop for Value<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { with_vm_lock(self.vm_ptr, || sys::ucv_put(self.raw)) };
        }
    }
}

impl fmt::Debug for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            ValueType::Null => f.write_str("Value::Null"),
            ValueType::Boolean => write!(f, "Value::Bool({:?})", self.as_bool().unwrap()),
            ValueType::Integer => {
                if self.is_u64() {
                    write!(f, "Value::U64({:?})", self.as_u64().unwrap())
                } else {
                    write!(f, "Value::I64({:?})", self.as_i64().unwrap())
                }
            }
            ValueType::Double => write!(f, "Value::Double({:?})", self.as_f64().unwrap()),
            ValueType::String => match self.as_str() {
                Some(s) => write!(f, "Value::String({s:?})"),
                None => write!(f, "Value::Bytes({:?})", self.as_bytes().unwrap()),
            },
            other => write!(f, "Value::{other:?}({:p})", self.raw),
        }
    }
}

/// Iterator over `(key, value)` pairs of a `ucode` object.
///
/// The underlying `uc_object_iterator_t` is heap-pinned in a `Box` because `libucode`
/// links active iterators into an intrusive singly-linked list on `uc_object_t`.
pub struct ObjectIter<'a, 'vm> {
    iter: Box<MaybeUninit<sys::uc_object_iterator_t>>,
    vm_ptr: *const sys::uc_vm_t,
    _owner: PhantomData<&'a Value<'vm>>,
}

impl<'a, 'vm> Iterator for ObjectIter<'a, 'vm> {
    type Item = (Value<'vm>, Value<'vm>);

    fn next(&mut self) -> Option<Self::Item> {
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let mut key: *mut sys::uc_value_t = ptr::null_mut();
                let mut val: *mut sys::uc_value_t = ptr::null_mut();
                if sys::uc_object_iterator_next(self.iter.as_mut_ptr(), &mut key, &mut val) {
                    Some((
                        Value::from_borrowed(self.vm_ptr, key),
                        Value::from_borrowed(self.vm_ptr, val),
                    ))
                } else {
                    None
                }
            })
        }
    }
}

impl Drop for ObjectIter<'_, '_> {
    fn drop(&mut self) {
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                sys::uc_object_iterator_finish(self.iter.as_mut_ptr());
            });
        }
    }
}

/// A GC-rooted handle to a `ucode` value that can outlive `Vm::eval` and `Vm::gc` calls.
///
/// Internally, `RootedValue` stores the value in a VM-registry-backed root table so
/// `ucv_gc(vm)` always marks it (and any cyclic containers reachable from it) as live.
/// It also holds a shared reference to `VmInner` so the VM cannot be freed before all
/// `RootedValue`s are dropped.
///
/// Under the `send` feature, `RootedValue` is `Send` (and `!Sync`); without `send`, it is
/// `!Send` and `!Sync`.
pub struct RootedValue {
    pub(crate) vm: VmRc<VmInner>,
    pub(crate) slot: usize,
    pub(crate) raw: *mut sys::uc_value_t,
    // Cell<()> is Send + !Sync, ensuring RootedValue is always !Sync even when `send` is enabled.
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: Under `feature = "send"`, all operations touching `uc_vm_t` or `raw` (clone, drop,
// kind, as_value, insert_root, remove_root) serialize through `VmInner`'s `ReentrantMutex`,
// and all closures/UserData stored in the VM satisfy `Send`.
#[cfg(feature = "send")]
unsafe impl Send for RootedValue {}

impl RootedValue {
    pub(crate) fn new(vm: VmRc<VmInner>, raw: *mut sys::uc_value_t) -> Self {
        let slot = vm.insert_root(raw);
        Self {
            vm,
            slot,
            raw,
            _not_sync: PhantomData,
        }
    }

    /// Borrow this rooted value as a [`Value<'vm>`] tied to `vm`.
    ///
    /// # Panics
    /// Panics if `self` belongs to a different [`Vm`](crate::Vm) instance.
    pub fn as_value<'vm>(&self, vm: &'vm crate::Vm) -> Value<'vm> {
        assert!(
            vm_rc_ptr_eq(&self.vm, &vm.inner),
            "RootedValue belongs to a different Vm instance"
        );
        let _guard = self.vm.lock();
        unsafe { Value::from_borrowed(vm.inner.vm_ptr(), self.raw) }
    }

    /// Return the `ucode` type of this rooted value.
    pub fn kind(&self) -> ValueType {
        let _guard = self.vm.lock();
        ValueType::from_raw(unsafe { sys::ucv_type(self.raw) })
    }
}

impl Clone for RootedValue {
    fn clone(&self) -> Self {
        Self::new(VmRc::clone(&self.vm), self.raw)
    }
}

impl Drop for RootedValue {
    fn drop(&mut self) {
        self.vm.remove_root(self.slot);
    }
}

impl fmt::Debug for RootedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootedValue")
            .field("slot", &self.slot)
            .field("kind", &self.kind())
            .finish()
    }
}
