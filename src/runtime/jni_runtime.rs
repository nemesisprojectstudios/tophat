// SPDX-License-Identifier: Apache-2.0

#![cfg(target_pointer_width = "64")]

//! Live JNI callback runtime for the safe VM model.
//!
//! Tables, VM storage and per-thread environments have stable addresses for
//! the lifetime of their owning allocation. Registry entries are weak, so an
//! active callback keeps its runtime alive without leaking unused VMs.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::ThreadId;

use super::jni_ffi::{
    invoke_slot, slot, JavaVm, JavaVmAttachArgs, JniEnv, JniInvokeInterface, JniNativeInterface,
    JniNativeMethod,
};
use super::jnivm::{
    is_supported_version, JObjectHandle, JStringHandle, NativeMethod, Vm, JNI_EDETACHED,
    JNI_EINVAL, JNI_ERR, JNI_EVERSION, JNI_OK, JNI_VERSION_1_6,
};

const MAX_CLASS_NAME_BYTES: usize = 4096;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_STRING_UNITS: usize = 16 * 1024 * 1024;
const MAX_NATIVE_METHODS: i32 = 4096;

struct JniShared {
    vm: Mutex<Vm>,
    native_table: JniNativeInterface,
    invoke_table: JniInvokeInterface,
    java_vm: JavaVm,
    environments: Mutex<HashMap<ThreadId, Box<JniEnv>>>,
}

// The allocation is stable after construction; mutexes protect registries and
// each JNI environment is owned by its attaching thread.
unsafe impl Send for JniShared {}
unsafe impl Sync for JniShared {}

type Registry = HashMap<usize, Weak<JniShared>>;
static JAVA_VMS: OnceLock<Mutex<Registry>> = OnceLock::new();
static ENV_VMS: OnceLock<Mutex<Registry>> = OnceLock::new();

fn java_registry() -> &'static Mutex<Registry> {
    JAVA_VMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn env_registry() -> &'static Mutex<Registry> {
    ENV_VMS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_java(shared: &Arc<JniShared>) {
    let key = java_vm_pointer(shared) as usize;
    if let Ok(mut registry) = java_registry().lock() {
        registry.insert(key, Arc::downgrade(shared));
    }
}

fn register_env(shared: &Arc<JniShared>, env: *mut JniEnv) {
    if let Ok(mut registry) = env_registry().lock() {
        registry.insert(env as usize, Arc::downgrade(shared));
    }
}

fn unregister_env(env: *mut JniEnv) {
    if let Ok(mut registry) = env_registry().lock() {
        registry.remove(&(env as usize));
    }
}

fn shared_from_java(vm: *mut JavaVm) -> Option<Arc<JniShared>> {
    if vm.is_null() {
        return None;
    }
    java_registry()
        .lock()
        .ok()?
        .get(&(vm as usize))
        .and_then(Weak::upgrade)
}

fn shared_from_env(env: *mut JniEnv) -> Option<Arc<JniShared>> {
    if env.is_null() {
        return None;
    }
    env_registry()
        .lock()
        .ok()?
        .get(&(env as usize))
        .and_then(Weak::upgrade)
}

fn java_vm_pointer(shared: &JniShared) -> *mut JavaVm {
    &shared.java_vm as *const JavaVm as *mut JavaVm
}

impl Drop for JniShared {
    fn drop(&mut self) {
        let java_key = java_vm_pointer(self) as usize;
        if let Ok(mut registry) = java_registry().lock() {
            registry.remove(&java_key);
        }
        if let Ok(environments) = self.environments.get_mut() {
            for env in environments.values() {
                unregister_env(&**env as *const JniEnv as *mut JniEnv);
            }
        }
    }
}

pub struct JniRuntime {
    shared: Arc<JniShared>,
}

