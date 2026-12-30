use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use ucode::{Error, ExceptionType, UserData, UserDataMethods, Value, ValueType, Vm};

// ============================================================================
// 1. Value types & primitives
// ============================================================================

#[test]
fn test_all_ucode_value_types() {
    let mut vm = Vm::new();

    // null
    {
        let v = vm.eval("null").unwrap();
        assert!(v.is_null());
        assert_eq!(v.kind(), ValueType::Null);
    }

    // bool
    assert_eq!(vm.eval("true").unwrap().as_bool(), Some(true));
    assert_eq!(vm.eval("false").unwrap().as_bool(), Some(false));

    // i64 (small tagged + full 64-bit)
    for n in [0i64, 1, -1, 42, -999_999, i64::MIN, i64::MAX] {
        let v = vm.i64(n);
        assert!(v.is_int());
        assert!(!v.is_u64());
        assert_eq!(v.as_i64(), Some(n));
    }

    // u64 > i64::MAX
    let big: u64 = (i64::MAX as u64) + 1;
    for u in [big, u64::MAX] {
        let v = vm.u64(u);
        assert!(v.is_int());
        assert!(v.is_u64());
        assert_eq!(v.as_u64(), Some(u));
        assert_eq!(v.as_i64(), None);
    }

    // f64
    {
        let v = vm.eval("3.25").unwrap();
        assert!(v.is_double());
        assert_eq!(v.as_f64(), Some(3.25));
    }

    // Short (tagged inline) and long (heap) UTF-8 strings
    for s in [
        "",
        "a",
        "hi",
        "hello",
        "1234567",
        "a much longer heap-allocated utf-8 string 🚀",
    ] {
        let v = vm.string(s);
        assert!(v.is_string());
        assert_eq!(v.as_str(), Some(s));
        assert_eq!(v.as_bytes(), Some(s.as_bytes()));
    }

    // String with embedded NUL byte
    let nul_str = "foo\0bar\0baz";
    assert_eq!(vm.string(nul_str).as_str(), Some(nul_str));

    // Non-UTF-8 binary string
    let raw_bytes: &[u8] = &[0xff, 0x00, 0xfe, 0x80, 0x01, 0x02, 0x03, 0x04, 0x05];
    {
        let v = vm.bytes(raw_bytes);
        assert!(v.is_string());
        assert_eq!(v.as_str(), None);
        assert_eq!(v.as_bytes(), Some(raw_bytes));
    }

    // Arrays (including pushing null)
    let arr = vm.array();
    assert!(arr.array_push(vm.i64(10)));
    assert!(arr.array_push(vm.null()));
    assert!(arr.array_push(vm.string("end")));
    assert_eq!(arr.array_len(), Some(3));
    assert_eq!(arr.array_get(0).unwrap().as_i64(), Some(10));
    assert!(arr.array_get(1).unwrap().is_null());
    assert_eq!(arr.array_get(2).unwrap().as_str(), Some("end"));
    assert!(arr.array_get(3).is_none());

    // Objects (including keys with NULs, iteration, deletion)
    let obj = vm.object();
    assert!(obj.object_set("a", vm.i64(1)));
    assert!(obj.object_set("b\0c", vm.string("nul-key")));
    assert!(obj.object_set("n", vm.null()));
    assert_eq!(obj.object_len(), Some(3));
    assert_eq!(obj.object_get("a").unwrap().as_i64(), Some(1));
    assert_eq!(obj.object_get("b\0c").unwrap().as_str(), Some("nul-key"));
    assert!(obj.object_get("n").unwrap().is_null());
    assert!(obj.object_get("missing").is_none());

    let pairs: Vec<(String, ValueType)> = obj
        .object_iter()
        .unwrap()
        .map(|(k, v)| (k.as_str().unwrap().to_string(), v.kind()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("a".to_string(), ValueType::Integer),
            ("b\0c".to_string(), ValueType::String),
            ("n".to_string(), ValueType::Null),
        ]
    );

    assert!(obj.object_delete("a"));
    assert_eq!(obj.object_len(), Some(2));
    assert!(obj.object_get("a").is_none());
}

