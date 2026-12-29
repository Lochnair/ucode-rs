use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_bytes::ByteBuf;
use ucode::{Error, ExceptionType, UserData, UserDataMethods, Value, Vm, DEFAULT_MAX_DEPTH};

// ============================================================================
// 1. BreakHandle interrupting call_rooted & nested Context::call
// ============================================================================

#[test]
fn test_break_handle_interrupts_call_rooted_and_recovers() {
    let mut vm = Vm::new();
    let bh = vm.break_handle();

    let spin_fn = vm
        .eval_rooted(
            r#"
            (function() {
                let x = 1;
                let f = () => x;
                while (true) { f(); }
            })
            "#,
        )
        .unwrap();

    let bh_wd = bh.clone();
    let wd = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(15));
        bh_wd.request_break();
    });

    let err = vm.call_rooted(&spin_fn, &[]).unwrap_err();
    wd.join().unwrap();
    assert_eq!(err, Error::Break);

    // Follow-up eval and call_rooted must work cleanly with no leaked frames.
    assert_eq!(vm.eval_into::<i64>("10 + 32").unwrap(), 42);
    let ok_fn = vm.eval_rooted("(function(a, b) { return a + b; })").unwrap();
    let a = vm.root(&vm.i64(20));
    let b = vm.root(&vm.i64(22));
    assert_eq!(vm.call_rooted(&ok_fn, &[&a, &b]).unwrap().as_i64(), Some(42));
}

#[test]
fn test_break_handle_interrupts_nested_ctx_call_and_recovers() {
    let mut vm = Vm::new();
    let bh = vm.break_handle();

    let call_through = vm.create_function(|ctx| {
        let cb = ctx
            .arg(0)
            .map(|v| ctx.root(&v))
            .ok_or_else(|| Error::type_error("missing cb"))?;
        ctx.call(&cb, &[])
    });
    vm.set_global("call_through", call_through);

    let bh_wd = bh.clone();
    let wd = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(15));
        bh_wd.request_break();
    });

    let err = vm
        .eval("call_through(function() { while (true) {} })")
        .unwrap_err();
    wd.join().unwrap();
    assert_eq!(err, Error::Break);

    // Subsequent eval succeeds cleanly.
    assert_eq!(vm.eval_into::<i64>("6 * 7").unwrap(), 42);
}

// ============================================================================
// 2. Hostile ucode scripts against UserData & callbacks
// ============================================================================

struct Alpha {
    v: i64,
    drops: Arc<AtomicUsize>,
}

impl Drop for Alpha {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl UserData for Alpha {
    fn type_name() -> &'static str {
        "adv.Alpha"
    }

    fn methods(methods: &mut UserDataMethods<Self>) {
        methods.add_method_mut("add", |ctx, this| {
            let d = ctx.arg(0).and_then(|v| v.as_i64()).unwrap_or(1);
            this.v += d;
            Ok(ctx.i64(this.v))
        });
        methods.add_method("boom", |_ctx, _this| {
            panic!("deep userdata panic");
        });
    }
}

struct Beta {
    _s: String,
}

impl UserData for Beta {
    fn type_name() -> &'static str {
        "adv.Beta"
    }
}

