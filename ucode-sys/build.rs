use std::env;
use std::path::{Path, PathBuf};

enum LinkLib {
    Dynamic(String),
    #[cfg_attr(not(feature = "vendored"), allow(dead_code))]
    Static(String),
}

struct LibraryPaths {
    include_dirs: Vec<PathBuf>,
    lib_dirs: Vec<PathBuf>,
    libs: Vec<LinkLib>,
    sysroot: Option<PathBuf>,
}

fn main() {
    println!("cargo:rerun-if-env-changed=UCODE_DIR");
    println!("cargo:rerun-if-env-changed=STAGING_DIR");
    println!("cargo:rerun-if-env-changed=TARGET_SYSROOT");
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=src/shim.c");
    println!("cargo:rerun-if-changed=vendor-cmake/CMakeLists.txt");

    let paths = resolve_ucode();

    for dir in &paths.lib_dirs {
        println!("cargo:rustc-link-search=native={}", dir.display());
    }
    for lib in &paths.libs {
        match lib {
            LinkLib::Dynamic(name) => println!("cargo:rustc-link-lib={name}"),
            LinkLib::Static(name) => println!("cargo:rustc-link-lib=static={name}"),
        }
    }

    // Detect optional newer libucode APIs (OpenWrt 25.12 / 24.10 vs upstream main).
    let has_break = paths.include_dirs.iter().any(|inc| {
        std::fs::read_to_string(inc.join("ucode/vm.h"))
            .map(|s| s.contains("uc_vm_break_request"))
            .unwrap_or(false)
    });
    let has_object_iter = paths.include_dirs.iter().any(|inc| {
        std::fs::read_to_string(inc.join("ucode/types.h"))
            .map(|s| s.contains("uc_object_iterator_init") && s.contains("ucv_object_lookup"))
            .unwrap_or(false)
    });
    let has_reserved = paths.include_dirs.iter().any(|inc| {
        std::fs::read_to_string(inc.join("ucode/types.h"))
            .map(|s| s.contains("void *reserved;"))
            .unwrap_or(false)
    });

    // Compile the tiny C shim for static inline helpers and version-compat wrappers.
    let mut cc_build = cc::Build::new();
    cc_build.file("src/shim.c");
    if has_break {
        cc_build.define("UCODE_HAS_BREAK", None);
    }
    if has_object_iter {
        cc_build.define("UCODE_HAS_OBJECT_ITER", None);
    }
    if has_reserved {
        cc_build.define("UCODE_HAS_RESERVED", None);
    }
    for inc in &paths.include_dirs {
        cc_build.include(inc);
    }
    cc_build.compile("ucode_shim");

    // Generate FFI bindings with bindgen.
    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .allowlist_function("uc_.*")
        .allowlist_function("ucv_.*")
        .allowlist_function("_ucv_.*")
        .allowlist_function("_uc_.*")
        .allowlist_type("uc_.*")
        .allowlist_type("ucv_.*")
        .allowlist_var("uc_.*")
        .allowlist_var("UC_.*")
        .allowlist_var("STATUS_.*")
        .allowlist_var("ERROR_.*")
        .allowlist_var("EXCEPTION_.*")
        .allowlist_var("exception_type_strings")
        .blocklist_type("FILE")
        .blocklist_type("_IO_.*")
        .blocklist_type("__sFILE.*")
        .raw_line("use libc::FILE;")
        .derive_debug(true)
        .derive_default(true)
        .layout_tests(false)
        .prepend_enum_name(false);

    for inc in &paths.include_dirs {
        builder = builder.clang_arg(format!("-I{}", inc.display()));
    }
    builder = builder.clang_arg("-D_GNU_SOURCE");

    let host = env::var("HOST").unwrap_or_default();
    let target = env::var("TARGET").unwrap_or_default();
    if !target.is_empty() && target != host {
        builder = builder.clang_arg(format!("--target={target}"));
    }

    if let Some(sysroot) = &paths.sysroot {
        builder = builder.clang_arg(format!("--sysroot={}", sysroot.display()));
        // OpenWrt SDKs keep musl libc headers (signal.h, stdio.h, etc.) in the sibling
        // `toolchain-*/include` directory rather than inside `STAGING_DIR/usr/include`.
        if let Some(parent) = sysroot.parent() {
            if let Ok(entries) = std::fs::read_dir(parent) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if name.to_string_lossy().starts_with("toolchain-") {
                        let tc_inc = entry.path().join("include");
                        if tc_inc.join("signal.h").exists() {
                            builder = builder.clang_arg("-isystem");
                            builder = builder.clang_arg(tc_inc.display().to_string());
                            break;
                        }
                    }
                }
            }
        }
    } else if let Ok(sysroot) = env::var("TARGET_SYSROOT") {
        if !sysroot.is_empty() {
            builder = builder.clang_arg(format!("--sysroot={sysroot}"));
        }
    }

    let bindings = builder
        .generate()
        .expect("Failed to generate libucode bindings");

    let out_path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    bindings
        .write_to_file(out_path.join("bindings.rs"))
        .expect("Failed to write bindings.rs");
}