#[test]
fn test_empty_script() {
    let mut vm = Vm::new();
    let v = vm.eval("").unwrap();
    assert!(v.is_null());
}

// ============================================================================
// 2. Error handling: compile error, runtime exception + stacktrace, exit(code)
// ============================================================================

#[test]
fn test_compile_error() {
    let mut vm = Vm::new();
    let err = vm.eval("let x = (;").unwrap_err();
    match err {
        Error::Compile(msg) => {
            assert!(!msg.is_empty(), "compile error message should be non-empty");
        }
        other => panic!("expected Error::Compile, got {other:?}"),
    }
}

#[test]
fn test_runtime_exception_and_stacktrace() {
    let mut vm = Vm::new();
    let script = r#"
function inner() {
    let x = null;
    let y = x.missing_method();
    return y + 1;
}
function outer() {
    let r = inner();
    return r + 1;
}
let out = outer();
out + 1;
"#;
    let err = vm.eval_named("test_trace.uc", script).unwrap_err();
    match err {
        Error::Exception(ex) => {
            assert_eq!(ex.kind, ExceptionType::Reference);
            assert!(!ex.message.is_empty());
            assert!(
                ex.stacktrace.len() >= 2,
                "expected multi-frame stacktrace, got: {:?}",
                ex.stacktrace
            );
            assert_eq!(ex.stacktrace[0].filename.as_deref(), Some("test_trace.uc"));
            assert_eq!(ex.stacktrace[0].function.as_deref(), Some("inner"));
            assert!(ex.context().is_some(), "expected frame-0 source context");
            let rendered = ex.to_string();
            assert!(rendered.contains("Reference error:"));
            assert!(rendered.contains("missing_method"));
        }
        other => panic!("expected Error::Exception, got {other:?}"),
    }
}

#[test]
fn test_exit_code() {
    let mut vm = Vm::new();
    let err = vm.eval("exit(42);").unwrap_err();
    assert_eq!(err, Error::Exit(42));
}

