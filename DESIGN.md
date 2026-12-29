# `ucode-rs` Design Notes

This document summarizes the key architectural decisions made after auditing the upstream `libucode` C headers and implementation (`ucode-sys/vendor/ucode`), including places where the implementation intentionally deviates from initial assumptions.

## 1. `ucode-sys`: Thin C Shim vs. `wrap_static_fns` / `lh_table`

- **No `lh_table` dependency:** Upstream `libucode` has replaced `json-c`'s `lh_table` in `uc_object_t` with its own insertion-ordered hash table and exposes a public iterator API (`uc_object_iterator_init`, `uc_object_iterator_next`, `uc_object_iterator_finish`). `ObjectIter` heap-pins `uc_object_iterator_t` in a `Box` (because `uc_object_t` links active iterators into an intrusive list) and uses those public C functions directly.
- **Tiny `src/shim.c` instead of `bindgen::wrap_static_fns`:** Only a small set of `static inline` helpers (`ucv_is_u64`, `ucv_is_callable`, `_uc_fn_arg`, `_uc_fn_thisval`, `ucv_resource_create`, etc.) and a non-variadic `uc_shim_raise_exception(vm, type, msg)` wrapper are needed. Compiling `src/shim.c` via `cc` avoids `bindgen` static-fn wrapper quirks and eliminates variadic C ABI issues on OpenWrt ARM/MIPS/macOS-ARM64 targets.
- **Vendored static CMake build:** Uses a minimal wrapper `ucode-sys/vendor-cmake/CMakeLists.txt` to compile the 10 core `libucode` sources into a static archive (`libucode.a`, linked via `cargo:rustc-link-lib=static=ucode`) with `json-c` feature probes (`HAVE_PARSE_END`, `HAVE_ARRAY_EXT`, `HAVE_JSON_UINT64`), requiring no OpenWrt modules and no `-Wl,-rpath` propagation hacks on Linux or macOS. Resolution order is `UCODE_DIR` (checking `<UCODE_DIR>/include/json-c` and `<UCODE_DIR>/usr/include/json-c` before host `pkg-config`) -> `STAGING_DIR/usr` -> `vendored` feature -> system `pkg-config`.

## 2. Tagged String Pointers & Value Ownership

- Upstream `libucode` uses tagged pointers for small integers and short inline strings (`_ucv_string_get(uc_value_t **uv)` returns a pointer into `&uv` when `((uintptr_t)*uv & 3) == UC_STRING`). `Value<'vm>` stores `raw: *mut uc_value_t` and passes `&self.raw` to `_ucv_string_get`, so `Value::as_bytes(&self) -> Option<&[u8]>` borrows safely with zero allocation for both inline and heap strings.
- `Value<'vm>` always owns one reference count (`from_owned` adopts, `from_borrowed` calls `ucv_get`, `Drop` calls `ucv_put`), carries the owning VM pointer (`vm_ptr: *const uc_vm_t`) to reject cross-VM value mixing at runtime, and ties its lifetime to `&'vm Vm` or `&'ctx Context`. Because `Vm::eval`, `Vm::call_rooted`, `Vm::gc`, `Vm::ctx`, and `Context::call` all require `&mut self` — and inside callbacks both argument accessors (`Context::arg`, `Context::args`) and value constructors borrow `&self` while `Context::call(&mut self, func: &RootedValue, args: &[&RootedValue])` requires rooted handles — no unrooted `Value` (not even a cyclic child extracted from a callback argument) can survive across a `ucode` call or GC cycle. `VmInner`'s address is stored in the unused `uc_vm_t.reserved` slot so `Context::root` / `Context::unroot` work directly inside callbacks.
- `RootedValue` holds an `Rc<VmInner>` and stores a reference in a VM-registry-backed array (`vm->registry["__ucode_rs_roots__"]`) with a free-list slot allocator. This guarantees cyclic containers survive `ucv_gc(vm)` and `uc_vm_free` never runs while any `RootedValue` is still alive.

## 3. Native `__call__` Metamethods for Rust Closures

- Auditing `vm.c` revealed that `libucode` natively supports the `__call__` metamethod on `UC_RESOURCE` values (`ucv_is_callable` and `uc_vm_call_function` both dispatch `__call__` with the resource as `this`).
- Rust closures (`Fn` / `FnMut` / `Vm::scope` callbacks) are therefore implemented directly as `UC_RESOURCE` values of type `__ucode_rs_closure__` with a single `__call__` C trampoline—no `ucode` wrapper bytecode is needed.

## 4. `UserData` Method Dispatch & Resource Type Name Lifetimes