impl JniRuntime {
    pub fn new() -> Result<JniRuntime, String> {
        let mut native_table = JniNativeInterface::stubbed()?;
        install_native_callbacks(&mut native_table)?;
        let mut invoke_table = JniInvokeInterface::zeroed();
        install_invoke_callbacks(&mut invoke_table)?;
        let mut shared = Arc::new(JniShared {
            vm: Mutex::new(Vm::new()),
            native_table,
            invoke_table,
            java_vm: JavaVm {
                functions: std::ptr::null(),
            },
            environments: Mutex::new(HashMap::new()),
        });
        {
            let inner = Arc::get_mut(&mut shared)
                .ok_or_else(|| "cannot initialize JNI runtime pointers".to_string())?;
            let invoke_pointer = &inner.invoke_table as *const JniInvokeInterface;
            inner.java_vm.functions = invoke_pointer;
        }
        register_java(&shared);
        Ok(JniRuntime { shared })
    }

    pub fn java_vm_ptr(&self) -> *mut JavaVm {
        java_vm_pointer(&self.shared)
    }
}

macro_rules! set_function {
    ($table:expr, $slot:expr, $function:expr) => {
        $table.set_slot($slot, $function as *const () as usize)
    };
}

fn install_native_callbacks(table: &mut JniNativeInterface) -> Result<(), String> {
    set_function!(table, slot::GET_VERSION, get_version_ffi)?;
    set_function!(table, slot::FIND_CLASS, find_class_ffi)?;
    set_function!(table, slot::GET_METHOD_ID, get_method_id_ffi)?;
    set_function!(table, slot::GET_STATIC_METHOD_ID, get_static_method_id_ffi)?;
    set_function!(table, slot::REGISTER_NATIVES, register_natives_ffi)?;
    set_function!(table, slot::UNREGISTER_NATIVES, unregister_natives_ffi)?;
    set_function!(table, slot::NEW_STRING, new_string_ffi)?;
    set_function!(table, slot::GET_STRING_LENGTH, get_string_length_ffi)?;
    set_function!(table, slot::GET_STRING_CHARS, get_string_chars_ffi)?;
    set_function!(table, slot::RELEASE_STRING_CHARS, release_string_chars_ffi)?;
    set_function!(table, slot::NEW_STRING_UTF, new_string_utf_ffi)?;
    set_function!(
        table,
        slot::GET_STRING_UTF_LENGTH,
        get_string_utf_length_ffi
    )?;
    set_function!(table, slot::GET_STRING_UTF_CHARS, get_string_utf_chars_ffi)?;
    set_function!(
        table,
        slot::RELEASE_STRING_UTF_CHARS,
        release_string_utf_chars_ffi
    )?;
    set_function!(table, slot::GET_JAVA_VM, get_java_vm_ffi)?;
    set_function!(table, slot::EXCEPTION_OCCURRED, exception_occurred_ffi)?;
    set_function!(table, slot::EXCEPTION_DESCRIBE, exception_describe_ffi)?;
    set_function!(table, slot::EXCEPTION_CLEAR, exception_clear_ffi)?;
    set_function!(table, slot::EXCEPTION_CHECK, exception_check_ffi)?;
    set_function!(table, slot::THROW, throw_ffi)?;
    set_function!(table, slot::THROW_NEW, throw_new_ffi)?;
    set_function!(table, slot::GET_OBJECT_REF_TYPE, get_object_ref_type_ffi)?;
    Ok(())
}

fn install_invoke_callbacks(table: &mut JniInvokeInterface) -> Result<(), String> {
    set_function!(table, invoke_slot::DESTROY_JAVA_VM, destroy_java_vm_ffi)?;
    set_function!(
        table,
        invoke_slot::ATTACH_CURRENT_THREAD,
        attach_current_thread_ffi
    )?;
    set_function!(
        table,
        invoke_slot::DETACH_CURRENT_THREAD,
        detach_current_thread_ffi
    )?;
    set_function!(table, invoke_slot::GET_ENV, get_env_ffi)?;
    set_function!(
        table,
        invoke_slot::ATTACH_CURRENT_THREAD_AS_DAEMON,
        attach_current_thread_ffi
    )?;
    Ok(())
}

unsafe fn read_c_bytes(pointer: *const c_char, maximum: usize) -> Option<Vec<u8>> {
    if pointer.is_null() {
        return None;
    }
    let mut bytes = Vec::new();
    for index in 0..maximum {
        let byte = pointer.add(index).read() as u8;
        if byte == 0 {
            return Some(bytes);
        }
        bytes.push(byte);
    }
    None
}