#[test]
fn test_forged_this_and_prototype_tampering() {
    let drops = Arc::new(AtomicUsize::new(0));
    {
        let mut vm = Vm::new();
        let a = vm
            .create_userdata(Alpha {
                v: 10,
                drops: Arc::clone(&drops),
            })
            .unwrap();
        let b = vm.create_userdata(Beta { _s: "beta".into() }).unwrap();
        let cl = vm.create_function(|ctx| Ok(ctx.i64(99)));
        vm.set_global("a", a);
        vm.set_global("b", b);
        vm.set_global("cl", cl);

        // Detach method and call with forged `this`: {}, Beta, null, rust_closure.
        // Note: ucode's call() signature is call(fn, this, scope, args...).
        for script in [
            "let m = a.add; call(m, {})",
            "let m = a.add; call(m, b)",
            "let m = a.add; call(m, null)",
            "let m = a.add; call(m, cl)",
            "let m = a.add; m()",
        ] {
            let err = vm.eval(script).unwrap_err();
            match err {
                Error::Exception(ex) => assert_eq!(ex.kind, ExceptionType::Type, "script: {script}"),
                other => panic!("expected Type error for `{script}`, got {other:?}"),
            }
        }

        // Prototype tampering must not corrupt or delete frozen prototypes.
        let _ = vm.eval("let p = proto(a); p.evil = 123; delete p.add;");
        assert_eq!(vm.eval_into::<i64>("a.add(5)").unwrap(), 15);

        let _ = vm.eval("let p = proto(cl); delete p.__call__; p.__call__ = 123;");
        assert_eq!(vm.eval_into::<i64>("cl()").unwrap(), 99);
    }
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn test_deep_interleaved_recursion_panic_exit_and_many_args() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut vm = Vm::new();

    let a = vm
        .create_userdata(Alpha {
            v: 0,
            drops: Arc::clone(&drops),
        })
        .unwrap();
    vm.set_global("a", a);

    let invoke = vm.create_function(|ctx| {
        let cb = ctx
            .arg(0)
            .map(|v| ctx.root(&v))
            .ok_or_else(|| Error::type_error("missing cb"))?;
        ctx.call(&cb, &[])
    });
    vm.set_global("invoke", invoke);

    // ucode -> Rust callback -> ctx.call -> ucode -> UserData::boom -> panic!() (uncaught)
    let err = vm.eval("invoke(() => a.boom())").unwrap_err();
    match err {
        Error::Exception(ex) => assert!(ex.message.contains("deep userdata panic")),
        other => panic!("expected Exception, got {other:?}"),
    }

    // Same chain, caught in ucode try/catch
    let msg: String = vm
        .eval_into("try { invoke(() => a.boom()); } catch (e) { return e.message; }")
        .unwrap();
    assert!(msg.contains("deep userdata panic"));

    // ucode -> Rust callback -> ctx.call -> exit(7)
    let err = vm.eval("invoke(() => exit(7))").unwrap_err();
    assert_eq!(err, Error::Exit(7));

    // Rust callback directly returning Err(Error::Exit(9))
    let rust_exit = vm.create_function(|_ctx| Err(Error::Exit(9)));
    vm.set_global("rust_exit", rust_exit);
    let err = vm.eval("rust_exit()").unwrap_err();
    assert_eq!(err, Error::Exit(9));

    // 0 args, 300 args, null args, cyclic container args
    let count_args = vm.create_function(|ctx| Ok(ctx.i64(ctx.arg_count() as i64)));
    vm.set_global("count_args", count_args);

    assert_eq!(vm.eval_into::<i64>("count_args()").unwrap(), 0);
    assert_eq!(
        vm.eval_into::<i64>("let c = {}; c.self = c; count_args(null, c, null)").unwrap(),
        3
    );
    let many_args: String = (0..300)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    assert_eq!(
        vm.eval_into::<i64>(&format!("count_args({many_args})")).unwrap(),
        300
    );

    drop(vm);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn test_panic_inside_vm_scope_still_expires_stashed_callbacks() {
    let mut vm = Vm::new();
    let local_data = String::from("stack-owned-secret");

    let panic_res = catch_unwind(AssertUnwindSafe(|| {
        vm.scope(|scope| {
            let cb = scope.create_function(|ctx| Ok(ctx.string(&local_data)));
            scope.set_global("escaped_after_panic", cb);
            panic!("abort scope mid-flight");
        });
    }));
    assert!(panic_res.is_err());

    drop(local_data);

    // The stashed callback MUST raise an expired-scope exception, never UAF!
    let err = vm.eval("escaped_after_panic()").unwrap_err();
    match err {
        Error::Exception(ex) => {
            assert_eq!(ex.kind, ExceptionType::Runtime);
            assert!(
                ex.message.contains("expired"),
                "expected expired-scope error, got: {}",
                ex.message
            );
        }
        other => panic!("expected Error::Exception, got {other:?}"),
    }
}

// ============================================================================
// 3. GC, Refcount, and Container Mutation Hazards
// ============================================================================

#[test]
fn test_object_iter_mutation_and_early_drop() {
    let vm = Vm::new();
    let obj = vm.object();
    obj.object_set("k0", vm.i64(0));
    obj.object_set("k1", vm.i64(1));
    obj.object_set("k2", vm.i64(2));
    obj.object_set("k3", vm.i64(3));

    let alias = obj.clone();
    {
        let mut iter = obj.object_iter().unwrap();
        let (k0, _) = iter.next().unwrap();
        assert_eq!(k0.as_str(), Some("k0"));

        // Delete current key ("k0") and next key ("k1") while iterator is active.
        assert!(alias.object_delete("k0"));
        assert!(alias.object_delete("k1"));

        // Insert 100 new keys to force hash-table resize / entries realloc.
        for i in 0..100 {
            assert!(alias.object_set(&format!("new_{i}"), vm.i64(i)));
        }

        // Next yielded key should be "k2" (since "k1" was skipped cleanly).
        let (next_k, next_v) = iter.next().unwrap();
        assert_eq!(next_k.as_str(), Some("k2"));
        assert_eq!(next_v.as_i64(), Some(2));

        // Drop `iter` mid-iteration (tests uc_object_iterator_finish detaching cleanly).
    }

    assert_eq!(obj.object_len(), Some(102));
}

#[test]
fn test_constant_containers_and_sparse_arrays_no_leak() {
    let mut vm = Vm::new();

    // Obtain a frozen constant object (a UserData prototype).
    let b = vm.create_userdata(Beta { _s: "b".into() }).unwrap();
    vm.set_global("b", b);
    let frozen_rooted = vm.eval_rooted("proto(b)").unwrap();
    {
        let frozen_obj = frozen_rooted.as_value(&vm);
        assert!(!frozen_obj.object_set("injected", vm.string("should-not-leak")));
        assert!(!frozen_obj.object_delete("nonexistent"));
    }
    drop(frozen_rooted);

    // Sparse array index + null elements + GC.
    {
        let arr = vm.array();
        assert!(arr.array_set(512, vm.i64(999)));
        assert!(arr.array_push(vm.null()));
        assert_eq!(arr.array_len(), Some(514));
        assert!(arr.array_get(100).unwrap().is_null());
        assert_eq!(arr.array_get(512).unwrap().as_i64(), Some(999));
        assert!(arr.array_get(513).unwrap().is_null());

        let obj = vm.object();
        assert!(obj.object_set("n", vm.null()));
        assert!(obj.object_get("n").unwrap().is_null());
    }
    vm.gc();
}

struct FormatStringUserData;

impl UserData for FormatStringUserData {
    fn type_name() -> &'static str {
        "%n%s%p%x"
    }

    fn methods(methods: &mut UserDataMethods<Self>) {
        methods.add_method("fail", |_ctx, _this| Err(Error::runtime("%n%s%p%x")));
    }
}

