#include <ucode/types.h>
#include <ucode/vm.h>
#include <ucode/compiler.h>
#include <ucode/source.h>
#include <ucode/program.h>
#include <ucode/lib.h>

typedef struct uc_shim_object_iter uc_shim_object_iter_t;

/* Thin non-inline C shims compiled in src/shim.c */
bool uc_shim_is_u64(uc_value_t *uv);
bool uc_shim_is_callable(uc_value_t *uv);
bool uc_shim_is_constant(uc_value_t *uv);
bool uc_shim_set_constant(uc_value_t *uv, bool constant);
bool uc_shim_is_scalar(uc_value_t *uv);
uc_value_t *uc_shim_fn_this_res(uc_vm_t *vm);
void *uc_shim_fn_thisval(uc_vm_t *vm, const char *expected_type);
uc_value_t *uc_shim_fn_arg(uc_vm_t *vm, size_t nargs, size_t n);
const char *uc_shim_fn_name(uc_vm_t *vm);
uc_value_t *uc_shim_resource_create(uc_vm_t *vm, const char *type, void *value);
uc_resource_type_t *uc_shim_resource_type(uc_value_t *uv);
void uc_shim_raise_exception(uc_vm_t *vm, uc_exception_type_t type, const char *msg);
void uc_shim_search_path_add(uc_search_path_t *search_path, const char *path);
void uc_shim_search_path_free(uc_search_path_t *search_path);
void uc_shim_source_put(uc_source_t *src);
void uc_shim_program_put(uc_program_t *prog);
void *uc_shim_vm_get_reserved(const uc_vm_t *vm);
void uc_shim_vm_set_reserved(uc_vm_t *vm, void *ptr);
uint16_t uc_shim_gc_default_interval(void);
void uc_shim_reset_after_break(uc_vm_t *vm);
void uc_shim_reset_frames_to_depth(uc_vm_t *vm, size_t target_frames, size_t target_stack);
bool uc_shim_has_break(void);
void uc_shim_break_request(uc_vm_t *vm);
void uc_shim_set_break_requested(uc_vm_t *vm, bool val);
bool uc_shim_status_is_break(uc_vm_status_t status);
uc_value_t *uc_shim_object_new_size(uc_vm_t *vm, size_t size);
uc_value_t *uc_shim_object_lookup(uc_value_t *obj, uc_value_t *key, bool *exists);
bool uc_shim_object_set(uc_value_t *obj, uc_value_t *key, uc_value_t *val);
bool uc_shim_object_unset(uc_value_t *obj, uc_value_t *key);
uc_shim_object_iter_t *uc_shim_object_iter_new(uc_value_t *obj);
bool uc_shim_object_iter_next(uc_shim_object_iter_t *iter, uc_value_t **out_key, uc_value_t **out_val);
void uc_shim_object_iter_free(uc_shim_object_iter_t *iter);
