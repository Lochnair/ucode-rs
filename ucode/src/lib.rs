//! Safe, idiomatic Rust wrapper for OpenWrt's `libucode`.
//!
//! # Compile-Time Soundness Guarantees
//!
//! Unrooted [`Value`] handles cannot survive across [`Vm::eval`] or [`Vm::gc`]:
//!
//! ```compile_fail
//! use ucode::Vm;
//! let mut vm = Vm::new();
//! let v = vm.get_global("global").unwrap();
//! vm.gc();
//! let _ = v.kind();
//! ```
//!
//! ```compile_fail
//! use ucode::Vm;
//! let mut vm = Vm::new();
//! let v = vm.eval("({ a: 1 })").unwrap();
//! let _ = vm.eval("1 + 1");
//! let _ = v.object_get("a");
//! ```
//!
//! Unrooted [`Value`] handles extracted from [`Context::arg`] cannot survive across
//! [`Context::call`]:
//!
//! ```compile_fail
//! use ucode::Vm;
//! let vm = Vm::new();
//! let _f = vm.create_function(|ctx| {
//!     let parent = ctx.arg(0).unwrap();
//!     let child = parent.object_get("child").unwrap();
//!     let cb = ctx.root(&ctx.arg(1).unwrap());
//!     ctx.call(&cb, &[])?;
//!     let _ = child.kind();
//!     Ok(ctx.null())
//! });
//! ```
//!
//! [`Scope`] is invariant in `'env`, preventing local variables declared inside the scope
//! closure from being smuggled into a scoped callback:
//!
//! ```compile_fail
//! use ucode::Vm;
//! let mut vm = Vm::new();
//! vm.scope(|scope| {
//!     let local = String::from("cannot escape");
//!     let f = scope.create_function(|ctx| Ok(ctx.string(&local)));
//!     scope.set_global("f", f);
//! });
//! ```
//!
//! [`Value`] and [`Context`] are always `!Send` (even with the `send` feature enabled):
//!
//! ```compile_fail
//! use ucode::Value;
//! fn assert_send<T: Send>() {}
//! assert_send::<Value<'static>>();
//! ```
//!
//! ```compile_fail
//! use ucode::Context;
//! fn assert_send<T: Send>() {}
//! assert_send::<Context<'static>>();
//! ```
#![cfg_attr(
    not(feature = "send"),
    doc = r#"
Without the `send` feature, [`Vm`] is `!Send`:

```compile_fail
use ucode::Vm;
fn assert_send<T: Send>() {}
assert_send::<Vm>();
```
"#
)]

pub mod callback;
pub mod error;
pub mod serde_impl;
pub mod sync;
pub mod userdata;
pub mod value;
pub mod vm;

pub use callback::Scope;
pub use error::{Error, Exception, ExceptionType, Result, StackFrame};
pub use serde_impl::{from_value, from_value_with_max_depth, to_value, DEFAULT_MAX_DEPTH};
pub use sync::MaybeSend;
pub use userdata::{UserData, UserDataMethods};
pub use value::{ObjectIter, RootedValue, Value, ValueType};
pub use vm::{BreakHandle, Context, Vm, VmConfig};
