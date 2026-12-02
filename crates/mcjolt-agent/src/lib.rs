//! mcjolt-agent — a minimal JVMTI agent that proves it was attached to a live JVM.
//!
//! The JVM loads this library through one of its two *native* routes:
//!
//! * `jcmd <pid> JVMTI.agent_load <absolute path>` → `Agent_OnAttach`
//!   (this is the "inject into a running process" path; it needs no
//!   CreateRemoteThread, no WriteProcessMemory, no hooking)
//! * `java -agentpath:<absolute path>` → `Agent_OnLoad`
//!   (the same library used as a start-up agent)
//!
//! Once called, it sets the system property `mcjolt.agent` and appends a line to
//! `%TEMP%\mcjolt-agent.log` (override with `MCJOLT_LOG`), so both the JVM itself
//! and a test harness can see that the attach really happened.
//!
//! No dependencies: the JNI function tables are declared by index exactly as in
//! jni.h (JDK 21, `JNINativeInterface_` / `JNIInvokeInterface_`).

#![allow(non_snake_case)]

use std::ffi::{c_char, c_void, CStr, CString};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

type Jint = i32;

/// `JNIEnv*` points at a table of function pointers.
#[repr(C)]
pub struct JniEnv {
    functions: *const *const c_void,
}

/// `JavaVM*` points at `JNIInvokeInterface_`.
#[repr(C)]
pub struct JavaVm {
    functions: *const *const c_void,
}

const JNI_OK: Jint = 0;
const JNI_VERSION_1_6: Jint = 0x0001_0006;

// JNIInvokeInterface_ member order: 0..2 reserved, 3 DestroyJavaVM,
// 4 AttachCurrentThread, 5 DetachCurrentThread, 6 GetEnv, 7 AttachAsDaemon.
const VM_GET_ENV: usize = 6;

// JNINativeInterface_ member order (verified against JDK 21 include/jni.h).
const ENV_FIND_CLASS: usize = 6;
const ENV_EXCEPTION_CLEAR: usize = 17;
const ENV_GET_STATIC_METHOD_ID: usize = 113;
const ENV_CALL_STATIC_VOID_METHOD: usize = 141;
const ENV_NEW_STRING_UTF: usize = 167;

type GetEnvFn = unsafe extern "system" fn(*mut JavaVm, *mut *mut c_void, Jint) -> Jint;
type FindClassFn = unsafe extern "system" fn(*mut JniEnv, *const c_char) -> *mut c_void;
type ExceptionClearFn = unsafe extern "system" fn(*mut JniEnv);
type GetStaticMethodIdFn =
    unsafe extern "system" fn(*mut JniEnv, *mut c_void, *const c_char, *const c_char) -> *mut c_void;
type NewStringUtfFn = unsafe extern "system" fn(*mut JniEnv, *const c_char) -> *mut c_void;
type CallStaticVoidFn = unsafe extern "system" fn(
    *mut JniEnv,
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *mut c_void,
);

unsafe fn env_fn<F: Copy>(env: *mut JniEnv, index: usize) -> F {
    let slot = *(*env).functions.add(index);
    std::mem::transmute_copy::<*const c_void, F>(&slot)
}

unsafe fn vm_fn<F: Copy>(vm: *mut JavaVm, index: usize) -> F {
    let slot = *(*vm).functions.add(index);
    std::mem::transmute_copy::<*const c_void, F>(&slot)
}

/// Called by the JVM when the library is attached to a **running** VM
/// (`jcmd <pid> JVMTI.agent_load`, Attach API `loadAgentPath`, JVMTI `loadAgent`).
#[no_mangle]
pub extern "system" fn Agent_OnAttach(
    vm: *mut JavaVm,
    options: *mut c_char,
    _reserved: *mut c_void,
) -> Jint {
    run(vm, options, "Agent_OnAttach")
}