#[test]
fn test_format_string_injection_safety() {
    let mut vm = Vm::new();
    let payload = "%n%s%p%x";

    // Chunk name
    let err = vm.eval_named(payload, "let x = (;").unwrap_err();
    assert!(matches!(err, Error::Compile(_)));

    // Rust Error message
    let f_err = vm.create_function(|_ctx| Err(Error::runtime("%n%s%p%x")));
    vm.set_global("f_err", f_err);
    let err = vm.eval("f_err()").unwrap_err();
    match err {
        Error::Exception(ex) => assert_eq!(ex.message, payload),
        other => panic!("expected Exception, got {other:?}"),
    }

    // Panic payload
    let f_panic = vm.create_function(|_ctx| -> ucode::Result<Value<'_>> {
        panic!("%n%s%p%x");
    });
    vm.set_global("f_panic", f_panic);
    let err = vm.eval("f_panic()").unwrap_err();
    match err {
        Error::Exception(ex) => assert!(ex.message.contains(payload)),
        other => panic!("expected Exception, got {other:?}"),
    }

    // UserData type_name & method error
    let ud = vm.create_userdata(FormatStringUserData).unwrap();
    vm.set_global("fmt_ud", ud);
    let err = vm.eval("fmt_ud.fail()").unwrap_err();
    match err {
        Error::Exception(ex) => assert_eq!(ex.message, payload),
        other => panic!("expected Exception, got {other:?}"),
    }
}