unsafe fn read_c_string(pointer: *const c_char, maximum: usize) -> Option<String> {
    let bytes = read_c_bytes(pointer, maximum)?;
    let units = super::jni_string::decode_modified_utf8(&bytes);
    Some(String::from_utf16_lossy(&units))
}

unsafe extern "C" fn get_version_ffi(_env: *mut JniEnv) -> i32 {
    JNI_VERSION_1_6
}

unsafe extern "C" fn find_class_ffi(env: *mut JniEnv, name: *const c_char) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Some(name) = read_c_string(name, MAX_CLASS_NAME_BYTES) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.class_handle(&name).get() as *mut c_void
}

unsafe fn resolve_method(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
) -> Option<*mut c_void> {
    let shared = shared_from_env(env)?;
    let class_name = {
        let vm = shared.vm.lock().ok()?;
        vm.class_name(JObjectHandle::from_raw(class as u64))?
            .to_string()
    };
    let name = read_c_string(name, MAX_CLASS_NAME_BYTES)?;
    let signature = read_c_string(signature, MAX_CLASS_NAME_BYTES)?;
    let mut vm = shared.vm.lock().ok()?;
    let id = vm.get_method_id(&class_name, &name, &signature).ok()?;
    Some(id.get() as *mut c_void)
}

unsafe extern "C" fn get_method_id_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
) -> *mut c_void {
    resolve_method(env, class, name, signature).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn get_static_method_id_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
) -> *mut c_void {
    resolve_method(env, class, name, signature).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn register_natives_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    methods: *const JniNativeMethod,
    method_count: i32,
) -> i32 {
    if !(0..=MAX_NATIVE_METHODS).contains(&method_count) {
        return JNI_EINVAL;
    }
    if method_count == 0 {
        return JNI_OK;
    }
    if methods.is_null() {
        return JNI_EINVAL;
    }
    let Some(shared) = shared_from_env(env) else {
        return JNI_EINVAL;
    };
    let class_name = {
        let Ok(vm) = shared.vm.lock() else {
            return JNI_EINVAL;
        };
        let Some(name) = vm.class_name(JObjectHandle::from_raw(class as u64)) else {
            return JNI_EINVAL;
        };
        name.to_string()
    };
    let mut owned = Vec::with_capacity(method_count as usize);
    for method in unsafe { std::slice::from_raw_parts(methods, method_count as usize) } {
        let (Some(name), Some(signature)) = (
            read_c_string(method.name, MAX_CLASS_NAME_BYTES),
            read_c_string(method.signature, MAX_CLASS_NAME_BYTES),
        ) else {
            return JNI_EINVAL;
        };
        owned.push(NativeMethod {
            name,
            signature,
            function: method.function as usize,
        });
    }
    let Ok(mut vm) = shared.vm.lock() else {
        return JNI_EINVAL;
    };
    match vm.register_natives(&class_name, &owned) {
        Ok(()) => JNI_OK,
        Err(code) => code,
    }
}

unsafe extern "C" fn unregister_natives_ffi(env: *mut JniEnv, class: *mut c_void) -> i32 {
    let Some(shared) = shared_from_env(env) else {
        return JNI_EINVAL;
    };
    let class_name = {
        let Ok(vm) = shared.vm.lock() else {
            return JNI_EINVAL;
        };
        let Some(name) = vm.class_name(JObjectHandle::from_raw(class as u64)) else {
            return JNI_EINVAL;
        };
        name.to_string()
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return JNI_EINVAL;
    };
    match vm.unregister_natives(&class_name) {
        Ok(()) => JNI_OK,
        Err(code) => code,
    }
}

unsafe extern "C" fn new_string_utf_ffi(env: *mut JniEnv, utf: *const c_char) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Some(utf) = read_c_bytes(utf, MAX_STRING_BYTES) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.new_string_utf(&utf).get() as *mut c_void
}

unsafe extern "C" fn new_string_ffi(
    env: *mut JniEnv,
    unicode: *const u16,
    length: i32,
) -> *mut c_void {
    if length < 0 || length as usize > MAX_STRING_UNITS || (unicode.is_null() && length != 0) {
        return std::ptr::null_mut();
    }
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let units: &[u16] = if length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(unicode, length as usize) }
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.new_string_utf16(units).get() as *mut c_void
}

