#![allow(non_upper_case_globals)]
#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(dead_code)]
#![allow(clippy::all)]

include!(concat!(env!("OUT_DIR"), "/bindings.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::mem::MaybeUninit;
    use std::ptr;

    #[test]
    fn smoke_test_vm_init_compile_execute() {
        unsafe {
            let mut vm_box = Box::new(MaybeUninit::<uc_vm_t>::zeroed());
            let vm = vm_box.as_mut_ptr();
            uc_vm_init(vm, ptr::null_mut());

            let code = b"1 + 2 * 3";
            let buf = libc::malloc(code.len()) as *mut libc::c_char;
            assert!(!buf.is_null());
            ptr::copy_nonoverlapping(code.as_ptr() as *const libc::c_char, buf, code.len());

            let name = CString::new("[test]").unwrap();
            let src = uc_source_new_buffer(name.as_ptr(), buf, code.len());
            assert!(!src.is_null());

            let mut cfg = uc_default_parse_config;
            cfg.raw_mode = true;

            let mut err: *mut libc::c_char = ptr::null_mut();
            let prog = uc_compile(&mut cfg, src, &mut err);
            uc_shim_source_put(src);
            if !err.is_null() {
                let msg = CStr::from_ptr(err).to_string_lossy().into_owned();
                libc::free(err as *mut libc::c_void);
                panic!("compile failed: {msg}");
            }
            assert!(!prog.is_null());

            let mut retval: *mut uc_value_t = ptr::null_mut();
            let status = uc_vm_execute(vm, prog, &mut retval);
            assert_eq!(status, STATUS_OK);
            assert_eq!(ucv_type(retval), UC_INTEGER);
            assert_eq!(ucv_int64_get(retval), 7);

            ucv_put(retval);
            uc_shim_program_put(prog);
            uc_vm_free(vm);
        }
    }
}