// ============================================================================
// 3. Serde round-trip & cyclic recursion limit
// ============================================================================

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Mode {
    Auto,
    Fixed(u32),
    Range(i32, i32),
    Custom { label: String, weight: f64 },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct NetworkConfig {
    hostname: String,
    mtu: u64,
    big_u64: u64,
    signed_neg: i64,
    enabled: bool,
    ratio: f64,
    optional_none: Option<String>,
    optional_some: Option<i32>,
    tags: Vec<String>,
    meta: HashMap<String, i64>,
    modes: Vec<Mode>,
    #[serde(with = "serde_bytes")]
    raw_key: Vec<u8>,
}

#[test]
fn test_serde_roundtrip() {
    let mut vm = Vm::new();
    let mut meta = HashMap::new();
    meta.insert("vlan".to_string(), 100);
    meta.insert("metric".to_string(), -5);

    let input = NetworkConfig {
        hostname: "openwrt-router".to_string(),
        mtu: 1500,
        big_u64: u64::MAX - 7,
        signed_neg: i64::MIN + 123,
        enabled: true,
        ratio: 0.75,
        optional_none: None,
        optional_some: Some(99),
        tags: vec!["wan".into(), "lan".into()],
        meta,
        modes: vec![
            Mode::Auto,
            Mode::Fixed(1000),
            Mode::Range(-10, 10),
            Mode::Custom {
                label: "qos".into(),
                weight: 2.5,
            },
        ],
        raw_key: vec![0x00, 0xff, 0xfe, 0x80, 0x42, 0x00, 0xab],
    };

    let uc_val = vm.to_value(&input).unwrap();
    vm.set_global("cfg", uc_val);

    // Mutate and inspect inside ucode to verify native representation!
    let check: bool = vm
        .eval_into(
            "cfg.hostname == 'openwrt-router' && cfg.tags[1] == 'lan' && length(cfg.raw_key) == 7",
        )
        .unwrap();
    assert!(check);

    let roundtripped: NetworkConfig = vm.from_value(&vm.get_global("cfg").unwrap()).unwrap();
    assert_eq!(roundtripped, input);
}

#[test]
fn test_serde_cyclic_object_hits_recursion_limit() {
    let mut vm = Vm::new();
    {
        let cyclic_obj = vm.eval("let a = { name: 'loop' }; a.self = a; a").unwrap();
        let res: ucode::Result<HashMap<String, serde::de::IgnoredAny>> = cyclic_obj.deserialize();
        assert_eq!(res, Err(Error::RecursionLimit));
    }

    {
        let cyclic_arr = vm.eval("let a = []; push(a, a); a").unwrap();
        let res: ucode::Result<Vec<serde::de::IgnoredAny>> = cyclic_arr.deserialize();
        assert_eq!(res, Err(Error::RecursionLimit));
    }
}

// ============================================================================
// 4. GC stress test & RootedValue lifetime safety
// ============================================================================

#[test]
fn test_gc_stress_cyclic_rooted_value() {
    let mut vm = Vm::new();

    // Create a cyclic graph and root it.
    let rooted = vm
        .eval_rooted(
            r#"
            let a = { id: 1 };
            let b = { id: 2, ref: a };
            a.ref = b;
            a
            "#,
        )
        .unwrap();

    // Allocate lots of cyclic garbage and force repeated GC cycles.
    for _ in 0..20 {
        vm.eval(
            r#"
            for (let i = 0; i < 50; i++) {
                let g1 = {};
                let g2 = [g1];
                g1.back = g2;
            }
            "#,
        )
        .unwrap();
        vm.gc();
    }

    // Our rooted cyclic object MUST still be alive and intact!
    {
        let a = rooted.as_value(&vm);
        assert_eq!(a.object_get("id").unwrap().as_i64(), Some(1));
        let b = a.object_get("ref").unwrap();
        assert_eq!(b.object_get("id").unwrap().as_i64(), Some(2));
        let back_to_a = b.object_get("ref").unwrap();
        assert_eq!(back_to_a.object_get("id").unwrap().as_i64(), Some(1));
    }

    // Drop the root and trigger GC to collect the cycle cleanly.
    drop(rooted);
    vm.gc();
}

#[test]
fn test_rooted_value_outlives_vm_drop() {
    let rooted = {
        let mut vm = Vm::new();
        vm.eval_rooted("let a = { x: 123 }; a.self = a; a").unwrap()
    };
    // `vm` is dropped here, but `VmInner` stays alive until `rooted` drops!
    assert_eq!(rooted.kind(), ValueType::Object);
    drop(rooted);
}

// ============================================================================
// 5. Rust closures, panic safety, and re-entrancy protection
// ============================================================================

#[test]
fn test_rust_closures_and_call_rooted() {
    let mut vm = Vm::new();

    let add = vm.create_function(|ctx| {
        let a = ctx.arg(0).and_then(|v| v.as_i64()).unwrap_or(0);
        let b = ctx.arg(1).and_then(|v| v.as_i64()).unwrap_or(0);
        Ok(ctx.i64(a + b))
    });
    vm.set_global("rust_add", add);

    let mut counter = 0i64;
    let inc = vm.create_function_mut(move |ctx| {
        counter += 1;
        Ok(ctx.i64(counter))
    });
    vm.set_global("rust_inc", inc);

    let res: i64 = vm
        .eval_into("rust_add(19, 23) + rust_inc() + rust_inc()")
        .unwrap();
    assert_eq!(res, 42 + 1 + 2);

    // Also test calling a ucode function from Rust via call_rooted.
    let uc_fn = vm.eval_rooted("(function(x, y) { return x * y; })").unwrap();
    let a = vm.root(&vm.i64(6));
    let b = vm.root(&vm.i64(7));
    let prod = vm.call_rooted(&uc_fn, &[&a, &b]).unwrap();
    assert_eq!(prod.as_i64(), Some(42));
}

#[test]
fn test_panic_in_callback_becomes_ucode_exception() {
    let mut vm = Vm::new();
    let boom = vm.create_function(|_ctx| -> ucode::Result<Value<'_>> {
        panic!("kaboom from rust");
    });
    vm.set_global("boom", boom);

    // Uncaught panic becomes Error::Exception
    let err = vm.eval("boom()").unwrap_err();
    match err {
        Error::Exception(ex) => {
            assert_eq!(ex.kind, ExceptionType::Runtime);
            assert!(
                ex.message.contains("kaboom from rust"),
                "unexpected message: {}",
                ex.message
            );
        }
        other => panic!("expected Error::Exception, got {other:?}"),
    }

    // Panic can also be caught inside ucode try/catch!
    let caught: String = vm
        .eval_into("try { boom(); } catch (e) { return e.message; }")
        .unwrap();
    assert!(caught.contains("kaboom from rust"));
}

