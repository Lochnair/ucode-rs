#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <ucode/types.h>
#include <ucode/vm.h>
#include <ucode/compiler.h>
#include <ucode/source.h>
#include <ucode/program.h>
#include <ucode/lib.h>

typedef struct uc_shim_object_iter {
#ifdef UCODE_HAS_OBJECT_ITER
    uc_object_iterator_t iter;
#else
    struct lh_entry *cur;
    struct lh_entry *next;
#endif
} uc_shim_object_iter_t;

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

void uc_shim_source_put(uc_source_t *src) {
    uc_source_put(src);
}

void uc_shim_program_put(uc_program_t *prog) {
    uc_program_put(prog);
}

void *uc_shim_vm_get_reserved(const uc_vm_t *vm) {
    if (!vm)
        return NULL;
    void *ptr = NULL;
#ifdef UCODE_HAS_RESERVED
    memcpy(&ptr, &vm->reserved, sizeof(ptr));
#else
    _Static_assert(sizeof(vm->_reserved) >= sizeof(void *), "uc_vm_t._reserved too small");
    memcpy(&ptr, &vm->_reserved, sizeof(ptr));
#endif
    return ptr;
}

void uc_shim_vm_set_reserved(uc_vm_t *vm, void *ptr) {
    if (!vm)
        return;
#ifdef UCODE_HAS_RESERVED
    memcpy(&vm->reserved, &ptr, sizeof(ptr));
#else
    _Static_assert(sizeof(vm->_reserved) >= sizeof(void *), "uc_vm_t._reserved too small");
    memcpy(&vm->_reserved, &ptr, sizeof(ptr));
#endif
}

uint16_t uc_shim_gc_default_interval(void) {
#ifdef UC_GC_DEFAULT_INTERVAL
    return (uint16_t)UC_GC_DEFAULT_INTERVAL;
#elif defined(GC_DEFAULT_INTERVAL)
    return (uint16_t)GC_DEFAULT_INTERVAL;
#else
    return 1000;
#endif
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

uc_value_t *uc_shim_object_new_size(uc_vm_t *vm, size_t size) {
#ifdef UCODE_HAS_OBJECT_ITER
    return ucv_object_new_size(vm, size);
#else
    (void)size;
    return ucv_object_new(vm);
#endif
}

uc_value_t *uc_shim_object_lookup(uc_value_t *obj, uc_value_t *key, bool *exists) {
#ifdef UCODE_HAS_OBJECT_ITER
    return ucv_object_lookup(obj, key, exists);
#else
    char *kstr = (ucv_type(key) == UC_STRING) ? ucv_string_get(key) : NULL;
    if (kstr)
        return ucv_object_get(obj, kstr, exists);

    char *conv = ucv_to_string(NULL, key);
    if (!conv) {
        if (exists)
            *exists = false;
        return NULL;
    }
    uc_value_t *res = ucv_object_get(obj, conv, exists);
    free(conv);
    return res;
#endif
}

/* Takes ownership of both `key` and `val` on success only. */
bool uc_shim_object_set(uc_value_t *obj, uc_value_t *key, uc_value_t *val) {
#ifdef UCODE_HAS_OBJECT_ITER
    return ucv_object_set(obj, key, val);
#else
    char *kstr = (ucv_type(key) == UC_STRING) ? ucv_string_get(key) : NULL;
    bool ok;
    if (kstr) {
        ok = ucv_object_add(obj, kstr, val);
    } else {
        char *conv = ucv_to_string(NULL, key);
        if (!conv)
            return false;
        ok = ucv_object_add(obj, conv, val);
        free(conv);
    }
    if (ok)
        ucv_put(key);
    return ok;
#endif
}

bool uc_shim_object_unset(uc_value_t *obj, uc_value_t *key) {
#ifdef UCODE_HAS_OBJECT_ITER
    return ucv_object_unset(obj, key);
#else
    char *kstr = (ucv_type(key) == UC_STRING) ? ucv_string_get(key) : NULL;
    if (kstr)
        return ucv_object_delete(obj, kstr);

    char *conv = ucv_to_string(NULL, key);
    if (!conv)
        return false;
    bool ok = ucv_object_delete(obj, conv);
    free(conv);
    return ok;
#endif
}

uc_shim_object_iter_t *uc_shim_object_iter_new(uc_value_t *obj) {
    if (ucv_type(obj) != UC_OBJECT)
        return NULL;

    uc_shim_object_iter_t *it = calloc(1, sizeof(*it));
    if (!it)
        return NULL;

#ifdef UCODE_HAS_OBJECT_ITER
    if (!uc_object_iterator_init(&it->iter, obj)) {
        free(it);
        return NULL;
    }
#else
    uc_object_t *uobj = (uc_object_t *)obj;
    it->cur = uobj->table ? uobj->table->head : NULL;
    it->next = it->cur ? it->cur->next : NULL;
#endif
    return it;
}

/* Returns OWNED references in *out_key and *out_val on true. */
bool uc_shim_object_iter_next(uc_shim_object_iter_t *it, uc_value_t **out_key, uc_value_t **out_val) {
    if (!it)
        return false;

#ifdef UCODE_HAS_OBJECT_ITER
    uc_value_t *k = NULL;
    uc_value_t *v = NULL;
    if (!uc_object_iterator_next(&it->iter, &k, &v))
        return false;
    *out_key = ucv_get(k);
    *out_val = ucv_get(v);
    return true;
#else
    if (!it->cur)
        return false;
    struct lh_entry *e = it->cur;
    it->cur = it->next;
    it->next = it->cur ? it->cur->next : NULL;
    const char *kstr = (const char *)lh_entry_k(e);
    uc_value_t *v = (uc_value_t *)lh_entry_v(e);
    *out_key = ucv_string_new(kstr ? kstr : "");
    *out_val = ucv_get(v);
    return true;
#endif
}

void uc_shim_object_iter_free(uc_shim_object_iter_t *it) {
    if (!it)
        return;
#ifdef UCODE_HAS_OBJECT_ITER
    uc_object_iterator_finish(&it->iter);
#endif
    free(it);
}