unsafe fn with_string<R>(
    env: *mut JniEnv,
    string: *mut c_void,
    callback: impl FnOnce(&super::jnivm::JString) -> R,
) -> Option<R> {
    let shared = shared_from_env(env)?;
    let vm = shared.vm.lock().ok()?;
    let string = vm.string(JStringHandle::from_raw(string as u64))?;
    Some(callback(string))
}

unsafe extern "C" fn get_string_length_ffi(env: *mut JniEnv, string: *mut c_void) -> i32 {
    with_string(env, string, |string| string.len() as i32).unwrap_or(0)
}

unsafe extern "C" fn get_string_utf_length_ffi(env: *mut JniEnv, string: *mut c_void) -> i32 {
    with_string(env, string, |string| string.modified_utf8().len() as i32).unwrap_or(0)
}

unsafe extern "C" fn get_string_chars_ffi(
    env: *mut JniEnv,
    string: *mut c_void,
    is_copy: *mut u8,
) -> *const u16 {
    if !is_copy.is_null() {
        *is_copy = 0;
    }
    with_string(env, string, |string| string.utf16().as_ptr()).unwrap_or(std::ptr::null())
}

unsafe extern "C" fn get_string_utf_chars_ffi(
    env: *mut JniEnv,
    string: *mut c_void,
    is_copy: *mut u8,
) -> *const c_char {
    if !is_copy.is_null() {
        *is_copy = 0;
    }
    with_string(env, string, |string| string.modified_utf8().as_ptr().cast())
        .unwrap_or(std::ptr::null())
}

unsafe extern "C" fn release_string_chars_ffi(
    _env: *mut JniEnv,
    _string: *mut c_void,
    _chars: *const u16,
) {
}

unsafe extern "C" fn release_string_utf_chars_ffi(
    _env: *mut JniEnv,
    _string: *mut c_void,
    _chars: *const c_char,
) {
}

unsafe extern "C" fn get_java_vm_ffi(env: *mut JniEnv, vm_out: *mut *mut JavaVm) -> i32 {
    if vm_out.is_null() {
        return JNI_EINVAL;
    }
    let Some(shared) = shared_from_env(env) else {
        return JNI_EINVAL;
    };
    *vm_out = java_vm_pointer(&shared);
    JNI_OK
}

unsafe extern "C" fn exception_occurred_ffi(_env: *mut JniEnv) -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn exception_describe_ffi(_env: *mut JniEnv) {}

unsafe extern "C" fn exception_clear_ffi(_env: *mut JniEnv) {}

unsafe extern "C" fn exception_check_ffi(_env: *mut JniEnv) -> u8 {
    0
}

unsafe extern "C" fn throw_ffi(_env: *mut JniEnv, _object: *mut c_void) -> i32 {
    JNI_ERR
}

unsafe extern "C" fn throw_new_ffi(
    _env: *mut JniEnv,
    _class: *mut c_void,
    _message: *const c_char,
) -> i32 {
    JNI_ERR
}

unsafe extern "C" fn get_object_ref_type_ffi(_env: *mut JniEnv, object: *mut c_void) -> i32 {
    if object.is_null() {
        0
    } else {
        1
    }
}

unsafe extern "C" fn attach_current_thread_ffi(
    vm: *mut JavaVm,
    environment: *mut *mut c_void,
    args: *mut c_void,
) -> i32 {
    if environment.is_null() {
        return JNI_EINVAL;
    }
    *environment = std::ptr::null_mut();
    if !args.is_null() && !is_supported_version((*args.cast::<JavaVmAttachArgs>()).version) {
        return JNI_EVERSION;
    }
    let Some(shared) = shared_from_java(vm) else {
        return JNI_EINVAL;
    };
    let thread = std::thread::current().id();
    {
        let Ok(mut vm) = shared.vm.lock() else {
            return JNI_EINVAL;
        };
        vm.attach_current_thread(thread);
    }
    let env = {
        let Ok(mut environments) = shared.environments.lock() else {
            return JNI_EINVAL;
        };
        let env = environments.entry(thread).or_insert_with(|| {
            Box::new(JniEnv {
                functions: &shared.native_table,
            })
        });
        &**env as *const JniEnv as *mut JniEnv
    };
    register_env(&shared, env);
    *environment = env.cast();
    JNI_OK
}