#[test]
fn test_reentrant_fn_mut_returns_borrow_conflict_error() {
    let mut vm = Vm::new();
    let mut calls = 0i64;
    let reentrant = vm.create_function_mut(move |ctx| {
        calls += 1;
        if let Some(cb) = ctx.arg(0).map(|v| ctx.root(&v)) {
            // Re-enter ucode which calls back into this same FnMut!
            return ctx.call(&cb, &[]);
        }
        Ok(ctx.i64(calls))
    });
    vm.set_global("reentrant", reentrant);

    let err = vm
        .eval("reentrant(function() { return reentrant(); })")
        .unwrap_err();
    match err {
        Error::Exception(ex) => {
            assert_eq!(ex.kind, ExceptionType::Runtime);
            assert!(
                ex.message.contains("re-entrant"),
                "expected re-entrancy error, got: {}",
                ex.message
            );
        }
        other => panic!("expected Error::Exception, got {other:?}"),
    }
}

// ============================================================================
// 6. UserData: methods, Drop, panic safety, and re-entrant &mut protection
// ============================================================================

struct Counter {
    value: i64,
    drops: Arc<AtomicUsize>,
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl UserData for Counter {
    fn type_name() -> &'static str {
        "test.Counter"
    }

    fn methods(methods: &mut UserDataMethods<Self>) {
        methods.add_method("get", |ctx, this| Ok(ctx.i64(this.value)));
        methods.add_method_mut("add", |ctx, this| {
            let delta = ctx.arg(0).and_then(|v| v.as_i64()).unwrap_or(1);
            this.value += delta;
            Ok(ctx.i64(this.value))
        });
        methods.add_method_mut("with_callback", |ctx, this| {
            this.value += 1;
            let cb = ctx
                .arg(0)
                .map(|v| ctx.root(&v))
                .ok_or_else(|| Error::type_error("missing callback"))?;
            ctx.call(&cb, &[])
        });
        methods.add_method("explode", |_ctx, _this| {
            panic!("userdata panic");
        });
    }
}

