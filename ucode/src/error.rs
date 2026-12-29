use std::ffi::CStr;
use std::fmt;
use std::ptr;

use ucode_sys as sys;

/// The category of a `ucode` runtime exception.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExceptionType {
    Syntax,
    Runtime,
    Type,
    Reference,
    User,
    Exit,
    Unknown(u32),
}

impl ExceptionType {
    pub(crate) fn from_raw(raw: sys::uc_exception_type_t) -> Self {
        match raw {
            sys::EXCEPTION_SYNTAX => Self::Syntax,
            sys::EXCEPTION_RUNTIME => Self::Runtime,
            sys::EXCEPTION_TYPE => Self::Type,
            sys::EXCEPTION_REFERENCE => Self::Reference,
            sys::EXCEPTION_USER => Self::User,
            sys::EXCEPTION_EXIT => Self::Exit,
            other => Self::Unknown(other as u32),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Syntax => "Syntax error",
            Self::Runtime => "Runtime error",
            Self::Type => "Type error",
            Self::Reference => "Reference error",
            Self::User => "Error",
            Self::Exit => "Exit",
            Self::Unknown(_) => "Error",
        }
    }
}

impl fmt::Display for ExceptionType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single frame in a `ucode` exception stacktrace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrame {
    pub filename: Option<String>,
    pub function: Option<String>,
    pub line: Option<usize>,
    pub byte: Option<usize>,
    pub context: Option<String>,
    pub tco: Option<usize>,
}

/// A structured `ucode` runtime exception with message and parsed stacktrace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub kind: ExceptionType,
    pub message: String,
    pub stacktrace: Vec<StackFrame>,
}

impl Exception {
    /// Extract the current exception state from a `uc_vm_t`.
    ///
    /// # Safety
    /// `vm` must be a valid, initialized `uc_vm_t` pointer.
    pub(crate) unsafe fn from_vm(vm: *mut sys::uc_vm_t) -> Self {
        let ex = &(*vm).exception;
        let kind = ExceptionType::from_raw(ex.type_);
        let message = if ex.message.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ex.message).to_string_lossy().into_owned()
        };

        let mut stacktrace = Vec::new();
        let st = ex.stacktrace;
        if !st.is_null() && sys::ucv_type(st) == sys::UC_ARRAY {
            let len = sys::ucv_array_length(st);
            stacktrace.reserve(len);
            for i in 0..len {
                let entry = sys::ucv_array_get(st, i);
                if entry.is_null() || sys::ucv_type(entry) != sys::UC_OBJECT {
                    continue;
                }
                stacktrace.push(StackFrame {
                    filename: get_obj_string(entry, c"filename"),
                    function: get_obj_string(entry, c"function"),
                    line: get_obj_usize(entry, c"line"),
                    byte: get_obj_usize(entry, c"byte"),
                    context: get_obj_string(entry, c"context"),
                    tco: get_obj_usize(entry, c"tco"),
                });
            }
        }

        Self {
            kind,
            message,
            stacktrace,
        }
    }

    /// Returns the formatted source context snippet from frame 0, if present.
    pub fn context(&self) -> Option<&str> {
        self.stacktrace.first().and_then(|f| f.context.as_deref())
    }
}