unsafe extern "C" fn detach_current_thread_ffi(vm: *mut JavaVm) -> i32 {
    let Some(shared) = shared_from_java(vm) else {
        return JNI_EINVAL;
    };
    let thread = std::thread::current().id();
    {
        let Ok(mut vm) = shared.vm.lock() else {
            return JNI_EINVAL;
        };
        if vm.detach_current_thread(thread).is_err() {
            return JNI_EDETACHED;
        }
    }
    if let Ok(mut environments) = shared.environments.lock() {
        if let Some(env) = environments.remove(&thread) {
            unregister_env(&*env as *const JniEnv as *mut JniEnv);
        }
    }
    JNI_OK
}

unsafe extern "C" fn get_env_ffi(
    vm: *mut JavaVm,
    environment: *mut *mut c_void,
    version: i32,
) -> i32 {
    if environment.is_null() {
        return JNI_EINVAL;
    }
    *environment = std::ptr::null_mut();
    let Some(shared) = shared_from_java(vm) else {
        return JNI_EINVAL;
    };
    let thread = std::thread::current().id();
    {
        let Ok(vm) = shared.vm.lock() else {
            return JNI_EINVAL;
        };
        if let Err(code) = vm.get_env(thread, version) {
            return code;
        }
    }
    let Ok(environments) = shared.environments.lock() else {
        return JNI_EINVAL;
    };
    let Some(env) = environments.get(&thread) else {
        return JNI_EDETACHED;
    };
    *environment = (&**env as *const JniEnv as *mut JniEnv).cast();
    JNI_OK
}