// ============================================================================
// 4. Serde & Value representation edge cases
// ============================================================================

#[test]
fn test_serde_inline_and_heap_strings_all_lengths() {
    let vm = Vm::new();
    let mut map = HashMap::new();
    for len in 0..=16 {
        let s: String = "a".repeat(len);
        map.insert(format!("k{s}"), s);
    }
    let big = "z".repeat(16 * 1024);
    map.insert("big_key".to_string(), big);

    let uc_val = vm.to_value(&map).unwrap();
    let decoded: HashMap<String, String> = vm.from_value(&uc_val).unwrap();
    assert_eq!(decoded, map);
}

#[test]
fn test_serde_non_utf8_and_nul_object_keys() {
    let vm = Vm::new();
    let obj = vm.object();
    let raw_key = vm.bytes(&[0xff, 0xfe, 0x00, 0x80]);
    let raw_val = vm.bytes(&[0x01, 0x00, 0xff]);
    // Insert non-UTF-8 key directly via ucode-sys ucv_object_set through serde MapSerializer
    let mut bin_map: HashMap<ByteBuf, ByteBuf> = HashMap::new();
    bin_map.insert(ByteBuf::from(vec![0xff, 0xfe, 0x00, 0x80]), ByteBuf::from(vec![0x01, 0x00, 0xff]));
    bin_map.insert(ByteBuf::from(b"a\0b".to_vec()), ByteBuf::from(b"c\0d".to_vec()));
    drop((obj, raw_key, raw_val));

    let uc_val = vm.to_value(&bin_map).unwrap();

    // Deserializing non-UTF-8 keys into HashMap<String, _> must fail cleanly.
    let str_err: ucode::Result<HashMap<String, ByteBuf>> = vm.from_value(&uc_val);
    assert!(matches!(str_err, Err(Error::Serde(_))));

    // Deserializing into HashMap<ByteBuf, ByteBuf> must round-trip exact bytes!
    let roundtrip: HashMap<ByteBuf, ByteBuf> = vm.from_value(&uc_val).unwrap();
    assert_eq!(roundtrip, bin_map);
}