/// Called by the JVM when the library is loaded at start-up
/// (`-agentpath:` / `-agentlib:`).
#[no_mangle]
pub extern "system" fn Agent_OnLoad(
    vm: *mut JavaVm,
    options: *mut c_char,
    _reserved: *mut c_void,
) -> Jint {
    run(vm, options, "Agent_OnLoad")
}

#[no_mangle]
pub extern "system" fn Agent_OnUnload(_vm: *mut JavaVm) {
    write_log("[mcjolt] Agent_OnUnload\n");
}

fn run(vm: *mut JavaVm, options: *mut c_char, phase: &str) -> Jint {
    let opts = if options.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(options) }
            .to_string_lossy()
            .into_owned()
    };

    let mut log = String::new();
    log.push_str(&format!(
        "[mcjolt] {phase} pid={} at {}s\n",
        std::process::id(),
        epoch()
    ));
    log.push_str(&format!("[mcjolt] options={opts:?}\n"));

    let mut raw_env: *mut c_void = std::ptr::null_mut();
    let rc = unsafe { vm_fn::<GetEnvFn>(vm, VM_GET_ENV)(vm, &mut raw_env, JNI_VERSION_1_6) };
    if rc != JNI_OK || raw_env.is_null() {
        log.push_str(&format!("[mcjolt] JavaVM->GetEnv failed, rc={rc}\n"));
        write_log(&log);
        // Never take the game down with us: report success, log the failure.
        return JNI_OK;
    }
    let env = raw_env as *mut JniEnv;

    let value = if opts.is_empty() {
        "attached".to_string()
    } else {
        opts.clone()
    };
    match unsafe { set_system_property(env, "mcjolt.agent", &value) } {
        Ok(()) => {
            log.push_str("[mcjolt] System.setProperty(\"mcjolt.agent\", ...) ok\n");
            log.push_str("[mcjolt] attached: native code now runs inside the target JVM\n");
        }
        Err(err) => log.push_str(&format!("[mcjolt] setProperty failed: {err}\n")),
    }
    write_log(&log);
    JNI_OK
}

unsafe fn set_system_property(env: *mut JniEnv, key: &str, value: &str) -> Result<(), String> {
    let find_class: FindClassFn = env_fn(env, ENV_FIND_CLASS);
    let system = find_class(env, cstr("java/lang/System").as_ptr());
    if system.is_null() {
        clear_exception(env);
        return Err("FindClass(java/lang/System) returned null".into());
    }

    let get_static: GetStaticMethodIdFn = env_fn(env, ENV_GET_STATIC_METHOD_ID);
    let method = get_static(
        env,
        system,
        cstr("setProperty").as_ptr(),
        cstr("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;").as_ptr(),
    );
    if method.is_null() {
        clear_exception(env);
        return Err("GetStaticMethodID(System.setProperty) returned null".into());
    }

    let new_utf: NewStringUtfFn = env_fn(env, ENV_NEW_STRING_UTF);
    let jkey = new_utf(env, cstr(key).as_ptr());
    let jvalue = new_utf(env, cstr(value).as_ptr());
    if jkey.is_null() || jvalue.is_null() {
        clear_exception(env);
        return Err("NewStringUTF returned null".into());
    }

    let call: CallStaticVoidFn = env_fn(env, ENV_CALL_STATIC_VOID_METHOD);
    call(env, system, method, jkey, jvalue);
    clear_exception(env);
    Ok(())
}

unsafe fn clear_exception(env: *mut JniEnv) {
    let clear: ExceptionClearFn = env_fn(env, ENV_EXCEPTION_CLEAR);
    clear(env);
}

fn cstr(s: &str) -> CString {
    CString::new(s)
        .unwrap_or_else(|_| CString::new(s.replace('\0', "")).unwrap_or_default())
}

fn epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn log_path() -> PathBuf {
    match std::env::var_os("MCJOLT_LOG") {
        Some(p) => PathBuf::from(p),
        None => std::env::temp_dir().join("mcjolt-agent.log"),
    }
}

fn write_log(line: &str) {
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path())
    {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}