fn resolve_ucode() -> LibraryPaths {
    // 1. Explicit UCODE_DIR
    if let Ok(dir) = env::var("UCODE_DIR") {
        let base = PathBuf::from(dir);
        let inc = if base.join("include/ucode").exists() {
            base.join("include")
        } else {
            base.join("usr/include")
        };
        let lib = if base.join("lib").exists() {
            base.join("lib")
        } else {
            base.join("usr/lib")
        };
        let mut include_dirs = vec![inc];
        let mut lib_dirs = vec![lib];
        let mut libs = vec![LinkLib::Dynamic("ucode".to_string())];
        // Prefer json-c inside UCODE_DIR before falling back to host pkg-config
        // so cross-compilation does not leak host headers/libraries.
        append_json_c(&mut include_dirs, &mut lib_dirs, &mut libs, Some(&base));
        return LibraryPaths {
            include_dirs,
            lib_dirs,
            libs,
            sysroot: None,
        };
    }

    // 2. Explicit vendored feature (takes precedence over STAGING_DIR's system libucode,
    //    while still picking up STAGING_DIR's cross-compiled json-c headers/libs if present).
    #[cfg(feature = "vendored")]
    {
        return build_vendored();
    }

    // 3. OpenWrt SDK STAGING_DIR
    #[cfg(not(feature = "vendored"))]
    if let Ok(staging) = env::var("STAGING_DIR") {
        let staging_path = PathBuf::from(&staging);
        let usr = staging_path.join("usr");
        let inc = usr.join("include");
        let lib = usr.join("lib");
        if inc.join("ucode").exists() {
            let mut include_dirs = vec![inc.clone()];
            let json_c_inc = inc.join("json-c");
            if json_c_inc.exists() {
                include_dirs.push(json_c_inc);
            }
            return LibraryPaths {
                include_dirs,
                lib_dirs: vec![lib],
                libs: vec![
                    LinkLib::Dynamic("ucode".to_string()),
                    LinkLib::Dynamic("json-c".to_string()),
                ],
                sysroot: Some(staging_path),
            };
        }
    }

    // 4. System pkg-config
    #[cfg(not(feature = "vendored"))]
    {
        resolve_system()
    }
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn push_unique_dynamic_lib(libs: &mut Vec<LinkLib>, name: String) {
    let exists = libs.iter().any(|l| match l {
        LinkLib::Dynamic(n) | LinkLib::Static(n) => n == &name,
    });
    if !exists {
        libs.push(LinkLib::Dynamic(name));
    }
}

fn append_json_c(
    include_dirs: &mut Vec<PathBuf>,
    lib_dirs: &mut Vec<PathBuf>,
    libs: &mut Vec<LinkLib>,
    prefix: Option<&Path>,
) {
    if let Some(root) = prefix {
        for (inc_rel, lib_rel) in [("include", "lib"), ("usr/include", "usr/lib")] {
            let inc = root.join(inc_rel);
            if inc.join("json-c/json.h").exists() {
                push_unique_path(include_dirs, inc.clone());
                push_unique_path(include_dirs, inc.join("json-c"));
                let lib_dir = root.join(lib_rel);
                if lib_dir.exists() {
                    push_unique_path(lib_dirs, lib_dir);
                }
                push_unique_dynamic_lib(libs, "json-c".to_string());
                return;
            }
        }
    }

    if let Ok(lib) = pkg_config::Config::new().cargo_metadata(false).probe("json-c") {
        for inc in lib.include_paths {
            push_unique_path(include_dirs, inc);
        }
        for ldir in lib.link_paths {
            push_unique_path(lib_dirs, ldir);
        }
        for name in lib.libs {
            push_unique_dynamic_lib(libs, name);
        }
    } else {
        push_unique_dynamic_lib(libs, "json-c".to_string());
    }
}

#[cfg(feature = "vendored")]
fn build_vendored() -> LibraryPaths {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let vendor_dir = manifest_dir.join("vendor/ucode");
    let wrapper_cmake_dir = manifest_dir.join("vendor-cmake");
    assert!(
        vendor_dir.join("CMakeLists.txt").exists(),
        "Vendored ucode source not found at {}",
        vendor_dir.display()
    );

    let staging_path = env::var("STAGING_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let mut cfg = cmake::Config::new(&wrapper_cmake_dir);
    cfg.define("UCODE_SRC_DIR", &vendor_dir);

    if let Some(ref staging) = staging_path {
        let usr_inc = staging.join("usr/include");
        let usr_lib = staging.join("usr/lib");
        if usr_inc.join("json-c/json.h").exists() {
            cfg.define("JSONC_INCLUDE_DIRS", &usr_inc);
            cfg.define("JSONC_LIBRARY_DIRS", &usr_lib);
            cfg.define("JSONC_LINK_LIBRARIES", "json-c");
        }
    }

    let dst = cfg.build();
    let lib_dir = dst.join("lib");

    let mut include_dirs = vec![vendor_dir.join("include")];
    let mut lib_dirs = vec![lib_dir];
    let mut libs = vec![LinkLib::Static("ucode".to_string())];

    append_json_c(
        &mut include_dirs,
        &mut lib_dirs,
        &mut libs,
        staging_path.as_deref(),
    );

    // Static libucode calls math, dlopen, pthread_kill, and (on 32-bit MIPS/PowerPC)
    // 64-bit atomic helpers from libatomic.
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_os == "linux" {
        push_unique_dynamic_lib(&mut libs, "m".to_string());
        push_unique_dynamic_lib(&mut libs, "dl".to_string());
        push_unique_dynamic_lib(&mut libs, "pthread".to_string());
        if matches!(target_arch.as_str(), "mips" | "powerpc") {
            push_unique_dynamic_lib(&mut libs, "atomic".to_string());
        }
    }

    LibraryPaths {
        include_dirs,
        lib_dirs,
        libs,
        sysroot: staging_path,
    }
}

#[cfg(not(feature = "vendored"))]
fn resolve_system() -> LibraryPaths {
    if let Ok(lib) = pkg_config::Config::new().cargo_metadata(false).probe("ucode") {
        let mut include_dirs = lib.include_paths;
        let mut lib_dirs = lib.link_paths;
        let mut libs: Vec<LinkLib> = lib.libs.into_iter().map(LinkLib::Dynamic).collect();
        append_json_c(&mut include_dirs, &mut lib_dirs, &mut libs, None);
        return LibraryPaths {
            include_dirs,
            lib_dirs,
            libs,
            sysroot: None,
        };
    }

    let mut include_dirs = vec![PathBuf::from("/usr/include")];
    let mut lib_dirs = vec![];
    let mut libs = vec![LinkLib::Dynamic("ucode".to_string())];
    append_json_c(&mut include_dirs, &mut lib_dirs, &mut libs, None);
    LibraryPaths {
        include_dirs,
        lib_dirs,
        libs,
        sysroot: None,
    }
}