#[test]
fn test_serde_numeric_edge_cases_and_non_string_map_keys() {
    let vm = Vm::new();

    // i64 / u64 extremes
    for n in [i64::MIN, i64::MAX] {
        let v = vm.to_value(&n).unwrap();
        assert_eq!(vm.from_value::<i64>(&v).unwrap(), n);
    }
    for u in [(i64::MAX as u64) + 1, u64::MAX] {
        let v = vm.to_value(&u).unwrap();
        assert_eq!(vm.from_value::<u64>(&v).unwrap(), u);
    }

    // Special IEEE-754 floats
    let v_nan = vm.to_value(&f64::NAN).unwrap();
    assert!(vm.from_value::<f64>(&v_nan).unwrap().is_nan());

    let v_inf = vm.to_value(&f64::INFINITY).unwrap();
    assert_eq!(vm.from_value::<f64>(&v_inf).unwrap(), f64::INFINITY);

    let v_ninf = vm.to_value(&f64::NEG_INFINITY).unwrap();
    assert_eq!(vm.from_value::<f64>(&v_ninf).unwrap(), f64::NEG_INFINITY);

    let v_nzero = vm.to_value(&-0.0f64).unwrap();
    let d_nzero = vm.from_value::<f64>(&v_nzero).unwrap();
    assert_eq!(d_nzero, 0.0);
    assert!(d_nzero.is_sign_negative());

    // i128 / u128 return clean serde error (no silent truncation)
    assert!(matches!(vm.to_value(&1i128), Err(Error::Serde(_))));
    assert!(matches!(vm.to_value(&1u128), Err(Error::Serde(_))));

    // Non-string map keys (HashMap<i32, i32>)
    let mut int_map = HashMap::new();
    int_map.insert(-10i32, 100i32);
    int_map.insert(42, 99);
    let uc_map = vm.to_value(&int_map).unwrap();
    let decoded: HashMap<i32, i32> = vm.from_value(&uc_map).unwrap();
    assert_eq!(decoded, int_map);
}

#[test]
fn test_serde_exact_recursion_depth_boundary() {
    let vm = Vm::new();

    // Build nested array of exact depth `d`: [[[...1...]]]
    let build_nested = |depth: usize| -> Value<'_> {
        let mut cur = vm.i64(1);
        for _ in 0..depth {
            let arr = vm.array();
            arr.array_push(cur);
            cur = arr;
        }
        cur
    };

    // Depth DEFAULT_MAX_DEPTH - 1 MUST succeed.
    let ok_val = build_nested(DEFAULT_MAX_DEPTH - 1);
    let ok_res: ucode::Result<serde::de::IgnoredAny> = vm.from_value(&ok_val);
    assert!(ok_res.is_ok(), "expected depth {} to succeed", DEFAULT_MAX_DEPTH - 1);

    // Depth DEFAULT_MAX_DEPTH + 1 MUST hit Error::RecursionLimit.
    let deep_val = build_nested(DEFAULT_MAX_DEPTH + 1);
    let deep_res: ucode::Result<serde::de::IgnoredAny> = vm.from_value(&deep_val);
    assert_eq!(deep_res, Err(Error::RecursionLimit));
}

// ============================================================================
// 5. `send` concurrency & teardown stress tests
// ============================================================================

#[cfg(feature = "send")]
mod send_adversarial {
    use super::*;
    use std::sync::Barrier;
    use ucode::ValueType;

    #[test]
    fn test_break_handle_teardown_race_stress() {
        for _ in 0..25 {
            let vm = Vm::new();
            let bh = vm.break_handle();
            let barrier = Arc::new(Barrier::new(2));
            let b2 = Arc::clone(&barrier);

            let t = std::thread::spawn(move || {
                b2.wait();
                for _ in 0..50 {
                    bh.request_break();
                }
            });

            barrier.wait();
            drop(vm);
            t.join().unwrap();
        }
    }

    #[test]
    fn test_vm_inner_drop_runs_on_other_thread_via_last_rooted_value() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (vm, rooted) = {
            let mut vm = Vm::new();
            let ud = vm
                .create_userdata(Alpha {
                    v: 1,
                    drops: Arc::clone(&drops),
                })
                .unwrap();
            vm.set_global("ud", ud);
            let r = vm
                .eval_rooted("let c = { u: ud }; c.self = c; c")
                .unwrap();
            (vm, r)
        };

        let barrier = Arc::new(Barrier::new(2));
        let b2 = Arc::clone(&barrier);

        let t = std::thread::spawn(move || {
            b2.wait();
            // Ensure Vm is dropped first so this thread drops the last Arc<VmInner>.
            std::thread::sleep(std::time::Duration::from_millis(5));
            assert_eq!(rooted.kind(), ValueType::Object);
            drop(rooted);
        });

        barrier.wait();
        drop(vm);
        t.join().unwrap();

        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