unsafe extern "C" fn destroy_java_vm_ffi(_vm: *mut JavaVm) -> i32 {
    JNI_OK
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    macro_rules! native_call {
        ($runtime:ident, $slot:ident, $ty:ty, $($argument:expr),*) => {{
            let address = $runtime.shared.native_table.slot(slot::$slot).unwrap();
            let function: $ty = unsafe { std::mem::transmute(address) };
            unsafe { function($($argument),*) }
        }};
    }

    macro_rules! invoke_call {
        ($runtime:ident, $slot:ident, $ty:ty, $($argument:expr),*) => {{
            let address = $runtime.shared.invoke_table.slot(invoke_slot::$slot).unwrap();
            let function: $ty = unsafe { std::mem::transmute(address) };
            unsafe { function($($argument),*) }
        }};
    }

    extern "C" fn dummy_native() {}

    #[test]
    fn invocation_class_method_and_string_callbacks_roundtrip() {
        let runtime = JniRuntime::new().unwrap();
        let mut env = std::ptr::null_mut();
        let attached = invoke_call!(
            runtime,
            ATTACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, *mut c_void) -> i32,
            runtime.java_vm_ptr(),
            &mut env,
            std::ptr::null_mut()
        );
        assert_eq!(attached, JNI_OK);
        assert!(!env.is_null());
        let env = env.cast::<JniEnv>();

        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        assert!(!class.is_null());
        let method_name = c"run";
        let signature = c"()V";
        let method = native_call!(
            runtime,
            GET_METHOD_ID,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void,
            env,
            class,
            method_name.as_ptr(),
            signature.as_ptr()
        );
        assert!(!method.is_null());

        let utf = c"hello";
        let string = native_call!(
            runtime,
            NEW_STRING_UTF,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            utf.as_ptr()
        );
        assert!(!string.is_null());
        let length = native_call!(
            runtime,
            GET_STRING_UTF_LENGTH,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i32,
            env,
            string
        );
        assert_eq!(length, 5);
        let chars = native_call!(
            runtime,
            GET_STRING_UTF_CHARS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut u8) -> *const c_char,
            env,
            string,
            std::ptr::null_mut()
        );
        assert_eq!(unsafe { CStr::from_ptr(chars) }.to_bytes(), b"hello");

        let detached = invoke_call!(
            runtime,
            DETACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm) -> i32,
            runtime.java_vm_ptr()
        );
        assert_eq!(detached, JNI_OK);
        let mut after_detach = std::ptr::null_mut();
        let get_env = invoke_call!(
            runtime,
            GET_ENV,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, i32) -> i32,
            runtime.java_vm_ptr(),
            &mut after_detach,
            JNI_VERSION_1_6
        );
        assert_eq!(get_env, JNI_EDETACHED);
    }

    #[test]
    fn native_registration_callback_stores_function_address() {
        let runtime = JniRuntime::new().unwrap();
        let mut env = std::ptr::null_mut();
        invoke_call!(
            runtime,
            ATTACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, *mut c_void) -> i32,
            runtime.java_vm_ptr(),
            &mut env,
            std::ptr::null_mut()
        );
        let env = env.cast::<JniEnv>();
        let class_name = c"example/Native";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let name = c"run";
        let signature = c"()V";
        let method = JniNativeMethod {
            name: name.as_ptr() as *mut c_char,
            signature: signature.as_ptr() as *mut c_char,
            function: dummy_native as *const () as *mut c_void,
        };
        let result = native_call!(
            runtime,
            REGISTER_NATIVES,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *const JniNativeMethod, i32) -> i32,
            env,
            class,
            &method,
            1
        );
        assert_eq!(result, JNI_OK);
        let vm = runtime.shared.vm.lock().unwrap();
        assert_eq!(
            vm.native_method("example/Native", "run", "()V")
                .unwrap()
                .function,
            dummy_native as *const () as usize
        );
    }

    #[test]
    fn callbacks_validate_arguments_and_decode_modified_utf8_names() {
        let runtime = JniRuntime::new().unwrap();
        let mut env = std::ptr::null_mut();
        invoke_call!(
            runtime,
            ATTACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, *mut c_void) -> i32,
            runtime.java_vm_ptr(),
            &mut env,
            std::ptr::null_mut()
        );
        let env = env.cast::<JniEnv>();

        let invalid = native_call!(
            runtime,
            REGISTER_NATIVES,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *const JniNativeMethod, i32) -> i32,
            env,
            std::ptr::null_mut(),
            std::ptr::null(),
            1
        );
        assert_eq!(invalid, JNI_EINVAL);
        let empty = native_call!(
            runtime,
            REGISTER_NATIVES,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *const JniNativeMethod, i32) -> i32,
            env,
            std::ptr::null_mut(),
            std::ptr::null(),
            0
        );
        assert_eq!(empty, JNI_OK);

        let mut invalid_args = JavaVmAttachArgs {
            version: 0,
            name: std::ptr::null_mut(),
            group: std::ptr::null_mut(),
        };
        let mut invalid_attach_env = std::ptr::null_mut();
        let invalid_attach = invoke_call!(
            runtime,
            ATTACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, *mut c_void) -> i32,
            runtime.java_vm_ptr(),
            &mut invalid_attach_env,
            (&mut invalid_args as *mut JavaVmAttachArgs).cast()
        );
        assert_eq!(invalid_attach, JNI_EVERSION);
        assert!(invalid_attach_env.is_null());

        let mut modified_name = b"example/".to_vec();
        modified_name.extend_from_slice(&[0xed, 0xa0, 0xbd, 0xed, 0xb8, 0x80, 0]);
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            modified_name.as_ptr().cast()
        );
        assert!(!class.is_null());
        assert_eq!(
            runtime
                .shared
                .vm
                .lock()
                .unwrap()
                .class_name(JObjectHandle::from_raw(class as u64)),
            Some("example/😀")
        );

        let mut after_error = env.cast();
        let get_env = invoke_call!(
            runtime,
            GET_ENV,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, i32) -> i32,
            runtime.java_vm_ptr(),
            &mut after_error,
            0
        );
        assert_eq!(get_env, JNI_EVERSION);
        assert!(after_error.is_null());
    }

    #[test]
    fn dropping_runtime_unregisters_ffi_handles() {
        let runtime = JniRuntime::new().unwrap();
        let vm = runtime.java_vm_ptr();
        let mut env = std::ptr::null_mut();
        invoke_call!(
            runtime,
            ATTACH_CURRENT_THREAD,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, *mut c_void) -> i32,
            vm,
            &mut env,
            std::ptr::null_mut()
        );
        drop(runtime);
        assert!(shared_from_java(vm).is_none());
        assert!(shared_from_env(env.cast()).is_none());
    }
}