#[test]
fn test_userdata_methods_drop_panic_and_reentrancy() {
    let drops = Arc::new(AtomicUsize::new(0));
    {
        let mut vm = Vm::new();
        let counter = vm
            .create_userdata(Counter {
                value: 10,
                drops: Arc::clone(&drops),
            })
            .unwrap();
        vm.set_global("c", counter);

        let res: i64 = vm.eval_into("c.add(5); c.add(); c.get()").unwrap();
        assert_eq!(res, 16);

        // Borrow from Rust directly
        {
            let c_val = vm.get_global("c").unwrap();
            assert_eq!(c_val.borrow_userdata::<Counter>().unwrap().value, 16);
            c_val.borrow_userdata_mut::<Counter>().unwrap().value = 100;
        }
        assert_eq!(vm.eval_into::<i64>("c.get()").unwrap(), 100);

        // Panic in UserData method becomes ucode exception
        let err = vm.eval("c.explode()").unwrap_err();
        match err {
            Error::Exception(ex) => assert!(ex.message.contains("userdata panic")),
            other => panic!("expected Error::Exception, got {other:?}"),
        }

        // Re-entrant &mut UserData borrow returns borrow-conflict error
        let err = vm
            .eval("c.with_callback(function() { return c.add(1); })")
            .unwrap_err();
        match err {
            Error::Exception(ex) => {
                assert_eq!(ex.kind, ExceptionType::Runtime);
                assert!(
                    ex.message.contains("already borrowed"),
                    "expected borrow-conflict error, got: {}",
                    ex.message
                );
            }
            other => panic!("expected Error::Exception, got {other:?}"),
        }

        // Re-entrant &T while &mut T is held also fails cleanly
        let err = vm
            .eval("c.with_callback(function() { return c.get(); })")
            .unwrap_err();
        match err {
            Error::Exception(ex) => {
                assert_eq!(ex.kind, ExceptionType::Runtime);
                assert!(
                    ex.message.contains("already mutably borrowed"),
                    "expected borrow-conflict error, got: {}",
                    ex.message
                );
            }
            other => panic!("expected Error::Exception, got {other:?}"),
        }
    }
    // Dropping Vm must run the C finalizer and drop Counter exactly once!
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

// ============================================================================
// 7. Vm::scope: non-'static callbacks & expired-scope protection
// ============================================================================

#[test]
fn test_vm_scope_borrows_stack_and_rejects_escaped_callbacks() {
    let mut vm = Vm::new();
    let mut sum = 0i64;
    let prefix = String::from("item:");

    let out: String = vm.scope(|scope| {
        let accumulate = scope.create_function_mut(|ctx| {
            let n = ctx.arg(0).and_then(|v| v.as_i64()).unwrap_or(0);
            sum += n;
            Ok(ctx.string(&format!("{prefix}{sum}")))
        });
        // Script uses it AND maliciously stashes it in global!
        scope.set_global("leaked_cb", accumulate);
        scope
            .eval_into("leaked_cb(10); leaked_cb(25); leaked_cb(7)")
            .unwrap()
    });

    assert_eq!(out, "item:42");
    assert_eq!(sum, 42);

    // Calling the stashed callback after scope exit MUST raise an expired-scope exception!
    let err = vm.eval("leaked_cb(1)").unwrap_err();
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
// 8. RootedValue clone & GC survival
// ============================================================================

#[test]
fn test_rc_rooted_value_clone_and_reuse() {
    let mut vm = Vm::new();
    let r1 = vm.eval_rooted("({ k: 'v' })").unwrap();
    let r2 = Rc::new(r1.clone());
    vm.gc();
    assert_eq!(r1.as_value(&vm).object_get("k").unwrap().as_str(), Some("v"));
    assert_eq!(r2.as_value(&vm).object_get("k").unwrap().as_str(), Some("v"));
}

// ============================================================================
// 9. Regression tests: UserData type_name collisions, cross-VM mixing, GC-safe callbacks
// ============================================================================

struct CollidingA {
    drops: Arc<AtomicUsize>,
}

impl Drop for CollidingA {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl UserData for CollidingA {
    fn type_name() -> &'static str {
        "test.CollidingType"
    }
}

struct CollidingB {
    _payload: String,
}

impl UserData for CollidingB {
    fn type_name() -> &'static str {
        "test.CollidingType"
    }
}

#[test]
fn test_userdata_type_name_collision_returns_error() {
    let drops_a = Arc::new(AtomicUsize::new(0));
    {
        let vm = Vm::new();
        let a = vm
            .create_userdata(CollidingA {
                drops: Arc::clone(&drops_a),
            })
            .unwrap();
        vm.set_global("a", a);

        // Registering a different Rust type under the same type_name() must fail cleanly.
        let err = vm
            .create_userdata(CollidingB {
                _payload: "would corrupt heap if allowed".into(),
            })
            .unwrap_err();
        match err {
            Error::Conversion(msg) => {
                assert!(
                    msg.contains("already registered for a different Rust type"),
                    "unexpected error message: {msg}"
                );
            }
            other => panic!("expected Error::Conversion, got {other:?}"),
        }

        // Creating another instance of CollidingA still works cleanly.
        let a2 = vm
            .create_userdata(CollidingA {
                drops: Arc::clone(&drops_a),
            })
            .unwrap();
        vm.set_global("a2", a2);
    }
    assert_eq!(drops_a.load(Ordering::SeqCst), 2);
}

#[test]
#[should_panic(expected = "another Vm")]
fn test_cross_vm_set_global_panics() {
    let vm1 = Vm::new();
    let vm2 = Vm::new();
    let obj1 = vm1.object();
    vm2.set_global("stolen", obj1);
}

#[test]
#[should_panic(expected = "another Vm")]
fn test_cross_vm_container_insert_panics() {
    let vm1 = Vm::new();
    let vm2 = Vm::new();
    let arr1 = vm1.array();
    let obj2 = vm2.object();
    arr1.array_push(obj2);
}

#[test]
#[should_panic(expected = "another Vm")]
fn test_cross_vm_root_panics() {
    let vm1 = Vm::new();
    let vm2 = Vm::new();
    let obj1 = vm1.object();
    let _ = vm2.root(&obj1);
}

#[test]
fn test_callback_calls_ucode_with_gc_and_cyclic_objects() {
    let mut vm = Vm::new();

    // Hold a cyclic object via RootedValue while calling into ucode (which triggers gc())
    // both from a Rust callback via `&mut Context` and directly via `Vm::call_rooted`.
    let rooted_cycle = vm
        .eval_rooted("let c = { tag: 'alive' }; c.self = c; c")
        .unwrap();

    let invoker = vm.create_function(|ctx| {
        let cb = ctx
            .arg(0)
            .map(|v| ctx.root(&v))
            .ok_or_else(|| Error::type_error("missing callback"))?;
        let rooted_args: Vec<_> = (1..ctx.arg_count())
            .map(|i| ctx.root(&ctx.arg(i).unwrap()))
            .collect();
        let arg_refs: Vec<&_> = rooted_args.iter().collect();
        ctx.call(&cb, &arg_refs)
    });
    vm.set_global("invoke_cb", invoker);

    // Also test the exact adversarial child-extraction + delete + gc() scenario:
    // extract a cyclic child from args[0], root it via `ctx.root`, let `cb` delete
    // `args[0].child` and run `gc()`, and verify the rooted child survives intact!
    let extract_and_call = vm.create_function(|ctx| {
        let child = {
            let parent = ctx
                .arg(0)
                .ok_or_else(|| Error::type_error("missing parent"))?;
            let c = parent
                .object_get("child")
                .ok_or_else(|| Error::type_error("missing child"))?;
            ctx.root(&c)
        };
        let cb = ctx
            .arg(1)
            .map(|v| ctx.root(&v))
            .ok_or_else(|| Error::type_error("missing callback"))?;
        ctx.call(&cb, &[])?;
        let survived = ctx.unroot(&child);
        Ok(survived.object_get("secret").unwrap_or_else(|| ctx.null()))
    });
    vm.set_global("extract_and_call", extract_and_call);

    let secret: String = vm
        .eval_into(
            r#"
            let parent = { child: { secret: 'still-alive' } };
            parent.child.self = parent.child;
            extract_and_call(parent, function() {
                delete parent.child;
                gc();
            })
            "#,
        )
        .unwrap();
    assert_eq!(secret, "still-alive");

    let res: i64 = vm
        .eval_into(
            r#"
            invoke_cb(function(x) {
                for (let i = 0; i < 40; i++) {
                    let g = {};
                    g.self = g;
                }
                gc();
                return x * 2;
            }, 21)
            "#,
        )
        .unwrap();
    assert_eq!(res, 42);

    // Also invoke via Vm::call_rooted with a function that runs gc().
    let gc_fn = vm
        .eval_rooted("(function(v) { let g = {}; g.self = g; gc(); return v + 1; })")
        .unwrap();
    let arg = vm.root(&vm.i64(99));
    let out_i64 = {
        let out = vm.call_rooted(&gc_fn, &[&arg]).unwrap();
        out.as_i64()
    };
    assert_eq!(out_i64, Some(100));

    // Rooted cyclic object must remain intact after all GC cycles.
    {
        let c = rooted_cycle.as_value(&vm);
        assert_eq!(c.object_get("tag").unwrap().as_str(), Some("alive"));
        assert_eq!(
            c.object_get("self")
                .unwrap()
                .object_get("tag")
                .unwrap()
                .as_str(),
            Some("alive")
        );
    }
}

// ============================================================================
// 10. BreakHandle watchdog interruption (available in all feature configs)
// ============================================================================

#[test]
fn test_break_handle_send_sync_traits() {
    fn assert_send_sync_clone<T: Send + Sync + Clone>() {}
    assert_send_sync_clone::<ucode::BreakHandle>();
}

#[test]
fn test_break_handle_interrupts_runaway_script_and_recovers() {
    assert!(
        ucode::BreakHandle::is_supported(),
        "linked libucode does not support uc_vm_break_request"
    );
    let break_handle = {
        let mut vm = Vm::new();
        let bh = vm.break_handle();

        // Interrupt a nested infinite loop with open upvalues from a watchdog thread.
        let bh_watchdog = bh.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(15));
            bh_watchdog.request_break();
        });

        let err = vm
            .eval(
                r#"
                function inner(x) {
                    let captured = x + 1;
                    let fn = () => captured;
                    while (true) { fn(); }
                }
                function outer() {
                    return inner(41);
                }
                outer();
                "#,
            )
            .unwrap_err();
        handle.join().unwrap();
        assert_eq!(err, Error::Break);

        // Follow-up evals MUST succeed cleanly after STATUS_BREAK unwind.
        let sum: i64 = vm.eval_into("1 + 1").unwrap();
        assert_eq!(sum, 2);

        bh
    };

    // Calling request_break() after Vm has been dropped must be a safe no-op.
    break_handle.request_break();
    break_handle.request_break();
}

