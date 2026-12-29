use std::any::TypeId;
use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use ucode_sys as sys;

use crate::callback::{format_panic_payload, raise_error_on_vm, raise_str_on_vm};
use crate::error::{Error, Result};
use crate::sync::{with_vm_lock, MaybeSend};
use crate::value::Value;
use crate::vm::{Context, Vm};

fn method_table_type_name(type_name: &str) -> String {
    format!("__ucode_rs_mt__:{type_name}")
}

/// Trait for exposing custom Rust structs as `ucode` resources with methods.
pub trait UserData: Sized + MaybeSend + 'static {
    /// Resource type name exposed to `ucode` (e.g. `"myapp.Counter"`).
    /// Must not contain interior NUL bytes.
    fn type_name() -> &'static str {
        std::any::type_name::<Self>()
    }

    /// Register methods on this type's `ucode` prototype.
    fn methods(_methods: &mut UserDataMethods<Self>) {}
}

#[cfg(feature = "send")]
type ImmutableMethod<T> =
    Box<dyn for<'ctx> Fn(&'ctx mut Context<'_>, &T) -> Result<Value<'ctx>> + Send>;
#[cfg(not(feature = "send"))]
type ImmutableMethod<T> =
    Box<dyn for<'ctx> Fn(&'ctx mut Context<'_>, &T) -> Result<Value<'ctx>>>;

#[cfg(feature = "send")]
type MutableMethod<T> =
    Box<dyn for<'ctx> Fn(&'ctx mut Context<'_>, &mut T) -> Result<Value<'ctx>> + Send>;
#[cfg(not(feature = "send"))]
type MutableMethod<T> =
    Box<dyn for<'ctx> Fn(&'ctx mut Context<'_>, &mut T) -> Result<Value<'ctx>>>;

enum MethodKind<T> {
    Immutable(ImmutableMethod<T>),
    Mutable(MutableMethod<T>),
}

/// Builder for registering methods on a [`UserData`] type.
pub struct UserDataMethods<T> {
    methods: HashMap<String, MethodKind<T>>,
}

impl<T> UserDataMethods<T> {
    fn new() -> Self {
        Self {
            methods: HashMap::new(),
        }
    }

    /// Register a method that borrows `&T` immutably.
    pub fn add_method<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: for<'ctx> Fn(&'ctx mut Context<'_>, &T) -> Result<Value<'ctx>> + MaybeSend + 'static,
    {
        self.methods
            .insert(name.into(), MethodKind::Immutable(Box::new(f)));
    }

    /// Register a method that borrows `&mut T` mutably.
    ///
    /// Re-entrant aliasing is caught at runtime via `RefCell::try_borrow_mut` and
    /// converted into a `ucode` runtime exception.
    pub fn add_method_mut<F>(&mut self, name: impl Into<String>, f: F)
    where
        F: for<'ctx> Fn(&'ctx mut Context<'_>, &mut T) -> Result<Value<'ctx>> + MaybeSend + 'static,
    {
        self.methods
            .insert(name.into(), MethodKind::Mutable(Box::new(f)));
    }
}

/// `#[repr(C)]` wrapper stored inside a `ucode` `UC_RESOURCE`'s `data` pointer.
/// Putting `type_id` first allows verifying exact Rust type identity before downcasting.
#[repr(C)]
struct UserDataBox<T> {
    type_id: TypeId,
    data: RefCell<T>,
}

struct MethodTable<T> {
    type_id: TypeId,
    methods: HashMap<String, MethodKind<T>>,
}

fn method_table_registry_key(type_name: &str) -> Result<CString> {
    CString::new(format!("__ucode_rs_methods__:{type_name}"))
        .map_err(|_| Error::Conversion("UserData type name contains interior NUL".into()))
}

unsafe extern "C" fn userdata_free<T: 'static>(data: *mut libc::c_void) {
    if data.is_null() {
        return;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(data as *mut UserDataBox<T>));
    }));
    if res.is_err() {
        std::process::abort();
    }
}

unsafe extern "C" fn method_table_free<T: 'static>(data: *mut libc::c_void) {
    if data.is_null() {
        return;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        drop(Box::from_raw(data as *mut MethodTable<T>));
    }));
    if res.is_err() {
        std::process::abort();
    }
}

