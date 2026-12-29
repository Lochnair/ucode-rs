#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <ucode/ucode.h>

bool uc_shim_is_u64(uc_value_t *uv) {
    return ucv_is_u64(uv);
}

bool uc_shim_is_callable(uc_value_t *uv) {
    return ucv_is_callable(uv);
}

bool uc_shim_is_constant(uc_value_t *uv) {
    return ucv_is_constant(uv);
}

bool uc_shim_set_constant(uc_value_t *uv, bool constant) {
    return ucv_set_constant(uv, constant);
}

bool uc_shim_is_scalar(uc_value_t *uv) {
    return ucv_is_scalar(uv);
}

uc_value_t *uc_shim_fn_this_res(uc_vm_t *vm) {
    return _uc_fn_this_res(vm);
}

void *uc_shim_fn_thisval(uc_vm_t *vm, const char *expected_type) {
    return _uc_fn_thisval(vm, expected_type);
}

uc_value_t *uc_shim_fn_arg(uc_vm_t *vm, size_t nargs, size_t n) {
    return _uc_fn_arg(vm, nargs, n);
}

const char *uc_shim_fn_name(uc_vm_t *vm) {
    if (!vm || vm->callframes.count == 0)
        return NULL;

    uc_cfunction_t *cfn = vm->callframes.entries[vm->callframes.count - 1].cfunction;
    return cfn ? cfn->name : NULL;
}

uc_value_t *uc_shim_resource_create(uc_vm_t *vm, const char *type, void *value) {
    return ucv_resource_create(vm, type, value);
}

uc_resource_type_t *uc_shim_resource_type(uc_value_t *uv) {
    return ucv_resource_type(uv);
}

void uc_shim_raise_exception(uc_vm_t *vm, uc_exception_type_t type, const char *msg) {
    uc_vm_raise_exception(vm, type, "%s", msg ? msg : "");
}

void uc_shim_search_path_add(uc_search_path_t *search_path, const char *path) {
    uc_search_path_add(search_path, (char *)path);
}

void uc_shim_search_path_free(uc_search_path_t *search_path) {
    uc_search_path_free(search_path);
}
