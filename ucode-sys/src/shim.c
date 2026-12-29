#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <unistd.h>
#include <ucode/types.h>
#include <ucode/vm.h>
#include <ucode/compiler.h>
#include <ucode/source.h>
#include <ucode/program.h>
#include <ucode/lib.h>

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

void uc_shim_reset_frames_to_depth(uc_vm_t *vm, size_t target_frames, size_t target_stack) {
    if (!vm)
        return;

    /* Close any open upvalues referencing stack slots >= target_stack. */
    uc_upvalref_t **pp = &vm->open_upvals;
    while (*pp) {
        uc_upvalref_t *ref = *pp;
        if (ref->slot >= target_stack) {
            *pp = ref->next;
            if (!ref->closed && ref->slot < vm->stack.count) {
                ref->value = ucv_get(vm->stack.entries[ref->slot]);
                ref->closed = true;
            }
            ucv_put(&ref->header);
        } else {
            pp = &ref->next;
        }
    }

    /* Release interrupted callframes above target_frames. */
    while (vm->callframes.count > target_frames) {
        vm->callframes.count--;
        uc_callframe_t *frame = &vm->callframes.entries[vm->callframes.count];
        if (frame->closure)
            ucv_put(&frame->closure->header);
        if (frame->cfunction)
            ucv_put(&frame->cfunction->header);
        ucv_put(frame->ctx);
        memset(frame, 0, sizeof(*frame));
    }

    /* Release stack entries above target_stack. */
    while (vm->stack.count > target_stack) {
        vm->stack.count--;
        ucv_put(vm->stack.entries[vm->stack.count]);
        vm->stack.entries[vm->stack.count] = NULL;
    }

    /* Clear break flag and drain non-blocking break notify pipe when supported. */
#ifdef UCODE_HAS_BREAK
    vm->break_requested = false;
    if (vm->break_notifyfd[0] >= 0) {
        char drain[64];
        while (read(vm->break_notifyfd[0], drain, sizeof(drain)) > 0) {}
    }
#endif
}

void uc_shim_reset_after_break(uc_vm_t *vm) {
    uc_shim_reset_frames_to_depth(vm, 0, 0);
}

bool uc_shim_has_break(void) {
#ifdef UCODE_HAS_BREAK
    return true;
#else
    return false;
#endif
}

void uc_shim_break_request(uc_vm_t *vm) {
#ifdef UCODE_HAS_BREAK
    if (vm)
        uc_vm_break_request(vm);
#else
    (void)vm;
#endif
}

void uc_shim_set_break_requested(uc_vm_t *vm, bool val) {
#ifdef UCODE_HAS_BREAK
    if (vm)
        vm->break_requested = val;
#else
    (void)vm;
    (void)val;
#endif
}

bool uc_shim_status_is_break(uc_vm_status_t status) {
#ifdef UCODE_HAS_BREAK
    return status == STATUS_BREAK;
#else
    (void)status;
    return false;
#endif
}