unsafe extern "C" fn userdata_method_trampoline<T: UserData>(
    vm_ptr: *mut sys::uc_vm_t,
    nargs: usize,
) -> *mut sys::uc_value_t {
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<*mut sys::uc_value_t> {
        let method_name_ptr = sys::uc_shim_fn_name(vm_ptr);
        if method_name_ptr.is_null() {
            return Err(Error::runtime("missing method name in callframe"));
        }
        let method_name = CStr::from_ptr(method_name_ptr)
            .to_str()
            .map_err(|_| Error::runtime("invalid UTF-8 in method name"))?;

        let type_name = T::type_name();
        let type_cstr = CString::new(type_name)
            .map_err(|_| Error::runtime("UserData type name contains interior NUL"))?;

        let data_ptr = sys::uc_shim_fn_thisval(vm_ptr, type_cstr.as_ptr());
        if data_ptr.is_null() {
            return Err(Error::type_error(format!(
                "expected `{type_name}` receiver for method `{method_name}`"
            )));
        }
        let ud_box = &*(data_ptr as *const UserDataBox<T>);
        if ud_box.type_id != TypeId::of::<T>() {
            return Err(Error::type_error(format!(
                "UserData type mismatch for `{type_name}`"
            )));
        }

        let reg_key = method_table_registry_key(type_name)?;
        let table_uv = sys::uc_vm_registry_get(vm_ptr, reg_key.as_ptr());
        if table_uv.is_null() {
            return Err(Error::runtime(format!(
                "method table missing for `{type_name}`"
            )));
        }
        let table_type_cstr = CString::new(method_table_type_name(type_name))
            .map_err(|_| Error::runtime("UserData type name contains interior NUL"))?;
        let table_ptr = sys::ucv_resource_data(table_uv, table_type_cstr.as_ptr());
        if table_ptr.is_null() {
            return Err(Error::runtime(format!(
                "invalid method table for `{type_name}`"
            )));
        }
        let table = &*(table_ptr as *const MethodTable<T>);
        if table.type_id != TypeId::of::<T>() {
            return Err(Error::runtime(format!(
                "method table type mismatch for `{type_name}`"
            )));
        }

        let method = table.methods.get(method_name).ok_or_else(|| {
            Error::runtime(format!("unknown method `{method_name}` on `{type_name}`"))
        })?;

        let mut ctx = Context::from_raw(vm_ptr, nargs);

        let val = match method {
            MethodKind::Immutable(f) => {
                let borrowed = ud_box.data.try_borrow().map_err(|_| {
                    Error::runtime(format!(
                        "cannot immutably borrow `{type_name}`: already mutably borrowed"
                    ))
                })?;
                f(&mut ctx, &*borrowed)?
            }
            MethodKind::Mutable(f) => {
                let mut borrowed = ud_box.data.try_borrow_mut().map_err(|_| {
                    Error::runtime(format!(
                        "cannot mutably borrow `{type_name}`: already borrowed (re-entrant call)"
                    ))
                })?;
                f(&mut ctx, &mut *borrowed)?
            }
        };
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
    /// Ensure a [`UserData`] type and its methods are registered on this VM.
    fn ensure_userdata_type<T: UserData>(&self) -> Result<*const libc::c_char> {
        let _guard = self.inner.lock();
        let type_name = T::type_name();
        let type_id = TypeId::of::<T>();

        if let Some(existing) = self.inner.lookup_userdata_type(type_name) {
            if existing == type_id {
                return self.inner.intern_restype_name(type_name);
            }
            return Err(Error::Conversion(format!(
                "UserData type name `{type_name}` is already registered for a different Rust type"
            )));
        }

        let interned_name = self.inner.intern_restype_name(type_name)?;
        let vm_ptr = self.inner.vm_ptr();

        unsafe {
            if !sys::ucv_resource_type_lookup(vm_ptr, interned_name).is_null() {
                return Err(Error::Conversion(format!(
                    "resource type name `{type_name}` is already registered in this VM"
                )));
            }

            let mut builder = UserDataMethods::<T>::new();
            T::methods(&mut builder);

            let proto = sys::ucv_object_new(vm_ptr);
            for method_name in builder.methods.keys() {
                let cname = CString::new(method_name.as_str()).map_err(|_| {
                    sys::ucv_put(proto);
                    Error::Conversion("method name contains interior NUL".into())
                })?;
                let cfn = sys::ucv_cfunction_new(
                    cname.as_ptr(),
                    Some(userdata_method_trampoline::<T>),
                );
                sys::ucv_object_add(proto, cname.as_ptr(), cfn);
            }
            // Freeze the prototype so hostile scripts cannot mutate or delete methods.
            sys::uc_shim_set_constant(proto, true);

            // Store the MethodTable<T> in the VM registry as a resource with a per-type
            // resource type name so each T gets its exact `method_table_free::<T>` destructor.
            let table_type_name =
                self.inner.intern_restype_name(&method_table_type_name(type_name))?;
            let exact_table_restype = sys::ucv_resource_type_add(
                vm_ptr,
                table_type_name,
                ptr::null_mut(),
                Some(method_table_free::<T>),
            );

            let table = Box::new(MethodTable {
                type_id,
                methods: builder.methods,
            });
            let table_raw = Box::into_raw(table) as *mut libc::c_void;
            let table_uv = sys::ucv_resource_new(exact_table_restype, table_raw);
            let reg_key = method_table_registry_key(type_name)?;
            sys::uc_vm_registry_set(vm_ptr, reg_key.as_ptr(), table_uv);

            sys::ucv_resource_type_add(
                vm_ptr,
                interned_name,
                proto,
                Some(userdata_free::<T>),
            );
        }

        self.inner.record_userdata_type(type_name, type_id);
        Ok(interned_name)
    }

    /// Wrap a Rust [`UserData`] value as a `ucode` resource.
    pub fn create_userdata<T: UserData>(&self, value: T) -> Result<Value<'_>> {
        let _guard = self.inner.lock();
        let interned_name = self.ensure_userdata_type::<T>()?;
        let boxed = Box::new(UserDataBox {
            type_id: TypeId::of::<T>(),
            data: RefCell::new(value),
        });
        let raw_data = Box::into_raw(boxed) as *mut libc::c_void;
        unsafe {
            let res = sys::uc_shim_resource_create(self.inner.vm_ptr(), interned_name, raw_data);
            if res.is_null() {
                drop(Box::from_raw(raw_data as *mut UserDataBox<T>));
                return Err(Error::Conversion(format!(
                    "failed to create UserData resource `{}`",
                    T::type_name()
                )));
            }
            Ok(Value::from_owned(self.inner.vm_ptr(), res))
        }
    }
}