// ============================================================================
// 11. Opt-in `send` feature tests
// ============================================================================

#[cfg(feature = "send")]
mod send_tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn test_send_trait_assertions() {
        fn assert_send<T: Send>() {}
        fn assert_send_sync<T: Send + Sync>() {}

        assert_send::<Vm>();
        assert_send::<ucode::RootedValue>();
        assert_send_sync::<ucode::BreakHandle>();
    }

    #[test]
    fn test_vm_and_rooted_value_move_across_threads() {
        let mut vm = Vm::new();
        let rooted = vm
            .eval_rooted("let c = { msg: 'moved' }; c.self = c; c")
            .unwrap();

        let (mut vm, rooted) = std::thread::spawn(move || {
            let n: i64 = vm.eval_into("20 + 22").unwrap();
            assert_eq!(n, 42);
            vm.gc();
            assert_eq!(
                rooted.as_value(&vm).object_get("msg").unwrap().as_str(),
                Some("moved")
            );
            (vm, rooted)
        })
        .join()
        .unwrap();

        vm.gc();
        assert_eq!(
            rooted
                .as_value(&vm)
                .object_get("self")
                .unwrap()
                .object_get("msg")
                .unwrap()
                .as_str(),
            Some("moved")
        );
    }

    #[test]
    fn test_concurrent_rooted_value_drop_stress() {
        let mut vm = Vm::new();
        let initial_roots: Vec<_> = (0..32)
            .map(|i| {
                vm.eval_rooted(&format!("let o = {{ i: {i} }}; o.self = o; o"))
                    .unwrap()
            })
            .collect();

        let barrier = Arc::new(Barrier::new(2));
        let b2 = Arc::clone(&barrier);

        // Thread B concurrently clones and drops RootedValues while Thread A runs eval + gc.
        let worker = std::thread::spawn(move || {
            b2.wait();
            for _ in 0..20 {
                let clones: Vec<_> = initial_roots.iter().cloned().collect();
                for r in &clones {
                    assert_eq!(r.kind(), ValueType::Object);
                }
                drop(clones);
            }
            drop(initial_roots);
        });

        barrier.wait();
        for i in 0..40 {
            let sum: i64 = vm
                .eval_into(&format!(
                    "let a = {{ k: {i} }}; a.self = a; a.k + 1"
                ))
                .unwrap();
            assert_eq!(sum, i + 1);
            if i % 4 == 0 {
                vm.gc();
            }
        }

        worker.join().unwrap();
        vm.gc();
    }

    #[test]
    fn test_send_callback_reentrant_rooting_no_deadlock() {
        let mut vm = Vm::new();

        let reentrant_rooter = vm.create_function(|ctx| {
            let obj = ctx.object();
            obj.object_set("v", ctx.i64(77));
            let r1 = ctx.root(&obj);
            let r2 = r1.clone();
            drop(r1);
            let val = ctx.unroot(&r2).object_get("v").unwrap();
            drop(r2);
            Ok(val)
        });
        vm.set_global("reentrant_rooter", reentrant_rooter);

        let res: i64 = vm.eval_into("reentrant_rooter()").unwrap();
        assert_eq!(res, 77);
    }
}