unsafe fn get_obj_string(obj: *mut sys::uc_value_t, key: &CStr) -> Option<String> {
    let mut val = sys::ucv_object_get(obj, key.as_ptr(), ptr::null_mut());
    if val.is_null() || sys::ucv_type(val) != sys::UC_STRING {
        return None;
    }
    let ptr = sys::_ucv_string_get(&mut val);
    if ptr.is_null() {
        return None;
    }
    let len = sys::ucv_string_length(val);
    let bytes = std::slice::from_raw_parts(ptr as *const u8, len);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

unsafe fn get_obj_usize(obj: *mut sys::uc_value_t, key: &CStr) -> Option<usize> {
    let val = sys::ucv_object_get(obj, key.as_ptr(), ptr::null_mut());
    if val.is_null() || sys::ucv_type(val) != sys::UC_INTEGER {
        return None;
    }
    let n = sys::ucv_int64_get(val);
    usize::try_from(n).ok()
}

impl fmt::Display for Exception {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.kind == ExceptionType::User {
            write!(f, "{}", self.message)?;
        } else {
            write!(f, "{}: {}", self.kind, self.message)?;
        }

        if let Some(ctx) = self.context() {
            write!(f, "\n{ctx}")?;
        } else if !self.stacktrace.is_empty() {
            for frame in &self.stacktrace {
                write!(f, "\n  at ")?;
                if let Some(func) = &frame.function {
                    write!(f, "{func} ")?;
                }
                if let Some(file) = &frame.filename {
                    write!(f, "({file}")?;
                    if let Some(line) = frame.line {
                        write!(f, ":{line}")?;
                        if let Some(byte) = frame.byte {
                            write!(f, ":{byte}")?;
                        }
                    }
                    write!(f, ")")?;
                }
            }
        }
        Ok(())
    }
}

/// Unified error type returned by `ucode` operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Failed to compile `ucode` source code.
    #[error("compile error: {0}")]
    Compile(String),

    /// Uncaught runtime exception thrown by `ucode` or a Rust callback.
    #[error("{0}")]
    Exception(Exception),

    /// Script terminated via `exit(code)`.
    #[error("script exited with code {0}")]
    Exit(i32),

    /// Execution was interrupted via `uc_vm_break_request`.
    #[error("execution interrupted")]
    Break,

    /// Invalid source input (e.g. NUL byte in chunk name or allocation failure).
    #[error("invalid source: {0}")]
    InvalidSource(String),

    /// Type or value conversion error.
    #[error("conversion error: {0}")]
    Conversion(String),

    /// Serialization or deserialization error.
    #[error("serde error: {0}")]
    Serde(String),

    /// Maximum recursion depth exceeded (e.g. cyclic object/array during deserialization).
    #[error("recursion limit exceeded (possible cyclic reference)")]
    RecursionLimit,

    /// Attempted to call a non-callable value.
    #[error("value of type `{0}` is not callable")]
    NotCallable(String),
}

impl Error {
    /// Construct a custom runtime error (convenient for returning from Rust callbacks).
    pub fn runtime(msg: impl Into<String>) -> Self {
        Self::Exception(Exception {
            kind: ExceptionType::Runtime,
            message: msg.into(),
            stacktrace: Vec::new(),
        })
    }

    /// Construct a type error (convenient for returning from Rust callbacks).
    pub fn type_error(msg: impl Into<String>) -> Self {
        Self::Exception(Exception {
            kind: ExceptionType::Type,
            message: msg.into(),
            stacktrace: Vec::new(),
        })
    }

    pub(crate) fn exception_type_raw(&self) -> sys::uc_exception_type_t {
        match self {
            Self::Exception(ex) => match ex.kind {
                ExceptionType::Syntax => sys::EXCEPTION_SYNTAX,
                ExceptionType::Runtime => sys::EXCEPTION_RUNTIME,
                ExceptionType::Type => sys::EXCEPTION_TYPE,
                ExceptionType::Reference => sys::EXCEPTION_REFERENCE,
                ExceptionType::User => sys::EXCEPTION_USER,
                ExceptionType::Exit => sys::EXCEPTION_EXIT,
                ExceptionType::Unknown(_) => sys::EXCEPTION_RUNTIME,
            },
            Self::Exit(_) => sys::EXCEPTION_EXIT,
            Self::NotCallable(_) => sys::EXCEPTION_TYPE,
            _ => sys::EXCEPTION_RUNTIME,
        }
    }
}

impl serde::ser::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::Serde(msg.to_string())
    }
}

impl serde::de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self::Serde(msg.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