- Auditing `types.c` revealed that `ucv_resource_type_add` stores the `const char *name` pointer *without copying it*. `VmInner` interns all registered resource type names in a `Vec<CString>` that is dropped strictly *after* `uc_vm_free` runs.
- Because `libucode`'s `__call__` dispatch replaces `this` (`ctx`) with the callable resource, `UserData` methods are registered as genuine `UC_CFUNCTION`s on the resource prototype rather than `__call__` resources. The single generic trampoline `userdata_method_trampoline<T>` reads the invoked method name from `vm->callframes[top].cfunction->name` (via `uc_shim_fn_name`) and looks up the closure in a per-type `MethodTable<T>` stored as a VM-registry resource (automatically freed with the VM).
- Each `UserData` instance is stored in a `#[repr(C)] UserDataBox<T> { type_id: TypeId, data: RefCell<T> }`, verifying exact Rust `TypeId` and turning any re-entrant aliasing into a `ucode` runtime exception via `try_borrow` / `try_borrow_mut`. `VmInner` also tracks `(type_name -> TypeId)` so a second Rust type attempting to register an already-taken `UserData::type_name()` returns `Error::Conversion` rather than reusing another type's C destructor.

## 5. `Vm::scope` Soundness

- `Scope<'vm, 'env>` is invariant in `'env` (`PhantomData<fn(&'env ()) -> &'env ()>`).
- Each scoped closure is stored in a detachable `Rc<RefCell<Option<CallbackFn<'static>>>>` tracked by `Scope`. `Scope::drop` drains slots in reverse (LIFO) order and clears every slot to `None` before `'env` ends (aborting if `try_borrow_mut()` ever fails), so any callback stashed in `global` raises an expired-scope `ucode` exception instead of dangling.

## 6. Opt-In `send` Feature (`sync.rs`)

- Disabled by default so single-threaded builds pay zero locking/atomic overhead (`Rc<VmInner>`, no-op `VmLock`, unconstrained `MaybeSend`, no `parking_lot` dependency).
- When `feature = "send"` is enabled:
  - `VmRc<T>` switches from `Rc<T>` to `Arc<T>` (kept consistent with `uc_vm_t.reserved` via `vm_rc_as_ptr` / `vm_rc_clone_from_raw`).
  - `VmLock` wraps `parking_lot::ReentrantMutex<()>` so `Vm` operations (`eval`, `gc`, `call_rooted`, `set_global`, etc.), `Value` operations (including `Drop` / `Clone` refcount updates), and `RootedValue` root-table mutations serialize cleanly even when Thread B drops a `RootedValue` while Thread A executes `eval`, while still allowing Rust callbacks on Thread A to re-entrantly create/drop `RootedValue`s without deadlocking.
  - `MaybeSend` requires `Send` on `UserData`, closures, `UserDataMethods`, and `Scope` callbacks (`ScopeSlot` switches to `Arc<parking_lot::Mutex<Option<...>>>`).
  - `Vm` and `RootedValue` are `Send` + `!Sync` (via `PhantomData<Cell<()>>`); `Value<'vm>` and `Context<'vm>` remain `!Send` + `!Sync`.

## 7. Thread-Safe `BreakHandle` & `STATUS_BREAK` Unwind

- Auditing `vm.c` revealed two important details about `uc_vm_break_request`:
  1. `uc_vm_break_request(vm)` sets `vm->break_requested = true` and writes 1 byte to the non-blocking `vm->break_notifyfd[1]` pipe. To avoid blocking on VM execution *and* prevent a teardown race with `uc_vm_break_cleanup` / `uc_vm_free`, `BreakHandle` holds an `Arc<BreakState>` whose tiny `Mutex<Option<*mut uc_vm_t>>` is only locked briefly during `request_break()` and cleared to `None` at the very start of `VmInner::drop`. (Note: upstream `libucode` declares `vm->break_requested` as a plain `bool` rather than `_Atomic bool`, which is naturally atomic at the hardware level on x86-64/ARM64.)
  2. `STATUS_BREAK` in `uc_vm_execute` is designed for debugger pause/resume (`uc_vm_resume`) and leaves the interrupted callframes, open upvalues, and stack slots intact. Returning `Error::Break` without unwinding would cause subsequent `Vm::eval` calls to return into the interrupted frame. `uc_shim_reset_after_break` in `ucode-sys/src/shim.c` closes open upvalues, releases all interrupted callframes and stack entries, clears `break_requested`, and drains `break_notifyfd[0]` so subsequent `eval()` calls start from a clean VM state with zero leaks.
