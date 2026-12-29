//! Safe, idiomatic Rust wrapper for OpenWrt's `libucode`.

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