impl Value<'_> {
    /// Immutably borrow a Rust [`UserData`] value stored inside this `ucode` resource.
    pub fn borrow_userdata<T: UserData>(&self) -> Result<Ref<'_, T>> {
        let ud_box = self.userdata_box::<T>()?;
        ud_box.data.try_borrow().map_err(|_| {
            Error::runtime(format!(
                "cannot immutably borrow `{}`: already mutably borrowed",
                T::type_name()
            ))
        })
    }

    /// Mutably borrow a Rust [`UserData`] value stored inside this `ucode` resource.
    pub fn borrow_userdata_mut<T: UserData>(&self) -> Result<RefMut<'_, T>> {
        let ud_box = self.userdata_box::<T>()?;
        ud_box.data.try_borrow_mut().map_err(|_| {
            Error::runtime(format!(
                "cannot mutably borrow `{}`: already borrowed",
                T::type_name()
            ))
        })
    }

    fn userdata_box<T: UserData>(&self) -> Result<&UserDataBox<T>> {
        let type_name = T::type_name();
        let cstr = CString::new(type_name)
            .map_err(|_| Error::Conversion("UserData type name contains interior NUL".into()))?;
        unsafe {
            with_vm_lock(self.vm_ptr, || {
                let ptr = sys::ucv_resource_data(self.raw, cstr.as_ptr());
                if ptr.is_null() {
                    return Err(Error::type_error(format!(
                        "expected `{type_name}`, got `{}`",
                        self.type_name()
                    )));
                }
                let ud_box = &*(ptr as *const UserDataBox<T>);
                if ud_box.type_id != TypeId::of::<T>() {
                    return Err(Error::type_error(format!(
                        "UserData type mismatch for `{type_name}`"
                    )));
                }
                Ok(ud_box)
            })
        }
    }
}
