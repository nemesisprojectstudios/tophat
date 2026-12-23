// SPDX-License-Identifier: Apache-2.0

#![cfg(target_pointer_width = "64")]

//! Live JNI callback runtime for the safe VM model.
//!
//! Tables, VM storage and per-thread environments have stable addresses for
//! the lifetime of their owning allocation. Registry entries are weak, so an
//! active callback keeps its runtime alive without leaking unused VMs.

use std::cell::{Cell, UnsafeCell};
use std::collections::HashMap;
use std::ffi::{c_void, VaList};
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::ThreadId;

use super::jni_ffi::{
    invoke_slot, slot, JValue, JavaVm, JavaVmAttachArgs, JniEnv, JniInvokeInterface,
    JniNativeInterface, JniNativeMethod,
};
use super::jnivm::{
    is_supported_version, Array, FieldValue, JFieldId, JMethodId, JObjectHandle, NativeMethod,
    ReferenceKind, ResolvedHandle, Vm, JNI_EDETACHED, JNI_EINVAL, JNI_ERR, JNI_EVERSION, JNI_OK,
    JNI_VERSION_1_6,
};

const MAX_CLASS_NAME_BYTES: usize = 4096;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_STRING_UNITS: usize = 16 * 1024 * 1024;
const MAX_NATIVE_METHODS: i32 = 4096;
const MAX_ARRAY_ELEMENTS: usize = 16 * 1024 * 1024;

pub type MethodHandler =
    unsafe extern "C" fn(env: *mut JniEnv, receiver: *mut c_void, args: *const JValue) -> JValue;

struct JniShared {
    vm: Mutex<Vm>,
    /// Roblox asks after every call, from many threads at once.
    exception_flag: Arc<AtomicBool>,
    native_table: JniNativeInterface,
    invoke_table: JniInvokeInterface,
    java_vm: UnsafeCell<JavaVm>,
    environments: Mutex<HashMap<ThreadId, Box<JniEnv>>>,
    /// By class, method and whether it is static. Classes share the method's
    /// number if name and signature are the same.
    method_handlers: Mutex<HashMap<(u64, u64, bool), MethodHandler>>,
    direct_buffers: Mutex<HashMap<usize, i64>>,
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
        ENV_GENERATION.fetch_add(1, Ordering::Release);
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

#[derive(Clone, Copy)]
struct CachedEnv {
    env: usize,
    generation: u64,
    shared: *const JniShared,
}

// Bumped on every unregistration, so no thread keeps using a stale entry.
static ENV_GENERATION: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static CACHED_ENV: Cell<CachedEnv> = const { Cell::new(CachedEnv {
        env: 0,
        generation: 0,
        shared: std::ptr::null(),
    }) };
}

/// Every JNI call starts here, so the common case takes no lock and touches no
/// shared reference count. The result is valid for the current JNI call: a VM
/// must not be dropped while a thread is still calling into it.
fn shared_from_env<'call>(env: *mut JniEnv) -> Option<&'call JniShared> {
    if env.is_null() {
        return None;
    }
    let generation = ENV_GENERATION.load(Ordering::Acquire);
    let cached = CACHED_ENV.get();
    if cached.env == env as usize && cached.generation == generation {
        return Some(unsafe { &*cached.shared });
    }
    let shared = env_registry()
        .lock()
        .ok()?
        .get(&(env as usize))
        .and_then(Weak::upgrade)?;
    let shared = Arc::as_ptr(&shared);
    CACHED_ENV.set(CachedEnv {
        env: env as usize,
        generation,
        shared,
    });
    Some(unsafe { &*shared })
}

fn java_vm_pointer(shared: &JniShared) -> *mut JavaVm {
    shared.java_vm.get()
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

#[derive(Clone)]
pub struct JniRuntime {
    shared: Arc<JniShared>,
}

impl JniRuntime {
    pub fn new() -> Result<JniRuntime, String> {
        let mut native_table = JniNativeInterface::stubbed()?;
        install_native_callbacks(&mut native_table)?;
        let mut invoke_table = JniInvokeInterface::zeroed();
        install_invoke_callbacks(&mut invoke_table)?;
        let mut vm = Vm::new();
        super::jni_roblox_graph::ensure_android_object_graph(&mut vm)?;
        let mut shared = Arc::new(JniShared {
            exception_flag: vm.exception_flag(),
            vm: Mutex::new(vm),
            native_table,
            invoke_table,
            java_vm: UnsafeCell::new(JavaVm {
                functions: std::ptr::null(),
            }),
            environments: Mutex::new(HashMap::new()),
            method_handlers: Mutex::new(HashMap::new()),
            direct_buffers: Mutex::new(HashMap::new()),
        });
        {
            let inner = Arc::get_mut(&mut shared)
                .ok_or_else(|| "cannot initialize JNI runtime pointers".to_string())?;
            let invoke_pointer = &inner.invoke_table as *const JniInvokeInterface;
            unsafe {
                (*inner.java_vm.get()).functions = invoke_pointer;
            }
        }
        register_java(&shared);
        Ok(JniRuntime { shared })
    }

    pub fn java_vm_ptr(&self) -> *mut JavaVm {
        java_vm_pointer(&self.shared)
    }

    pub fn native_table_ptr(&self) -> *const JniNativeInterface {
        &self.shared.native_table
    }

    pub fn invoke_table_ptr(&self) -> *const JniInvokeInterface {
        &self.shared.invoke_table
    }

    pub fn current_environment(&self) -> Option<*mut JniEnv> {
        let thread = std::thread::current().id();
        let environments = self.shared.environments.lock().ok()?;
        environments
            .get(&thread)
            .map(|env| &**env as *const JniEnv as *mut JniEnv)
    }

    pub fn attach_current_thread(&self) -> Result<*mut JniEnv, String> {
        attach_shared(&self.shared)
    }

    pub fn detach_current_thread(&self) -> Result<(), String> {
        let result = unsafe { detach_current_thread_ffi(self.java_vm_ptr()) };
        if result == JNI_OK {
            Ok(())
        } else {
            Err(format!("JNI DetachCurrentThread failed: {result}"))
        }
    }

    pub fn class_handle(&self, name: &str) -> Result<JObjectHandle, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        Ok(vm.class_handle(name))
    }

    pub fn new_string_utf(&self, value: &str) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        Ok(vm.new_string_utf(value.as_bytes()).get() as *mut c_void)
    }

    /// A Java string with the exact UTF-16 text, unlike modified UTF-8.
    pub fn new_string(&self, value: &str) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        let units: Vec<u16> = value.encode_utf16().collect();
        Ok(vm.new_string_utf16(&units).get() as *mut c_void)
    }

    /// The text of a Java string.
    pub fn string(&self, raw: *mut c_void) -> Option<String> {
        let vm = self.shared.vm.lock().ok()?;
        match vm.resolve_handle(raw as u64)? {
            ResolvedHandle::String(string) => Some(vm.string(string)?.utf8()),
            _ => None,
        }
    }

    /// Reads and frees the `NativeTextBoxInfo` Roblox returned.
    #[cfg(target_os = "linux")]
    pub fn take_text_box(&self, info: *mut c_void) -> Option<super::text_editor::TextBox> {
        if info.is_null() {
            return None;
        }
        let mut vm = self.shared.vm.lock().ok()?;
        let text_box = super::jni_text_box::described(&vm, info as u64);
        vm.discard_object(info as u64);
        Some(text_box)
    }

    /// Frees arguments of a call that has returned.
    pub fn release_arguments(&self, arguments: &[*mut c_void]) {
        if let Ok(mut vm) = self.shared.vm.lock() {
            for argument in arguments {
                vm.release_argument(*argument as u64);
            }
        }
    }

    /// See [`Vm::usage`].
    pub fn usage(&self) -> (usize, usize, usize) {
        self.shared.vm.lock().map_or((0, 0, 0), |vm| vm.usage())
    }

    pub fn string_array(&self, raw: *mut c_void) -> Vec<String> {
        let Ok(vm) = self.shared.vm.lock() else {
            return Vec::new();
        };
        let length = vm.array(raw as u64).map_or(0, Array::len);
        (0..length)
            .filter_map(|index| vm.object_array_element(raw as u64, index))
            .filter_map(|element| match vm.resolve_handle(element)? {
                ResolvedHandle::String(string) => Some(vm.string(string)?.utf8()),
                _ => None,
            })
            .collect()
    }

    /// Copies the first bytes of a Java array, or returns false if it is shorter.
    pub fn copy_bytes(&self, raw: *mut c_void, size: usize, copy: &mut Vec<i8>) -> bool {
        copy.clear();
        let Ok(vm) = self.shared.vm.lock() else {
            return false;
        };
        let Some(Array::Byte(bytes)) = vm.array(raw as u64) else {
            return false;
        };
        let Some(bytes) = bytes.get(..size) else {
            return false;
        };
        copy.extend_from_slice(bytes);
        !copy.is_empty()
    }

    pub fn int_field(&self, object: *mut c_void, name: &str) -> Option<i32> {
        let vm = self.shared.vm.lock().ok()?;
        match vm.instance_field_named(object as u64, name)? {
            FieldValue::Int(value) => Some(value),
            _ => None,
        }
    }

    /// The function Roblox registered for a Java method.
    pub fn native_method(&self, class_name: &str, name: &str, signature: &str) -> Option<usize> {
        let vm = self.shared.vm.lock().ok()?;
        vm.native_method(class_name, name, signature)
            .map(|method| method.function)
            .filter(|function| *function != 0)
    }

    pub fn direct_buffer(&self, address: *mut c_void, size: usize) -> Option<*mut c_void> {
        let mut buffers = self.shared.direct_buffers.lock().ok()?;
        buffers.insert(address as usize, size as i64);
        Some(address)
    }

    pub fn set_field(
        &self,
        object: *mut c_void,
        class_name: &str,
        name: &str,
        value: FieldValue,
    ) -> Result<(), String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        vm.set_instance_field_named(object as u64, class_name, name, value)
            .map_err(|code| format!("cannot set {class_name}.{name}: {code}"))
    }

    /// Clears a pending exception and returns whether there was one.
    pub fn take_exception(&self) -> bool {
        self.shared.vm.lock().is_ok_and(|mut vm| {
            let pending = vm.has_exception();
            vm.clear_exception();
            pending
        })
    }

    pub fn allocate_object(&self, class_name: &str) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        let class = vm.class_handle(class_name);
        vm.allocate_object(class)
            .map(|object| object.get() as *mut c_void)
            .map_err(|code| format!("cannot allocate {class_name}: {code}"))
    }

    pub fn app_bridge_init_params(
        &self,
        client_settings: &str,
        fast_flags: &str,
        app_params: &str,
        asset_path: &str,
        headless: bool,
    ) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        super::jni_roblox_graph::ensure_app_bridge_init_params(
            &mut vm,
            client_settings,
            fast_flags,
            app_params,
            asset_path,
            headless,
        )
        .map(|object| object.get() as *mut c_void)
    }

    pub fn start_app_params(
        &self,
        app_params: &str,
        asset_path: &str,
        headless: bool,
    ) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        super::jni_roblox_graph::ensure_start_app_params(&mut vm, app_params, asset_path, headless)
            .map(|object| object.get() as *mut c_void)
    }

    pub fn platform_params(&self, asset_path: &str, headless: bool) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        super::jni_roblox_graph::ensure_platform_params(&mut vm, asset_path, headless)
            .map(|object| object.get() as *mut c_void)
    }

    pub fn device_params(&self) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        super::jni_roblox_graph::ensure_device_params(&mut vm)
            .map(|object| object.get() as *mut c_void)
    }

    pub fn singleton_object(&self, class_name: &str) -> Result<*mut c_void, String> {
        let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        vm.singleton_object(class_name)
            .map(|object| object.get() as *mut c_void)
            .ok_or_else(|| format!("cannot allocate {class_name}"))
    }

    pub fn has_exception(&self) -> Result<bool, String> {
        let vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        Ok(vm.has_exception())
    }

    pub fn restore_functions(&self) -> Result<(), String> {
        restore_shared(&self.shared)
    }

    pub fn register_method_handler(
        &self,
        class_name: &str,
        name: &str,
        signature: &str,
        is_static: bool,
        handler: MethodHandler,
    ) -> Result<(), String> {
        let (class, method) = {
            let mut vm = self.shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
            let class = vm.class_handle(class_name);
            let method = vm
                .get_method_id(class_name, name, signature)
                .map_err(|code| format!("cannot register JNI method: {code}"))?;
            (class, method)
        };
        self.shared
            .method_handlers
            .lock()
            .map_err(|_| "JNI method handler lock failed")?
            .insert((class.get(), method.get(), is_static), handler);
        Ok(())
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
    install_object_callbacks(table)?;
    install_method_callbacks(table)?;
    install_misc_callbacks(table)?;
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

fn class_handle(vm: &Vm, raw: u64) -> Option<JObjectHandle> {
    match vm.resolve_handle(raw)? {
        ResolvedHandle::Class(class) => Some(class),
        _ => None,
    }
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
        let class = class_handle(&vm, class as u64)?;
        vm.class_name(class)?.to_string()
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
        let Some(class) = class_handle(&vm, class as u64) else {
            return JNI_EINVAL;
        };
        let Some(name) = vm.class_name(class) else {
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
        let Some(class) = class_handle(&vm, class as u64) else {
            return JNI_EINVAL;
        };
        let Some(name) = vm.class_name(class) else {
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
    let ResolvedHandle::String(handle) = vm.resolve_handle(string as u64)? else {
        return None;
    };
    let string = vm.string(handle)?;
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
    *vm_out = java_vm_pointer(shared);
    JNI_OK
}

unsafe extern "C" fn exception_occurred_ffi(env: *mut JniEnv) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.exception_occurred()
        .map(|handle| handle.get() as *mut c_void)
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn exception_describe_ffi(_env: *mut JniEnv) {}

unsafe extern "C" fn exception_clear_ffi(env: *mut JniEnv) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            vm.clear_exception();
        }
    }
}

unsafe extern "C" fn exception_check_ffi(env: *mut JniEnv) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let is_pending = shared.exception_flag.load(Ordering::Acquire)
        && shared.vm.lock().is_ok_and(|vm| vm.has_exception());
    u8::from(is_pending)
}

unsafe extern "C" fn throw_ffi(env: *mut JniEnv, object: *mut c_void) -> i32 {
    let Some(shared) = shared_from_env(env) else {
        return JNI_EINVAL;
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return JNI_EINVAL;
    };
    match vm.throw(object as u64) {
        Ok(()) => JNI_OK,
        Err(_) => JNI_ERR,
    }
}

unsafe extern "C" fn throw_new_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    _message: *const c_char,
) -> i32 {
    let Some(shared) = shared_from_env(env) else {
        return JNI_EINVAL;
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return JNI_EINVAL;
    };
    vm.throw_new(class as u64)
        .map(|_| JNI_OK)
        .unwrap_or(JNI_ERR)
}

unsafe extern "C" fn get_object_ref_type_ffi(env: *mut JniEnv, object: *mut c_void) -> i32 {
    if object.is_null() {
        return 0;
    }
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    match vm.reference_kind(object as u64) {
        Some(ReferenceKind::Local) => 1,
        Some(ReferenceKind::Global) => 2,
        Some(ReferenceKind::WeakGlobal) => 3,
        None => 0,
    }
}

fn make_reference_ffi(env: *mut JniEnv, object: *mut c_void, kind: ReferenceKind) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.make_reference(object as u64, kind)
        .map(|handle| handle.get() as *mut c_void)
        .unwrap_or(std::ptr::null_mut())
}

fn delete_reference_ffi(env: *mut JniEnv, reference: *mut c_void, kind: ReferenceKind) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            vm.delete_reference(reference as u64, kind);
        }
    }
}

unsafe extern "C" fn new_global_ref_ffi(env: *mut JniEnv, object: *mut c_void) -> *mut c_void {
    make_reference_ffi(env, object, ReferenceKind::Global)
}

unsafe extern "C" fn new_local_ref_ffi(env: *mut JniEnv, object: *mut c_void) -> *mut c_void {
    make_reference_ffi(env, object, ReferenceKind::Local)
}

unsafe extern "C" fn new_weak_global_ref_ffi(env: *mut JniEnv, object: *mut c_void) -> *mut c_void {
    make_reference_ffi(env, object, ReferenceKind::WeakGlobal)
}

unsafe extern "C" fn delete_global_ref_ffi(env: *mut JniEnv, reference: *mut c_void) {
    delete_reference_ffi(env, reference, ReferenceKind::Global);
}

unsafe extern "C" fn delete_local_ref_ffi(env: *mut JniEnv, reference: *mut c_void) {
    delete_reference_ffi(env, reference, ReferenceKind::Local);
}

unsafe extern "C" fn delete_weak_global_ref_ffi(env: *mut JniEnv, reference: *mut c_void) {
    delete_reference_ffi(env, reference, ReferenceKind::WeakGlobal);
}

unsafe extern "C" fn is_same_object_ffi(
    env: *mut JniEnv,
    first: *mut c_void,
    second: *mut c_void,
) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    u8::from(vm.is_same_object(first as u64, second as u64))
}

unsafe extern "C" fn ensure_local_capacity_ffi(_env: *mut JniEnv, capacity: i32) -> i32 {
    if capacity < 0 {
        JNI_EINVAL
    } else {
        JNI_OK
    }
}

unsafe extern "C" fn alloc_object_ffi(env: *mut JniEnv, class: *mut c_void) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    let Some(class) = class_handle(&vm, class as u64) else {
        return std::ptr::null_mut();
    };
    vm.allocate_object(class)
        .map(|handle| handle.get() as *mut c_void)
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn get_object_class_ffi(env: *mut JniEnv, object: *mut c_void) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    if let Some(ResolvedHandle::String(_)) = vm.resolve_handle(object as u64) {
        return vm.class_handle(STRING_CLASS).get() as *mut c_void;
    }
    vm.object_class(object as u64)
        .map(|handle| handle.get() as *mut c_void)
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn is_instance_of_ffi(
    env: *mut JniEnv,
    object: *mut c_void,
    class: *mut c_void,
) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    let Some(class) = class_handle(&vm, class as u64) else {
        return 0;
    };
    u8::from(vm.is_instance_of(object as u64, class))
}

unsafe extern "C" fn is_assignable_from_ffi(
    env: *mut JniEnv,
    sub: *mut c_void,
    sup: *mut c_void,
) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    let (Some(sub), Some(sup)) = (class_handle(&vm, sub as u64), class_handle(&vm, sup as u64))
    else {
        return 0;
    };
    u8::from(vm.is_assignable_from(sub, sup))
}

unsafe fn field_id_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
    is_static: bool,
) -> Option<*mut c_void> {
    let shared = shared_from_env(env)?;
    let class_name = {
        let vm = shared.vm.lock().ok()?;
        let class = class_handle(&vm, class as u64)?;
        vm.class_name(class)?.to_string()
    };
    let name = read_c_string(name, MAX_CLASS_NAME_BYTES)?;
    let signature = read_c_string(signature, MAX_CLASS_NAME_BYTES)?;
    let mut vm = shared.vm.lock().ok()?;
    vm.field_id(&class_name, &name, &signature, is_static)
        .ok()
        .map(|handle| handle.get() as *mut c_void)
}

unsafe extern "C" fn get_field_id_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
) -> *mut c_void {
    field_id_ffi(env, class, name, signature, false).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn get_static_field_id_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    name: *const c_char,
    signature: *const c_char,
) -> *mut c_void {
    field_id_ffi(env, class, name, signature, true).unwrap_or(std::ptr::null_mut())
}

macro_rules! primitive_fields {
    ($get:ident, $set:ident, $get_static:ident, $set_static:ident, $variant:ident, $ty:ty) => {
        unsafe extern "C" fn $get(
            env: *mut JniEnv,
            object: *mut c_void,
            field: *mut c_void,
        ) -> $ty {
            let Some(shared) = shared_from_env(env) else {
                return Default::default();
            };
            let Ok(vm) = shared.vm.lock() else {
                return Default::default();
            };
            match vm.instance_field(object as u64, JFieldId::from_raw(field as u64)) {
                Some(FieldValue::$variant(value)) => value,
                _ => Default::default(),
            }
        }

        unsafe extern "C" fn $set(
            env: *mut JniEnv,
            object: *mut c_void,
            field: *mut c_void,
            value: $ty,
        ) {
            if let Some(shared) = shared_from_env(env) {
                if let Ok(mut vm) = shared.vm.lock() {
                    let _ = vm.set_instance_field(
                        object as u64,
                        JFieldId::from_raw(field as u64),
                        FieldValue::$variant(value),
                    );
                }
            }
        }

        unsafe extern "C" fn $get_static(
            env: *mut JniEnv,
            class: *mut c_void,
            field: *mut c_void,
        ) -> $ty {
            let Some(shared) = shared_from_env(env) else {
                return Default::default();
            };
            let Ok(vm) = shared.vm.lock() else {
                return Default::default();
            };
            match vm.static_field(class as u64, JFieldId::from_raw(field as u64)) {
                Some(FieldValue::$variant(value)) => value,
                _ => Default::default(),
            }
        }

        unsafe extern "C" fn $set_static(
            env: *mut JniEnv,
            class: *mut c_void,
            field: *mut c_void,
            value: $ty,
        ) {
            if let Some(shared) = shared_from_env(env) {
                if let Ok(mut vm) = shared.vm.lock() {
                    let _ = vm.set_static_field(
                        class as u64,
                        JFieldId::from_raw(field as u64),
                        FieldValue::$variant(value),
                    );
                }
            }
        }
    };
}

primitive_fields!(
    get_byte_field_ffi,
    set_byte_field_ffi,
    get_static_byte_field_ffi,
    set_static_byte_field_ffi,
    Byte,
    i8
);
primitive_fields!(
    get_char_field_ffi,
    set_char_field_ffi,
    get_static_char_field_ffi,
    set_static_char_field_ffi,
    Char,
    u16
);
primitive_fields!(
    get_short_field_ffi,
    set_short_field_ffi,
    get_static_short_field_ffi,
    set_static_short_field_ffi,
    Short,
    i16
);
primitive_fields!(
    get_int_field_ffi,
    set_int_field_ffi,
    get_static_int_field_ffi,
    set_static_int_field_ffi,
    Int,
    i32
);
primitive_fields!(
    get_long_field_ffi,
    set_long_field_ffi,
    get_static_long_field_ffi,
    set_static_long_field_ffi,
    Long,
    i64
);
primitive_fields!(
    get_float_field_ffi,
    set_float_field_ffi,
    get_static_float_field_ffi,
    set_static_float_field_ffi,
    Float,
    f32
);
primitive_fields!(
    get_double_field_ffi,
    set_double_field_ffi,
    get_static_double_field_ffi,
    set_static_double_field_ffi,
    Double,
    f64
);

unsafe extern "C" fn get_boolean_field_ffi(
    env: *mut JniEnv,
    object: *mut c_void,
    field: *mut c_void,
) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    match vm.instance_field(object as u64, JFieldId::from_raw(field as u64)) {
        Some(FieldValue::Boolean(value)) => u8::from(value),
        _ => 0,
    }
}

unsafe extern "C" fn set_boolean_field_ffi(
    env: *mut JniEnv,
    object: *mut c_void,
    field: *mut c_void,
    value: u8,
) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            let _ = vm.set_instance_field(
                object as u64,
                JFieldId::from_raw(field as u64),
                FieldValue::Boolean(value != 0),
            );
        }
    }
}

unsafe extern "C" fn get_static_boolean_field_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    field: *mut c_void,
) -> u8 {
    let Some(shared) = shared_from_env(env) else {
        return 0;
    };
    let Ok(vm) = shared.vm.lock() else {
        return 0;
    };
    match vm.static_field(class as u64, JFieldId::from_raw(field as u64)) {
        Some(FieldValue::Boolean(value)) => u8::from(value),
        _ => 0,
    }
}

unsafe extern "C" fn set_static_boolean_field_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    field: *mut c_void,
    value: u8,
) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            let _ = vm.set_static_field(
                class as u64,
                JFieldId::from_raw(field as u64),
                FieldValue::Boolean(value != 0),
            );
        }
    }
}

unsafe extern "C" fn get_object_field_ffi(
    env: *mut JniEnv,
    object: *mut c_void,
    field: *mut c_void,
) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    match vm.instance_field(object as u64, JFieldId::from_raw(field as u64)) {
        Some(FieldValue::Object(value)) => value as *mut c_void,
        _ => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn set_object_field_ffi(
    env: *mut JniEnv,
    object: *mut c_void,
    field: *mut c_void,
    value: *mut c_void,
) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            let _ = vm.set_instance_field(
                object as u64,
                JFieldId::from_raw(field as u64),
                FieldValue::Object(value as u64),
            );
        }
    }
}

unsafe extern "C" fn get_static_object_field_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    field: *mut c_void,
) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    match vm.static_field(class as u64, JFieldId::from_raw(field as u64)) {
        Some(FieldValue::Object(value)) => value as *mut c_void,
        _ => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn set_static_object_field_ffi(
    env: *mut JniEnv,
    class: *mut c_void,
    field: *mut c_void,
    value: *mut c_void,
) {
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            let _ = vm.set_static_field(
                class as u64,
                JFieldId::from_raw(field as u64),
                FieldValue::Object(value as u64),
            );
        }
    }
}

unsafe extern "C" fn get_string_region_ffi(
    env: *mut JniEnv,
    string: *mut c_void,
    start: i32,
    length: i32,
    buffer: *mut u16,
) {
    if start < 0 || length < 0 || buffer.is_null() {
        return;
    }
    let _ = with_string(env, string, |string| {
        let region = string.utf16_region(start as usize, length as usize);
        if !region.is_empty() {
            unsafe {
                std::ptr::copy_nonoverlapping(region.as_ptr(), buffer, region.len());
            }
        }
    });
}

unsafe extern "C" fn get_string_utf_region_ffi(
    env: *mut JniEnv,
    string: *mut c_void,
    start: i32,
    length: i32,
    buffer: *mut c_char,
) {
    if start < 0 || length < 0 || buffer.is_null() {
        return;
    }
    let _ = with_string(env, string, |string| {
        let region = string.modified_utf8_region(start as usize, length as usize);
        unsafe {
            std::ptr::copy_nonoverlapping(region.as_ptr(), buffer.cast(), region.len());
        }
    });
}

fn checked_array_length(length: i32) -> Option<usize> {
    if length < 0 || length as usize > MAX_ARRAY_ELEMENTS {
        None
    } else {
        Some(length as usize)
    }
}

fn with_array<R>(env: *mut JniEnv, raw: u64, callback: impl FnOnce(&Array) -> R) -> Option<R> {
    let shared = shared_from_env(env)?;
    let vm = shared.vm.lock().ok()?;
    Some(callback(vm.array(raw)?))
}

fn with_array_mut<R>(
    env: *mut JniEnv,
    raw: u64,
    callback: impl FnOnce(&mut Array) -> R,
) -> Option<R> {
    let shared = shared_from_env(env)?;
    let mut vm = shared.vm.lock().ok()?;
    Some(callback(vm.array_mut(raw)?))
}

macro_rules! array_constructors {
    ($name:ident, $variant:ident) => {
        unsafe extern "C" fn $name(env: *mut JniEnv, length: i32) -> *mut c_void {
            let Some(length) = checked_array_length(length) else {
                return std::ptr::null_mut();
            };
            let Some(shared) = shared_from_env(env) else {
                return std::ptr::null_mut();
            };
            let Ok(mut vm) = shared.vm.lock() else {
                return std::ptr::null_mut();
            };
            vm.new_array(Array::$variant(vec![Default::default(); length]))
                .get() as *mut c_void
        }
    };
}

array_constructors!(new_boolean_array_ffi, Boolean);
array_constructors!(new_byte_array_ffi, Byte);
array_constructors!(new_char_array_ffi, Char);
array_constructors!(new_short_array_ffi, Short);
array_constructors!(new_int_array_ffi, Int);
array_constructors!(new_long_array_ffi, Long);
array_constructors!(new_float_array_ffi, Float);
array_constructors!(new_double_array_ffi, Double);

unsafe extern "C" fn new_object_array_ffi(
    env: *mut JniEnv,
    length: i32,
    class: *mut c_void,
    initial: *mut c_void,
) -> *mut c_void {
    let Some(length) = checked_array_length(length) else {
        return std::ptr::null_mut();
    };
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    if class_handle(&vm, class as u64).is_none()
        || (initial as u64 != 0 && vm.resolve_handle(initial as u64).is_none())
    {
        return std::ptr::null_mut();
    }
    vm.new_array(Array::Object(vec![initial as u64; length]))
        .get() as *mut c_void
}

unsafe extern "C" fn get_array_length_ffi(env: *mut JniEnv, array: *mut c_void) -> i32 {
    with_array(env, array as u64, |array| array.len() as i32).unwrap_or(0)
}

unsafe extern "C" fn get_object_array_element_ffi(
    env: *mut JniEnv,
    array: *mut c_void,
    index: i32,
) -> *mut c_void {
    if index < 0 {
        return std::ptr::null_mut();
    }
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.object_array_element(array as u64, index as usize)
        .map(|value| value as *mut c_void)
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn set_object_array_element_ffi(
    env: *mut JniEnv,
    array: *mut c_void,
    index: i32,
    value: *mut c_void,
) {
    if index < 0 {
        return;
    }
    if let Some(shared) = shared_from_env(env) {
        if let Ok(mut vm) = shared.vm.lock() {
            let _ = vm.set_object_array_element(array as u64, index as usize, value as u64);
        }
    }
}

macro_rules! primitive_arrays {
    ($get:ident, $release:ident, $get_region:ident, $set_region:ident, $variant:ident, $ty:ty) => {
        unsafe extern "C" fn $get(
            env: *mut JniEnv,
            array: *mut c_void,
            is_copy: *mut u8,
        ) -> *mut $ty {
            if !is_copy.is_null() {
                *is_copy = 0;
            }
            with_array(env, array as u64, |array| match array {
                Array::$variant(values) => values.as_ptr() as *mut $ty,
                _ => std::ptr::null_mut(),
            })
            .unwrap_or(std::ptr::null_mut())
        }

        unsafe extern "C" fn $release(
            _env: *mut JniEnv,
            _array: *mut c_void,
            _elements: *mut $ty,
            _mode: i32,
        ) {
        }

        unsafe extern "C" fn $get_region(
            env: *mut JniEnv,
            array: *mut c_void,
            start: i32,
            length: i32,
            buffer: *mut $ty,
        ) {
            if start < 0 || length < 0 || buffer.is_null() {
                return;
            }
            let _ = with_array(env, array as u64, |array| {
                if let Array::$variant(values) = array {
                    let start = start as usize;
                    if start > values.len() {
                        return;
                    }
                    let count = (length as usize).min(values.len() - start);
                    if count != 0 {
                        std::ptr::copy_nonoverlapping(values[start..].as_ptr(), buffer, count);
                    }
                }
            });
        }

        unsafe extern "C" fn $set_region(
            env: *mut JniEnv,
            array: *mut c_void,
            start: i32,
            length: i32,
            buffer: *const $ty,
        ) {
            if start < 0 || length < 0 || buffer.is_null() {
                return;
            }
            let _ = with_array_mut(env, array as u64, |array| {
                if let Array::$variant(values) = array {
                    let start = start as usize;
                    if start > values.len() {
                        return;
                    }
                    let count = (length as usize).min(values.len() - start);
                    if count != 0 {
                        std::ptr::copy_nonoverlapping(buffer, values[start..].as_mut_ptr(), count);
                    }
                }
            });
        }
    };
}

primitive_arrays!(
    get_boolean_array_elements_ffi,
    release_boolean_array_elements_ffi,
    get_boolean_array_region_ffi,
    set_boolean_array_region_ffi,
    Boolean,
    u8
);
primitive_arrays!(
    get_byte_array_elements_ffi,
    release_byte_array_elements_ffi,
    get_byte_array_region_ffi,
    set_byte_array_region_ffi,
    Byte,
    i8
);
primitive_arrays!(
    get_char_array_elements_ffi,
    release_char_array_elements_ffi,
    get_char_array_region_ffi,
    set_char_array_region_ffi,
    Char,
    u16
);
primitive_arrays!(
    get_short_array_elements_ffi,
    release_short_array_elements_ffi,
    get_short_array_region_ffi,
    set_short_array_region_ffi,
    Short,
    i16
);
primitive_arrays!(
    get_int_array_elements_ffi,
    release_int_array_elements_ffi,
    get_int_array_region_ffi,
    set_int_array_region_ffi,
    Int,
    i32
);
primitive_arrays!(
    get_long_array_elements_ffi,
    release_long_array_elements_ffi,
    get_long_array_region_ffi,
    set_long_array_region_ffi,
    Long,
    i64
);
primitive_arrays!(
    get_float_array_elements_ffi,
    release_float_array_elements_ffi,
    get_float_array_region_ffi,
    set_float_array_region_ffi,
    Float,
    f32
);
primitive_arrays!(
    get_double_array_elements_ffi,
    release_double_array_elements_ffi,
    get_double_array_region_ffi,
    set_double_array_region_ffi,
    Double,
    f64
);

fn install_array_callbacks(table: &mut JniNativeInterface) -> Result<(), String> {
    set_function!(table, slot::GET_ARRAY_LENGTH, get_array_length_ffi)?;
    set_function!(table, slot::NEW_OBJECT_ARRAY, new_object_array_ffi)?;
    set_function!(
        table,
        slot::GET_OBJECT_ARRAY_ELEMENT,
        get_object_array_element_ffi
    )?;
    set_function!(
        table,
        slot::SET_OBJECT_ARRAY_ELEMENT,
        set_object_array_element_ffi
    )?;
    set_function!(table, slot::NEW_BOOLEAN_ARRAY, new_boolean_array_ffi)?;
    set_function!(table, slot::NEW_BYTE_ARRAY, new_byte_array_ffi)?;
    set_function!(table, slot::NEW_CHAR_ARRAY, new_char_array_ffi)?;
    set_function!(table, slot::NEW_SHORT_ARRAY, new_short_array_ffi)?;
    set_function!(table, slot::NEW_INT_ARRAY, new_int_array_ffi)?;
    set_function!(table, slot::NEW_LONG_ARRAY, new_long_array_ffi)?;
    set_function!(table, slot::NEW_FLOAT_ARRAY, new_float_array_ffi)?;
    set_function!(table, slot::NEW_DOUBLE_ARRAY, new_double_array_ffi)?;
    set_function!(
        table,
        slot::GET_BOOLEAN_ARRAY_ELEMENTS,
        get_boolean_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_BOOLEAN_ARRAY_ELEMENTS,
        release_boolean_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_BOOLEAN_ARRAY_REGION,
        get_boolean_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_BOOLEAN_ARRAY_REGION,
        set_boolean_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_BYTE_ARRAY_ELEMENTS,
        get_byte_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_BYTE_ARRAY_ELEMENTS,
        release_byte_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_BYTE_ARRAY_REGION,
        get_byte_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_BYTE_ARRAY_REGION,
        set_byte_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_CHAR_ARRAY_ELEMENTS,
        get_char_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_CHAR_ARRAY_ELEMENTS,
        release_char_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_CHAR_ARRAY_REGION,
        get_char_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_CHAR_ARRAY_REGION,
        set_char_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_SHORT_ARRAY_ELEMENTS,
        get_short_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_SHORT_ARRAY_ELEMENTS,
        release_short_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_SHORT_ARRAY_REGION,
        get_short_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_SHORT_ARRAY_REGION,
        set_short_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_INT_ARRAY_ELEMENTS,
        get_int_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_INT_ARRAY_ELEMENTS,
        release_int_array_elements_ffi
    )?;
    set_function!(table, slot::GET_INT_ARRAY_REGION, get_int_array_region_ffi)?;
    set_function!(table, slot::SET_INT_ARRAY_REGION, set_int_array_region_ffi)?;
    set_function!(
        table,
        slot::GET_LONG_ARRAY_ELEMENTS,
        get_long_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_LONG_ARRAY_ELEMENTS,
        release_long_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_LONG_ARRAY_REGION,
        get_long_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_LONG_ARRAY_REGION,
        set_long_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_FLOAT_ARRAY_ELEMENTS,
        get_float_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_FLOAT_ARRAY_ELEMENTS,
        release_float_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_FLOAT_ARRAY_REGION,
        get_float_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_FLOAT_ARRAY_REGION,
        set_float_array_region_ffi
    )?;
    set_function!(
        table,
        slot::GET_DOUBLE_ARRAY_ELEMENTS,
        get_double_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_DOUBLE_ARRAY_ELEMENTS,
        release_double_array_elements_ffi
    )?;
    set_function!(
        table,
        slot::GET_DOUBLE_ARRAY_REGION,
        get_double_array_region_ffi
    )?;
    set_function!(
        table,
        slot::SET_DOUBLE_ARRAY_REGION,
        set_double_array_region_ffi
    )?;
    Ok(())
}

fn install_object_callbacks(table: &mut JniNativeInterface) -> Result<(), String> {
    set_function!(table, slot::IS_ASSIGNABLE_FROM, is_assignable_from_ffi)?;
    set_function!(table, slot::NEW_GLOBAL_REF, new_global_ref_ffi)?;
    set_function!(table, slot::DELETE_GLOBAL_REF, delete_global_ref_ffi)?;
    set_function!(table, slot::DELETE_LOCAL_REF, delete_local_ref_ffi)?;
    set_function!(table, slot::IS_SAME_OBJECT, is_same_object_ffi)?;
    set_function!(table, slot::NEW_LOCAL_REF, new_local_ref_ffi)?;
    set_function!(
        table,
        slot::ENSURE_LOCAL_CAPACITY,
        ensure_local_capacity_ffi
    )?;
    set_function!(table, slot::ALLOC_OBJECT, alloc_object_ffi)?;
    set_function!(table, slot::GET_OBJECT_CLASS, get_object_class_ffi)?;
    set_function!(table, slot::IS_INSTANCE_OF, is_instance_of_ffi)?;
    set_function!(table, slot::GET_FIELD_ID, get_field_id_ffi)?;
    set_function!(table, slot::GET_STATIC_FIELD_ID, get_static_field_id_ffi)?;
    set_function!(table, slot::GET_OBJECT_FIELD, get_object_field_ffi)?;
    set_function!(table, slot::SET_OBJECT_FIELD, set_object_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_OBJECT_FIELD,
        get_static_object_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_OBJECT_FIELD,
        set_static_object_field_ffi
    )?;
    set_function!(table, slot::GET_BOOLEAN_FIELD, get_boolean_field_ffi)?;
    set_function!(table, slot::SET_BOOLEAN_FIELD, set_boolean_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_BOOLEAN_FIELD,
        get_static_boolean_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_BOOLEAN_FIELD,
        set_static_boolean_field_ffi
    )?;
    set_function!(table, slot::GET_BYTE_FIELD, get_byte_field_ffi)?;
    set_function!(table, slot::SET_BYTE_FIELD, set_byte_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_BYTE_FIELD,
        get_static_byte_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_BYTE_FIELD,
        set_static_byte_field_ffi
    )?;
    set_function!(table, slot::GET_CHAR_FIELD, get_char_field_ffi)?;
    set_function!(table, slot::SET_CHAR_FIELD, set_char_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_CHAR_FIELD,
        get_static_char_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_CHAR_FIELD,
        set_static_char_field_ffi
    )?;
    set_function!(table, slot::GET_SHORT_FIELD, get_short_field_ffi)?;
    set_function!(table, slot::SET_SHORT_FIELD, set_short_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_SHORT_FIELD,
        get_static_short_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_SHORT_FIELD,
        set_static_short_field_ffi
    )?;
    set_function!(table, slot::GET_INT_FIELD, get_int_field_ffi)?;
    set_function!(table, slot::SET_INT_FIELD, set_int_field_ffi)?;
    set_function!(table, slot::GET_STATIC_INT_FIELD, get_static_int_field_ffi)?;
    set_function!(table, slot::SET_STATIC_INT_FIELD, set_static_int_field_ffi)?;
    set_function!(table, slot::GET_LONG_FIELD, get_long_field_ffi)?;
    set_function!(table, slot::SET_LONG_FIELD, set_long_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_LONG_FIELD,
        get_static_long_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_LONG_FIELD,
        set_static_long_field_ffi
    )?;
    set_function!(table, slot::GET_FLOAT_FIELD, get_float_field_ffi)?;
    set_function!(table, slot::SET_FLOAT_FIELD, set_float_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_FLOAT_FIELD,
        get_static_float_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_FLOAT_FIELD,
        set_static_float_field_ffi
    )?;
    set_function!(table, slot::GET_DOUBLE_FIELD, get_double_field_ffi)?;
    set_function!(table, slot::SET_DOUBLE_FIELD, set_double_field_ffi)?;
    set_function!(
        table,
        slot::GET_STATIC_DOUBLE_FIELD,
        get_static_double_field_ffi
    )?;
    set_function!(
        table,
        slot::SET_STATIC_DOUBLE_FIELD,
        set_static_double_field_ffi
    )?;
    set_function!(table, slot::NEW_WEAK_GLOBAL_REF, new_weak_global_ref_ffi)?;
    set_function!(
        table,
        slot::DELETE_WEAK_GLOBAL_REF,
        delete_weak_global_ref_ffi
    )?;
    set_function!(table, slot::GET_STRING_REGION, get_string_region_ffi)?;
    set_function!(
        table,
        slot::GET_STRING_UTF_REGION,
        get_string_utf_region_ffi
    )?;
    install_array_callbacks(table)?;
    Ok(())
}

fn attach_shared(shared: &Arc<JniShared>) -> Result<*mut JniEnv, String> {
    let thread = std::thread::current().id();
    {
        let mut vm = shared.vm.lock().map_err(|_| "JNI VM lock failed")?;
        vm.attach_current_thread(thread);
    }
    let env = {
        let mut environments = shared
            .environments
            .lock()
            .map_err(|_| "JNI environment lock failed")?;
        let env = environments.entry(thread).or_insert_with(|| {
            Box::new(JniEnv {
                functions: &shared.native_table,
            })
        });
        &**env as *const JniEnv as *mut JniEnv
    };
    register_env(shared, env);
    Ok(env)
}

fn restore_shared(shared: &JniShared) -> Result<(), String> {
    unsafe {
        (*shared.java_vm.get()).functions = &shared.invoke_table;
    }
    let mut environments = shared
        .environments
        .lock()
        .map_err(|_| "JNI environment lock failed")?;
    for env in environments.values_mut() {
        env.functions = &shared.native_table;
    }
    Ok(())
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
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if let Some(args) = args.cast::<JavaVmAttachArgs>().as_ref() {
        if !args.name.is_null() {
            super::audio::prepare_thread(std::ffi::CStr::from_ptr(args.name));
        }
    }
    match attach_shared(&shared) {
        Ok(env) => {
            *environment = env.cast();
            JNI_OK
        }
        Err(_) => JNI_EINVAL,
    }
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
        vm.clear_exception();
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
    let Ok(mut environments) = shared.environments.lock() else {
        return JNI_EINVAL;
    };
    let Some(env) = environments.get_mut(&thread) else {
        return JNI_EDETACHED;
    };
    env.functions = &shared.native_table;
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

        // How Roblox reads the text of a focused text box.
        let string_class = native_call!(
            runtime,
            GET_OBJECT_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            string
        );
        let get_bytes = native_call!(
            runtime,
            GET_METHOD_ID,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void,
            env,
            string_class,
            c"getBytes".as_ptr(),
            c"(Ljava/lang/String;)[B".as_ptr()
        );
        assert!(!get_bytes.is_null());
        let bytes = native_call!(
            runtime,
            CALL_OBJECT_METHOD_A,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *mut c_void,
                *const JValue,
            ) -> *mut c_void,
            env,
            string,
            get_bytes,
            [JValue { l: string }].as_ptr()
        );
        let vm = runtime.shared.vm.lock().unwrap();
        let Some(Array::Byte(bytes)) = vm.array(bytes as u64) else {
            panic!("no bytes");
        };
        assert_eq!(bytes, &b"hello".map(|byte| byte as i8));
        drop(vm);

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
    fn restoration_repairs_vm_and_environment_tables() {
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        unsafe {
            (*env).functions = std::ptr::null();
            (*runtime.java_vm_ptr()).functions = std::ptr::null();
        }
        runtime.restore_functions().unwrap();
        unsafe {
            assert_eq!((*env).functions, runtime.native_table_ptr());
            assert_eq!(
                (*runtime.java_vm_ptr()).functions,
                runtime.invoke_table_ptr()
            );
            (*env).functions = std::ptr::null();
        }
        let mut current = std::ptr::null_mut();
        let result = invoke_call!(
            runtime,
            GET_ENV,
            unsafe extern "C" fn(*mut JavaVm, *mut *mut c_void, i32) -> i32,
            runtime.java_vm_ptr(),
            &mut current,
            JNI_VERSION_1_6
        );
        assert_eq!(result, JNI_OK);
        assert_eq!(current, env.cast());
        unsafe {
            assert_eq!((*env).functions, runtime.native_table_ptr());
        }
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
    fn startup_handle_helpers_allocate_stable_handles() {
        let runtime = JniRuntime::new().unwrap();
        let class = runtime.class_handle("example/Startup").unwrap();
        let string = runtime.new_string_utf("ready").unwrap();
        let object = runtime.allocate_object("java/util/ArrayList").unwrap();
        assert_ne!(class.get(), 0);
        assert!(!string.is_null());
        assert!(!object.is_null());
        assert_eq!(runtime.class_handle("example/Startup").unwrap(), class);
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
    fn object_field_reference_and_exception_callbacks_roundtrip() {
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
        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let object = native_call!(
            runtime,
            ALLOC_OBJECT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            class
        );
        assert!(!object.is_null());
        let object_class = native_call!(
            runtime,
            GET_OBJECT_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            object
        );
        assert_eq!(object_class, class);
        let instance = native_call!(
            runtime,
            IS_INSTANCE_OF,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) -> u8,
            env,
            object,
            class
        );
        assert_eq!(instance, 1);

        let field_name = c"count";
        let int_signature = c"I";
        let field = native_call!(
            runtime,
            GET_FIELD_ID,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void,
            env,
            class,
            field_name.as_ptr(),
            int_signature.as_ptr()
        );
        assert!(!field.is_null());
        let initial = native_call!(
            runtime,
            GET_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) -> i32,
            env,
            object,
            field
        );
        assert_eq!(initial, 0);
        native_call!(
            runtime,
            SET_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, i32),
            env,
            object,
            field,
            42
        );
        let updated = native_call!(
            runtime,
            GET_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) -> i32,
            env,
            object,
            field
        );
        assert_eq!(updated, 42);

        let static_name = c"answer";
        let static_field = native_call!(
            runtime,
            GET_STATIC_FIELD_ID,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void,
            env,
            class,
            static_name.as_ptr(),
            int_signature.as_ptr()
        );
        native_call!(
            runtime,
            SET_STATIC_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, i32),
            env,
            class,
            static_field,
            7
        );
        let static_value = native_call!(
            runtime,
            GET_STATIC_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) -> i32,
            env,
            class,
            static_field
        );
        assert_eq!(static_value, 7);

        let global = native_call!(
            runtime,
            NEW_GLOBAL_REF,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            object
        );
        assert!(!global.is_null());
        let same = native_call!(
            runtime,
            IS_SAME_OBJECT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void) -> u8,
            env,
            global,
            object
        );
        assert_eq!(same, 1);
        let reference_type = native_call!(
            runtime,
            GET_OBJECT_REF_TYPE,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i32,
            env,
            global
        );
        assert_eq!(reference_type, 2);
        native_call!(
            runtime,
            DELETE_GLOBAL_REF,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void),
            env,
            global
        );
        let deleted_type = native_call!(
            runtime,
            GET_OBJECT_REF_TYPE,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i32,
            env,
            global
        );
        assert_eq!(deleted_type, 0);

        let utf = c"hello";
        let string = native_call!(
            runtime,
            NEW_STRING_UTF,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            utf.as_ptr()
        );
        let local_string = native_call!(
            runtime,
            NEW_LOCAL_REF,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            string
        );
        let mut utf16 = [0u16; 3];
        native_call!(
            runtime,
            GET_STRING_REGION,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, i32, *mut u16),
            env,
            local_string,
            1,
            3,
            utf16.as_mut_ptr()
        );
        assert_eq!(&utf16, &[b'e' as u16, b'l' as u16, b'l' as u16]);
        let mut utf8 = [0 as c_char; 4];
        native_call!(
            runtime,
            GET_STRING_UTF_REGION,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, i32, *mut c_char),
            env,
            local_string,
            1,
            3,
            utf8.as_mut_ptr()
        );
        assert_eq!(unsafe { CStr::from_ptr(utf8.as_ptr()) }.to_bytes(), b"ell");

        let thrown = native_call!(
            runtime,
            THROW_NEW,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *const c_char) -> i32,
            env,
            class,
            utf.as_ptr()
        );
        assert_eq!(thrown, JNI_OK);
        let pending = native_call!(
            runtime,
            EXCEPTION_CHECK,
            unsafe extern "C" fn(*mut JniEnv) -> u8,
            env
        );
        assert_eq!(pending, 1);
        assert!(runtime.has_exception().unwrap());
        native_call!(
            runtime,
            EXCEPTION_CLEAR,
            unsafe extern "C" fn(*mut JniEnv),
            env
        );
        let cleared = native_call!(
            runtime,
            EXCEPTION_CHECK,
            unsafe extern "C" fn(*mut JniEnv) -> u8,
            env
        );
        assert!(!runtime.has_exception().unwrap());
        assert_eq!(cleared, 0);
    }

    #[test]
    fn array_callbacks_preserve_elements_and_copy_regions() {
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
        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let object = native_call!(
            runtime,
            ALLOC_OBJECT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            class
        );

        let bytes = native_call!(
            runtime,
            NEW_BYTE_ARRAY,
            unsafe extern "C" fn(*mut JniEnv, i32) -> *mut c_void,
            env,
            3
        );
        assert!(!bytes.is_null());
        let length = native_call!(
            runtime,
            GET_ARRAY_LENGTH,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i32,
            env,
            bytes
        );
        assert_eq!(length, 3);
        let mut is_copy = 1;
        let elements = native_call!(
            runtime,
            GET_BYTE_ARRAY_ELEMENTS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut u8) -> *mut i8,
            env,
            bytes,
            &mut is_copy
        );
        assert!(!elements.is_null());
        assert_eq!(is_copy, 0);
        unsafe {
            std::ptr::write(elements, 1);
            std::ptr::write(elements.add(1), 2);
            std::ptr::write(elements.add(2), 3);
        }
        let mut region = [0i8; 2];
        native_call!(
            runtime,
            GET_BYTE_ARRAY_REGION,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, i32, *mut i8),
            env,
            bytes,
            1,
            2,
            region.as_mut_ptr()
        );
        assert_eq!(region, [2, 3]);
        let replacement = [9i8, 8];
        native_call!(
            runtime,
            SET_BYTE_ARRAY_REGION,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, i32, *const i8),
            env,
            bytes,
            0,
            2,
            replacement.as_ptr()
        );
        for _ in 0..128 {
            native_call!(
                runtime,
                NEW_BYTE_ARRAY,
                unsafe extern "C" fn(*mut JniEnv, i32) -> *mut c_void,
                env,
                1
            );
        }
        let current = unsafe { std::slice::from_raw_parts(elements, 3) };
        assert_eq!(current, &[9, 8, 3]);
        native_call!(
            runtime,
            RELEASE_BYTE_ARRAY_ELEMENTS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut i8, i32),
            env,
            bytes,
            elements,
            0
        );

        let objects = native_call!(
            runtime,
            NEW_OBJECT_ARRAY,
            unsafe extern "C" fn(*mut JniEnv, i32, *mut c_void, *mut c_void) -> *mut c_void,
            env,
            2,
            class,
            std::ptr::null_mut()
        );
        native_call!(
            runtime,
            SET_OBJECT_ARRAY_ELEMENT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, *mut c_void),
            env,
            objects,
            0,
            object
        );
        let local_objects = native_call!(
            runtime,
            NEW_LOCAL_REF,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            objects
        );
        let element = native_call!(
            runtime,
            GET_OBJECT_ARRAY_ELEMENT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32) -> *mut c_void,
            env,
            local_objects,
            0
        );
        assert_eq!(element, object);

        let floats = native_call!(
            runtime,
            NEW_FLOAT_ARRAY,
            unsafe extern "C" fn(*mut JniEnv, i32) -> *mut c_void,
            env,
            2
        );
        let float_elements = native_call!(
            runtime,
            GET_FLOAT_ARRAY_ELEMENTS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut u8) -> *mut f32,
            env,
            floats,
            std::ptr::null_mut()
        );
        unsafe {
            std::ptr::write(float_elements, 1.5);
            std::ptr::write(float_elements.add(1), 2.5);
        }
        let mut float_region = [0.0f32; 1];
        native_call!(
            runtime,
            GET_FLOAT_ARRAY_REGION,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i32, i32, *mut f32),
            env,
            floats,
            1,
            1,
            float_region.as_mut_ptr()
        );
        assert_eq!(float_region, [2.5]);
        let invalid = native_call!(
            runtime,
            NEW_BYTE_ARRAY,
            unsafe extern "C" fn(*mut JniEnv, i32) -> *mut c_void,
            env,
            -1
        );
        assert!(invalid.is_null());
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

    unsafe extern "C" fn answer_handler(
        _env: *mut JniEnv,
        _receiver: *mut c_void,
        _args: *const JValue,
    ) -> JValue {
        JValue { i: 77 }
    }

    unsafe extern "C" fn sum_handler(
        _env: *mut JniEnv,
        _receiver: *mut c_void,
        args: *const JValue,
    ) -> JValue {
        let args = unsafe { std::slice::from_raw_parts(args, 3) };
        JValue {
            j: args[0].i as i64 + args[1].f as i64 + args[2].d as i64,
        }
    }

    unsafe extern "C" fn many_handler(
        _env: *mut JniEnv,
        _receiver: *mut c_void,
        args: *const JValue,
    ) -> JValue {
        let args = unsafe { std::slice::from_raw_parts(args, 8) };
        let mut sum = 0i64;
        for arg in args {
            sum += arg.i as i64;
        }
        JValue { j: sum }
    }

    unsafe extern "C" fn double_sum_handler(
        _env: *mut JniEnv,
        _receiver: *mut c_void,
        args: *const JValue,
    ) -> JValue {
        let args = unsafe { std::slice::from_raw_parts(args, 10) };
        let mut sum = 0.0;
        for arg in args {
            sum += arg.d;
        }
        JValue { d: sum }
    }

    unsafe extern "C" fn forward_sum_v(
        env: *mut JniEnv,
        receiver: *mut c_void,
        method: *mut c_void,
        args: ...
    ) -> i64 {
        call_long_method_v_ffi(env, receiver, method, args)
    }

    #[test]
    fn method_dispatch_supports_handlers_defaults_and_constructors() {
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let object = native_call!(
            runtime,
            ALLOC_OBJECT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            class
        );
        let field_name = c"count";
        let int_signature = c"I";
        let field = native_call!(
            runtime,
            GET_FIELD_ID,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *const c_char,
                *const c_char,
            ) -> *mut c_void,
            env,
            class,
            field_name.as_ptr(),
            int_signature.as_ptr()
        );
        native_call!(
            runtime,
            SET_INT_FIELD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, i32),
            env,
            object,
            field,
            42
        );
        let getter_name = c"getCount";
        let void_signature = c"()I";
        let getter = native_call!(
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
            getter_name.as_ptr(),
            void_signature.as_ptr()
        );
        let fallback = native_call!(
            runtime,
            CALL_INT_METHOD_A,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, *const JValue) -> i32,
            env,
            object,
            getter,
            std::ptr::null()
        );
        assert_eq!(fallback, 42);
        let long_signature = c"()J";
        let long_getter = native_call!(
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
            getter_name.as_ptr(),
            long_signature.as_ptr()
        );
        let long_fallback = native_call!(
            runtime,
            CALL_LONG_METHOD_A,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, *const JValue) -> i64,
            env,
            object,
            long_getter,
            std::ptr::null()
        );
        assert_eq!(long_fallback, 42);

        runtime
            .register_method_handler("example/Test", "answer", "()I", false, answer_handler)
            .unwrap();
        let answer_name = c"answer";
        let answer = native_call!(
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
            answer_name.as_ptr(),
            void_signature.as_ptr()
        );
        let address = runtime
            .shared
            .native_table
            .slot(slot::CALL_INT_METHOD)
            .unwrap();
        let call: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, ...) -> i32 =
            unsafe { std::mem::transmute(address) };
        assert_eq!(unsafe { call(env, object, answer) }, 77);

        let constructor_name = c"<init>";
        let constructor_signature = c"()V";
        let constructor = native_call!(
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
            constructor_name.as_ptr(),
            constructor_signature.as_ptr()
        );
        let constructed = native_call!(
            runtime,
            NEW_OBJECT_A,
            unsafe extern "C" fn(
                *mut JniEnv,
                *mut c_void,
                *mut c_void,
                *const JValue,
            ) -> *mut c_void,
            env,
            class,
            constructor,
            std::ptr::null()
        );
        assert!(!constructed.is_null());
        assert_ne!(constructed, object);
    }

    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    #[test]
    fn variadic_dispatch_decodes_promoted_arguments() {
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let object = native_call!(
            runtime,
            ALLOC_OBJECT,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            class
        );
        runtime
            .register_method_handler("example/Test", "sum", "(IFD)J", false, sum_handler)
            .unwrap();
        let sum_name = c"sum";
        let signature = c"(IFD)J";
        let sum = native_call!(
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
            sum_name.as_ptr(),
            signature.as_ptr()
        );
        let address = runtime
            .shared
            .native_table
            .slot(slot::CALL_LONG_METHOD)
            .unwrap();
        let call: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, ...) -> i64 =
            unsafe { std::mem::transmute(address) };
        assert_eq!(unsafe { call(env, object, sum, 7i32, 1.5f64, 2.5f64) }, 10);
        assert_eq!(
            unsafe { forward_sum_v(env, object, sum, 7i32, 1.5f64, 2.5f64) },
            10
        );

        runtime
            .register_method_handler("example/Test", "many", "(IIIIIIII)J", false, many_handler)
            .unwrap();
        let many_name = c"many";
        let many_signature = c"(IIIIIIII)J";
        let many = native_call!(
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
            many_name.as_ptr(),
            many_signature.as_ptr()
        );
        assert_eq!(
            unsafe {
                call(
                    env, object, many, 1i32, 2i32, 3i32, 4i32, 5i32, 6i32, 7i32, 8i32,
                )
            },
            36
        );

        runtime
            .register_method_handler(
                "example/Test",
                "doubleSum",
                "(DDDDDDDDDD)D",
                false,
                double_sum_handler,
            )
            .unwrap();
        let double_name = c"doubleSum";
        let double_signature = c"(DDDDDDDDDD)D";
        let double_sum = native_call!(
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
            double_name.as_ptr(),
            double_signature.as_ptr()
        );
        let double_address = runtime
            .shared
            .native_table
            .slot(slot::CALL_DOUBLE_METHOD)
            .unwrap();
        let double_call: unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, ...) -> f64 =
            unsafe { std::mem::transmute(double_address) };
        assert_eq!(
            unsafe {
                double_call(
                    env, object, double_sum, 1.0f64, 2.0f64, 3.0f64, 4.0f64, 5.0f64, 6.0f64,
                    7.0f64, 8.0f64, 9.0f64, 10.0f64,
                )
            },
            55.0
        );
    }

    #[test]
    fn a_handler_knows_an_object_by_any_reference() {
        unsafe extern "C" fn itself(
            _: *mut JniEnv,
            receiver: *mut c_void,
            _: *const JValue,
        ) -> JValue {
            JValue { l: receiver }
        }
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        runtime
            .register_method_handler("example/Test", "answer", "()I", false, itself)
            .unwrap();
        let object = runtime.allocate_object("example/Test").unwrap();
        let method = {
            let mut vm = runtime.shared.vm.lock().unwrap();
            let method = vm.get_method_id("example/Test", "answer", "()I").unwrap();
            method.get() as *mut c_void
        };
        let call = |object| unsafe {
            dispatch_method(
                &runtime.shared,
                env,
                object,
                method,
                false,
                std::ptr::null(),
            )
            .l
        };
        let other = unsafe { new_global_ref_ffi(env, object) };
        assert_ne!(other, object);
        assert_eq!(call(other), call(object));
    }

    #[test]
    fn a_handler_serves_only_its_class() {
        unsafe extern "C" fn other(_: *mut JniEnv, _: *mut c_void, _: *const JValue) -> JValue {
            JValue { i: 7 }
        }
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        for (class, handler) in [
            ("example/First", answer_handler as MethodHandler),
            ("example/Second", other),
        ] {
            runtime
                .register_method_handler(class, "answer", "()I", false, handler)
                .unwrap();
        }
        let answer = |class: &str| {
            let object = runtime.allocate_object(class).unwrap();
            let method = {
                let mut vm = runtime.shared.vm.lock().unwrap();
                vm.get_method_id(class, "answer", "()I").unwrap().get()
            };
            let method = method as *mut c_void;
            let none = std::ptr::null();
            unsafe { dispatch_method(&runtime.shared, env, object, method, false, none).i }
        };
        runtime.class_handle("example/Third").unwrap();
        assert_ne!(answer("example/First"), 7);
        assert_eq!(answer("example/Second"), 7);
        assert_eq!(answer("example/Third"), 0);
    }

    #[test]
    fn miscellaneous_callbacks_cover_buffers_critical_arrays_and_handles() {
        let runtime = JniRuntime::new().unwrap();
        let env = runtime.attach_current_thread().unwrap();
        let bytes = native_call!(
            runtime,
            NEW_BYTE_ARRAY,
            unsafe extern "C" fn(*mut JniEnv, i32) -> *mut c_void,
            env,
            2
        );
        let elements = native_call!(
            runtime,
            GET_BYTE_ARRAY_ELEMENTS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut u8) -> *mut i8,
            env,
            bytes,
            std::ptr::null_mut()
        );
        unsafe {
            *elements = 3;
            *elements.add(1) = 4;
        }
        let critical = native_call!(
            runtime,
            GET_PRIMITIVE_ARRAY_CRITICAL,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut u8) -> *mut c_void,
            env,
            bytes,
            std::ptr::null_mut()
        );
        assert_eq!(critical, elements.cast());
        assert_eq!(unsafe { *critical.cast::<i8>() }, 3);

        let buffer = native_call!(
            runtime,
            NEW_DIRECT_BYTE_BUFFER,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, i64) -> *mut c_void,
            env,
            critical,
            128
        );
        assert_eq!(buffer, critical);
        let address = native_call!(
            runtime,
            GET_DIRECT_BUFFER_ADDRESS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            buffer
        );
        assert_eq!(address, critical);
        let capacity = native_call!(
            runtime,
            GET_DIRECT_BUFFER_CAPACITY,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i64,
            env,
            buffer
        );
        assert_eq!(capacity, 128);
        let unknown = native_call!(
            runtime,
            GET_DIRECT_BUFFER_CAPACITY,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> i64,
            env,
            std::ptr::null_mut()
        );
        assert_eq!(unknown, -1);

        let class_name = c"example/Test";
        let class = native_call!(
            runtime,
            FIND_CLASS,
            unsafe extern "C" fn(*mut JniEnv, *const c_char) -> *mut c_void,
            env,
            class_name.as_ptr()
        );
        let superclass = native_call!(
            runtime,
            GET_SUPERCLASS,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            class
        );
        assert!(!superclass.is_null());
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
        let reflected = native_call!(
            runtime,
            TO_REFLECTED_METHOD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void, *mut c_void, u8) -> *mut c_void,
            env,
            class,
            method,
            0
        );
        assert_eq!(reflected, method);
        let roundtrip = native_call!(
            runtime,
            FROM_REFLECTED_METHOD,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            reflected
        );
        assert_eq!(roundtrip, method);
        let invalid_frame = native_call!(
            runtime,
            PUSH_LOCAL_FRAME,
            unsafe extern "C" fn(*mut JniEnv, i32) -> i32,
            env,
            -1
        );
        assert_eq!(invalid_frame, JNI_EINVAL);
        let result = native_call!(
            runtime,
            POP_LOCAL_FRAME,
            unsafe extern "C" fn(*mut JniEnv, *mut c_void) -> *mut c_void,
            env,
            bytes
        );
        assert_eq!(result, bytes);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ParameterKind {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
    Object,
}

fn signature_parts(signature: &str) -> Option<(&str, &str)> {
    let open = signature.find('(')?;
    let close = signature[open + 1..].find(')')? + open + 1;
    if close + 1 >= signature.len() {
        return None;
    }
    Some((&signature[open + 1..close], &signature[close + 1..]))
}

fn parameter_kinds(parameters: &str) -> Option<Vec<ParameterKind>> {
    if parameters.len() > 4096 {
        return None;
    }
    let bytes = parameters.as_bytes();
    let mut kinds = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let element = index + bytes[index..].iter().position(|byte| *byte != b'[')?;
        let kind = match bytes[element] {
            b'Z' => ParameterKind::Boolean,
            b'B' => ParameterKind::Byte,
            b'C' => ParameterKind::Char,
            b'S' => ParameterKind::Short,
            b'I' => ParameterKind::Int,
            b'J' => ParameterKind::Long,
            b'F' => ParameterKind::Float,
            b'D' => ParameterKind::Double,
            b'L' => ParameterKind::Object,
            _ => return None,
        };
        let length = match kind {
            ParameterKind::Object => bytes[element..].iter().position(|byte| *byte == b';')? + 1,
            _ => 1,
        };
        // An array of numbers is an object like any other array.
        let kind = if element > index {
            ParameterKind::Object
        } else {
            kind
        };
        index = element + length;
        kinds.push(kind);
        if kinds.len() > 256 {
            return None;
        }
    }
    Some(kinds)
}

fn return_kind(signature: &str) -> Option<ParameterKind> {
    let (_, result) = signature_parts(signature)?;
    match result.as_bytes().first().copied()? {
        b'V' if result == "V" => None,
        b'Z' => Some(ParameterKind::Boolean),
        b'B' => Some(ParameterKind::Byte),
        b'C' => Some(ParameterKind::Char),
        b'S' => Some(ParameterKind::Short),
        b'I' => Some(ParameterKind::Int),
        b'J' => Some(ParameterKind::Long),
        b'F' => Some(ParameterKind::Float),
        b'D' => Some(ParameterKind::Double),
        b'L' | b'[' => Some(ParameterKind::Object),
        _ => None,
    }
}

fn method_info(shared: &JniShared, method: *mut c_void) -> Option<(String, String)> {
    let vm = shared.vm.lock().ok()?;
    let descriptor = vm.method_descriptor(JMethodId::from_raw(method as u64))?;
    Some((descriptor.name.clone(), descriptor.signature.clone()))
}

/// Also returns the receiver itself, because Roblox reaches one object through
/// several references and handlers keep state for each object.
fn method_handler(
    shared: &JniShared,
    receiver: *mut c_void,
    method: *mut c_void,
    is_static: bool,
) -> Option<(MethodHandler, *mut c_void)> {
    let (class, receiver) = {
        let vm = shared.vm.lock().ok()?;
        if is_static {
            (class_handle(&vm, receiver as u64)?, receiver)
        } else {
            let ResolvedHandle::Object(object) = vm.resolve_handle(receiver as u64)? else {
                return None;
            };
            (vm.object_class(object.get())?, object.get() as *mut c_void)
        }
    };
    let handlers = shared.method_handlers.lock().ok()?;
    let handler = handlers.get(&(class.get(), method as u64, is_static))?;
    Some((*handler, receiver))
}

fn getter_field_name(name: &str) -> String {
    let mut field = if name.len() > 3 && name.starts_with("get") {
        &name[3..]
    } else if name.len() > 2 && name.starts_with("is") {
        &name[2..]
    } else {
        name
    }
    .to_string();
    if let Some(first) = field.as_bytes().first().copied() {
        if first.is_ascii() {
            field.replace_range(0..1, &(first.to_ascii_lowercase() as char).to_string());
        }
    }
    field
}

fn named_field_value(
    vm: &Vm,
    receiver: *mut c_void,
    is_static: bool,
    method_name: &str,
) -> Option<FieldValue> {
    let direct = if is_static {
        vm.static_field_named(receiver as u64, method_name)
    } else {
        vm.instance_field_named(receiver as u64, method_name)
    };
    if direct.is_some() {
        return direct;
    }
    let getter = getter_field_name(method_name);
    if getter == method_name {
        return None;
    }
    if is_static {
        vm.static_field_named(receiver as u64, &getter)
    } else {
        vm.instance_field_named(receiver as u64, &getter)
    }
}

fn integer_value(value: FieldValue) -> Option<i64> {
    match value {
        FieldValue::Boolean(value) => Some(value as i64),
        FieldValue::Byte(value) => Some(value as i64),
        FieldValue::Char(value) => Some(value as i64),
        FieldValue::Short(value) => Some(value as i64),
        FieldValue::Int(value) => Some(value as i64),
        FieldValue::Long(value) => Some(value),
        FieldValue::Float(value) => Some(value as i64),
        FieldValue::Double(value) => Some(value as i64),
        FieldValue::Object(_) => None,
    }
}

fn float_value(value: FieldValue) -> Option<f64> {
    match value {
        FieldValue::Boolean(value) => Some(value as u8 as f64),
        FieldValue::Byte(value) => Some(value as f64),
        FieldValue::Char(value) => Some(value as f64),
        FieldValue::Short(value) => Some(value as f64),
        FieldValue::Int(value) => Some(value as f64),
        FieldValue::Long(value) => Some(value as f64),
        FieldValue::Float(value) => Some(value as f64),
        FieldValue::Double(value) => Some(value),
        FieldValue::Object(_) => None,
    }
}

fn field_value(value: FieldValue, kind: ParameterKind) -> JValue {
    match kind {
        ParameterKind::Boolean => JValue {
            z: u8::from(integer_value(value).unwrap_or(0) != 0),
        },
        ParameterKind::Byte => JValue {
            b: integer_value(value).unwrap_or(0) as i8,
        },
        ParameterKind::Char => JValue {
            c: integer_value(value).unwrap_or(0) as u16,
        },
        ParameterKind::Short => JValue {
            s: integer_value(value).unwrap_or(0) as i16,
        },
        ParameterKind::Int => JValue {
            i: integer_value(value).unwrap_or(0) as i32,
        },
        ParameterKind::Long => JValue {
            j: integer_value(value).unwrap_or(0),
        },
        ParameterKind::Float => JValue {
            f: float_value(value).unwrap_or(0.0) as f32,
        },
        ParameterKind::Double => JValue {
            d: float_value(value).unwrap_or(0.0),
        },
        ParameterKind::Object => match value {
            FieldValue::Object(value) => JValue {
                l: value as *mut c_void,
            },
            _ => JValue::zero(),
        },
    }
}

const STRING_CLASS: &str = "java/lang/String";

/// `String.getBytes`. Roblox reads typed text with it, always as UTF-8.
fn string_bytes(shared: &JniShared, string: *mut c_void) -> JValue {
    let mut value = JValue::zero();
    let Ok(mut vm) = shared.vm.lock() else {
        return value;
    };
    let text = match vm.resolve_handle(string as u64) {
        Some(ResolvedHandle::String(string)) => vm.string(string).map(|string| string.utf8()),
        _ => None,
    };
    if let Some(text) = text {
        let bytes = text.bytes().map(|byte| byte as i8).collect();
        value.l = vm.new_array(Array::Byte(bytes)).get() as *mut c_void;
    }
    value
}

fn dispatch_method(
    shared: &JniShared,
    env: *mut JniEnv,
    receiver: *mut c_void,
    method: *mut c_void,
    is_static: bool,
    args: *const JValue,
) -> JValue {
    let Some((name, signature)) = method_info(shared, method) else {
        return JValue::zero();
    };
    if let Some((handler, receiver)) = method_handler(shared, receiver, method, is_static) {
        return unsafe { handler(env, receiver, args) };
    }
    if name == "getBytes" && signature.ends_with(")[B") {
        return string_bytes(shared, receiver);
    }
    let Some(return_type) = return_kind(&signature) else {
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        if matches!(
            name.as_str(),
            "gameDidLeave" | "gameActivity_onLuaAppDidReturn"
        ) {
            super::games::returned_to_app();
            return JValue::zero();
        }
        #[cfg(target_os = "linux")]
        {
            let command = shared.vm.lock().ok().and_then(|vm| {
                super::jni_text_box::command(&vm, &name, &signature, receiver as u64, args)
            });
            if let Some(command) = command {
                super::jni_text_box::push(command);
                return JValue::zero();
            }
            let purchase = shared
                .vm
                .lock()
                .ok()
                .and_then(|vm| super::store::requested(&vm, &name, &signature, args));
            if let Some(purchase) = purchase {
                super::store::push(purchase);
                return JValue::zero();
            }
        }
        let notification = shared.vm.lock().ok().and_then(|vm| {
            super::jni_roblox::notification(&vm, &name, &signature, receiver as u64, args)
        });
        if let Some((kind, data)) = notification {
            let size = data.len();
            crate::logger::info(&format!("Roblox notification: {kind} ({size} bytes)"));
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            {
                super::web_pages::notified(&kind, &data);
                super::session::notified(&kind);
                if kind == "HOME_PAGE_INTERACTIVE" {
                    crate::startup::reached(crate::startup::Step::Menu);
                }
            }
            return JValue::zero();
        }
        #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
        {
            let page = shared.vm.lock().ok().and_then(|vm| {
                super::jni_roblox::web_page(&vm, &name, &signature, receiver as u64, args)
            });
            if let Some((address, title, is_overlay)) = page {
                use super::web_pages::{open, titled, Source};
                let source = if is_overlay {
                    Source::Overlay
                } else {
                    Source::App
                };
                open(titled(&address, &title), source);
            }
        }
        return JValue::zero();
    };
    let value = shared.vm.lock().ok().and_then(|mut vm| {
        if let Some(value) = named_field_value(&vm, receiver, is_static, &name) {
            return Some(value);
        }
        super::jni_roblox::method_result_with_args(
            &mut vm,
            &name,
            &signature,
            is_static,
            receiver as u64,
            args,
        )
    });
    value
        .map(|value| field_value(value, return_type))
        .unwrap_or_else(JValue::zero)
}

fn dispatch_new_object(
    shared: &JniShared,
    env: *mut JniEnv,
    class: *mut c_void,
    method: *mut c_void,
    args: *const JValue,
) -> *mut c_void {
    let object = {
        let Ok(mut vm) = shared.vm.lock() else {
            return std::ptr::null_mut();
        };
        let Some(class) = class_handle(&vm, class as u64) else {
            return std::ptr::null_mut();
        };
        match vm.allocate_object(class) {
            Ok(object) => object.get() as *mut c_void,
            Err(_) => return std::ptr::null_mut(),
        }
    };
    #[cfg(target_os = "linux")]
    if let (Some((_, signature)), Ok(mut vm)) = (method_info(shared, method), shared.vm.lock()) {
        let object = JObjectHandle::from_raw(object as u64);
        super::jni_text_box::constructed(&mut vm, object, &signature, args);
    }
    if let Some((handler, object)) = method_handler(shared, object, method, false) {
        unsafe {
            handler(env, object, args);
        }
    }
    object
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[repr(C)]
struct VaListTag {
    gp_offset: u32,
    fp_offset: u32,
    overflow_arg_area: *mut c_void,
    reg_save_area: *mut c_void,
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
unsafe fn next_gp(tag: &mut VaListTag, wide: bool) -> Option<u64> {
    let pointer = if tag.gp_offset <= 40 {
        if tag.reg_save_area.is_null() {
            return None;
        }
        let pointer = tag.reg_save_area.add(tag.gp_offset as usize);
        tag.gp_offset += 8;
        pointer
    } else {
        if tag.overflow_arg_area.is_null() {
            return None;
        }
        let pointer = tag.overflow_arg_area;
        tag.overflow_arg_area = pointer.add(8);
        pointer
    };
    if pointer.is_null() {
        return None;
    }
    if wide {
        Some(pointer.cast::<u64>().read_unaligned())
    } else {
        Some(pointer.cast::<u32>().read_unaligned() as u64)
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
unsafe fn next_fp(tag: &mut VaListTag) -> Option<f64> {
    let pointer = if tag.fp_offset <= 168 {
        if tag.reg_save_area.is_null() {
            return None;
        }
        let pointer = tag.reg_save_area.add(tag.fp_offset as usize);
        tag.fp_offset += 16;
        pointer
    } else {
        if tag.overflow_arg_area.is_null() {
            return None;
        }
        let pointer = tag.overflow_arg_area;
        tag.overflow_arg_area = pointer.add(8);
        pointer
    };
    if pointer.is_null() {
        return None;
    }
    Some(pointer.cast::<f64>().read_unaligned())
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
fn read_variadic_args(args: VaList, signature: &str) -> Option<Vec<JValue>> {
    let (parameters, _) = signature_parts(signature)?;
    let kinds = parameter_kinds(parameters)?;
    if kinds.is_empty() {
        return Some(Vec::new());
    }
    let mut tag: VaListTag = unsafe { std::mem::transmute(args) };
    let mut values = Vec::with_capacity(kinds.len());
    for kind in kinds {
        let value = unsafe {
            match kind {
                ParameterKind::Boolean => JValue {
                    z: next_gp(&mut tag, false)? as u8,
                },
                ParameterKind::Byte => JValue {
                    b: next_gp(&mut tag, false)? as u8 as i8,
                },
                ParameterKind::Char => JValue {
                    c: next_gp(&mut tag, false)? as u16,
                },
                ParameterKind::Short => JValue {
                    s: next_gp(&mut tag, false)? as u16 as i16,
                },
                ParameterKind::Int => JValue {
                    i: next_gp(&mut tag, false)? as u32 as i32,
                },
                ParameterKind::Long => JValue {
                    j: next_gp(&mut tag, true)? as i64,
                },
                ParameterKind::Float => JValue {
                    f: next_fp(&mut tag)? as f32,
                },
                ParameterKind::Double => JValue {
                    d: next_fp(&mut tag)?,
                },
                ParameterKind::Object => JValue {
                    l: next_gp(&mut tag, true)? as *mut c_void,
                },
            }
        };
        values.push(value);
    }
    Some(values)
}

#[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
fn read_variadic_args(args: VaList, signature: &str) -> Option<Vec<JValue>> {
    let (parameters, _) = signature_parts(signature)?;
    if parameter_kinds(parameters)?.is_empty() {
        return Some(Vec::new());
    }
    let _ = args;
    None
}

fn decode_variadic(shared: &JniShared, method: *mut c_void, args: VaList) -> Option<Vec<JValue>> {
    let (_, signature) = method_info(shared, method)?;
    read_variadic_args(args, &signature)
}

fn args_pointer(args: &[JValue]) -> *const JValue {
    if args.is_empty() {
        std::ptr::null()
    } else {
        args.as_ptr()
    }
}

macro_rules! method_callbacks {
    ($plain:ident, $vector:ident, $array:ident, $field:ident, $ty:ty, $zero:expr, $is_static:expr) => {
        unsafe extern "C" fn $plain(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: ...
        ) -> $ty {
            let Some(shared) = shared_from_env(env) else {
                return $zero;
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return $zero;
            };
            let value = dispatch_method(
                &shared,
                env,
                receiver,
                method,
                $is_static,
                args_pointer(&values),
            );
            unsafe { value.$field as $ty }
        }

        unsafe extern "C" fn $vector(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: VaList,
        ) -> $ty {
            let Some(shared) = shared_from_env(env) else {
                return $zero;
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return $zero;
            };
            let value = dispatch_method(
                &shared,
                env,
                receiver,
                method,
                $is_static,
                args_pointer(&values),
            );
            unsafe { value.$field as $ty }
        }

        unsafe extern "C" fn $array(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: *const JValue,
        ) -> $ty {
            let Some(shared) = shared_from_env(env) else {
                return $zero;
            };
            let value = dispatch_method(&shared, env, receiver, method, $is_static, args);
            unsafe { value.$field as $ty }
        }
    };
}

macro_rules! void_method_callbacks {
    ($plain:ident, $vector:ident, $array:ident, $is_static:expr) => {
        unsafe extern "C" fn $plain(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: ...
        ) {
            let Some(shared) = shared_from_env(env) else {
                return;
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return;
            };
            dispatch_method(
                &shared,
                env,
                receiver,
                method,
                $is_static,
                args_pointer(&values),
            );
        }

        unsafe extern "C" fn $vector(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: VaList,
        ) {
            let Some(shared) = shared_from_env(env) else {
                return;
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return;
            };
            dispatch_method(
                &shared,
                env,
                receiver,
                method,
                $is_static,
                args_pointer(&values),
            );
        }

        unsafe extern "C" fn $array(
            env: *mut JniEnv,
            receiver: *mut c_void,
            method: *mut c_void,
            args: *const JValue,
        ) {
            let Some(shared) = shared_from_env(env) else {
                return;
            };
            dispatch_method(&shared, env, receiver, method, $is_static, args);
        }
    };
}

macro_rules! new_object_callbacks {
    ($plain:ident, $vector:ident, $array:ident) => {
        unsafe extern "C" fn $plain(
            env: *mut JniEnv,
            class: *mut c_void,
            method: *mut c_void,
            args: ...
        ) -> *mut c_void {
            let Some(shared) = shared_from_env(env) else {
                return std::ptr::null_mut();
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return std::ptr::null_mut();
            };
            dispatch_new_object(&shared, env, class, method, args_pointer(&values))
        }

        unsafe extern "C" fn $vector(
            env: *mut JniEnv,
            class: *mut c_void,
            method: *mut c_void,
            args: VaList,
        ) -> *mut c_void {
            let Some(shared) = shared_from_env(env) else {
                return std::ptr::null_mut();
            };
            let Some(values) = decode_variadic(&shared, method, args) else {
                return std::ptr::null_mut();
            };
            dispatch_new_object(&shared, env, class, method, args_pointer(&values))
        }

        unsafe extern "C" fn $array(
            env: *mut JniEnv,
            class: *mut c_void,
            method: *mut c_void,
            args: *const JValue,
        ) -> *mut c_void {
            let Some(shared) = shared_from_env(env) else {
                return std::ptr::null_mut();
            };
            dispatch_new_object(&shared, env, class, method, args)
        }
    };
}

method_callbacks!(
    call_object_method_ffi,
    call_object_method_v_ffi,
    call_object_method_a_ffi,
    l,
    *mut c_void,
    std::ptr::null_mut(),
    false
);
method_callbacks!(
    call_boolean_method_ffi,
    call_boolean_method_v_ffi,
    call_boolean_method_a_ffi,
    z,
    u8,
    0,
    false
);
method_callbacks!(
    call_byte_method_ffi,
    call_byte_method_v_ffi,
    call_byte_method_a_ffi,
    b,
    i8,
    0,
    false
);
method_callbacks!(
    call_char_method_ffi,
    call_char_method_v_ffi,
    call_char_method_a_ffi,
    c,
    u16,
    0,
    false
);
method_callbacks!(
    call_short_method_ffi,
    call_short_method_v_ffi,
    call_short_method_a_ffi,
    s,
    i16,
    0,
    false
);
method_callbacks!(
    call_int_method_ffi,
    call_int_method_v_ffi,
    call_int_method_a_ffi,
    i,
    i32,
    0,
    false
);
method_callbacks!(
    call_long_method_ffi,
    call_long_method_v_ffi,
    call_long_method_a_ffi,
    j,
    i64,
    0,
    false
);
method_callbacks!(
    call_float_method_ffi,
    call_float_method_v_ffi,
    call_float_method_a_ffi,
    f,
    f32,
    0.0,
    false
);
method_callbacks!(
    call_double_method_ffi,
    call_double_method_v_ffi,
    call_double_method_a_ffi,
    d,
    f64,
    0.0,
    false
);
void_method_callbacks!(
    call_void_method_ffi,
    call_void_method_v_ffi,
    call_void_method_a_ffi,
    false
);

method_callbacks!(
    call_static_object_method_ffi,
    call_static_object_method_v_ffi,
    call_static_object_method_a_ffi,
    l,
    *mut c_void,
    std::ptr::null_mut(),
    true
);
method_callbacks!(
    call_static_boolean_method_ffi,
    call_static_boolean_method_v_ffi,
    call_static_boolean_method_a_ffi,
    z,
    u8,
    0,
    true
);
method_callbacks!(
    call_static_byte_method_ffi,
    call_static_byte_method_v_ffi,
    call_static_byte_method_a_ffi,
    b,
    i8,
    0,
    true
);
method_callbacks!(
    call_static_char_method_ffi,
    call_static_char_method_v_ffi,
    call_static_char_method_a_ffi,
    c,
    u16,
    0,
    true
);
method_callbacks!(
    call_static_short_method_ffi,
    call_static_short_method_v_ffi,
    call_static_short_method_a_ffi,
    s,
    i16,
    0,
    true
);
method_callbacks!(
    call_static_int_method_ffi,
    call_static_int_method_v_ffi,
    call_static_int_method_a_ffi,
    i,
    i32,
    0,
    true
);
method_callbacks!(
    call_static_long_method_ffi,
    call_static_long_method_v_ffi,
    call_static_long_method_a_ffi,
    j,
    i64,
    0,
    true
);
method_callbacks!(
    call_static_float_method_ffi,
    call_static_float_method_v_ffi,
    call_static_float_method_a_ffi,
    f,
    f32,
    0.0,
    true
);
method_callbacks!(
    call_static_double_method_ffi,
    call_static_double_method_v_ffi,
    call_static_double_method_a_ffi,
    d,
    f64,
    0.0,
    true
);
void_method_callbacks!(
    call_static_void_method_ffi,
    call_static_void_method_v_ffi,
    call_static_void_method_a_ffi,
    true
);
new_object_callbacks!(new_object_ffi, new_object_v_ffi, new_object_a_ffi);

fn install_method_callbacks(table: &mut JniNativeInterface) -> Result<(), String> {
    set_function!(table, slot::NEW_OBJECT, new_object_ffi)?;
    set_function!(table, slot::NEW_OBJECT_V, new_object_v_ffi)?;
    set_function!(table, slot::NEW_OBJECT_A, new_object_a_ffi)?;
    set_function!(table, slot::CALL_OBJECT_METHOD, call_object_method_ffi)?;
    set_function!(table, slot::CALL_OBJECT_METHOD_V, call_object_method_v_ffi)?;
    set_function!(table, slot::CALL_OBJECT_METHOD_A, call_object_method_a_ffi)?;
    set_function!(table, slot::CALL_BOOLEAN_METHOD, call_boolean_method_ffi)?;
    set_function!(
        table,
        slot::CALL_BOOLEAN_METHOD_V,
        call_boolean_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_BOOLEAN_METHOD_A,
        call_boolean_method_a_ffi
    )?;
    set_function!(table, slot::CALL_BYTE_METHOD, call_byte_method_ffi)?;
    set_function!(table, slot::CALL_BYTE_METHOD_V, call_byte_method_v_ffi)?;
    set_function!(table, slot::CALL_BYTE_METHOD_A, call_byte_method_a_ffi)?;
    set_function!(table, slot::CALL_CHAR_METHOD, call_char_method_ffi)?;
    set_function!(table, slot::CALL_CHAR_METHOD_V, call_char_method_v_ffi)?;
    set_function!(table, slot::CALL_CHAR_METHOD_A, call_char_method_a_ffi)?;
    set_function!(table, slot::CALL_SHORT_METHOD, call_short_method_ffi)?;
    set_function!(table, slot::CALL_SHORT_METHOD_V, call_short_method_v_ffi)?;
    set_function!(table, slot::CALL_SHORT_METHOD_A, call_short_method_a_ffi)?;
    set_function!(table, slot::CALL_INT_METHOD, call_int_method_ffi)?;
    set_function!(table, slot::CALL_INT_METHOD_V, call_int_method_v_ffi)?;
    set_function!(table, slot::CALL_INT_METHOD_A, call_int_method_a_ffi)?;
    set_function!(table, slot::CALL_LONG_METHOD, call_long_method_ffi)?;
    set_function!(table, slot::CALL_LONG_METHOD_V, call_long_method_v_ffi)?;
    set_function!(table, slot::CALL_LONG_METHOD_A, call_long_method_a_ffi)?;
    set_function!(table, slot::CALL_FLOAT_METHOD, call_float_method_ffi)?;
    set_function!(table, slot::CALL_FLOAT_METHOD_V, call_float_method_v_ffi)?;
    set_function!(table, slot::CALL_FLOAT_METHOD_A, call_float_method_a_ffi)?;
    set_function!(table, slot::CALL_DOUBLE_METHOD, call_double_method_ffi)?;
    set_function!(table, slot::CALL_DOUBLE_METHOD_V, call_double_method_v_ffi)?;
    set_function!(table, slot::CALL_DOUBLE_METHOD_A, call_double_method_a_ffi)?;
    set_function!(table, slot::CALL_VOID_METHOD, call_void_method_ffi)?;
    set_function!(table, slot::CALL_VOID_METHOD_V, call_void_method_v_ffi)?;
    set_function!(table, slot::CALL_VOID_METHOD_A, call_void_method_a_ffi)?;
    set_function!(
        table,
        slot::CALL_STATIC_OBJECT_METHOD,
        call_static_object_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_OBJECT_METHOD_V,
        call_static_object_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_OBJECT_METHOD_A,
        call_static_object_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BOOLEAN_METHOD,
        call_static_boolean_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BOOLEAN_METHOD_V,
        call_static_boolean_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BOOLEAN_METHOD_A,
        call_static_boolean_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BYTE_METHOD,
        call_static_byte_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BYTE_METHOD_V,
        call_static_byte_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_BYTE_METHOD_A,
        call_static_byte_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_CHAR_METHOD,
        call_static_char_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_CHAR_METHOD_V,
        call_static_char_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_CHAR_METHOD_A,
        call_static_char_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_SHORT_METHOD,
        call_static_short_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_SHORT_METHOD_V,
        call_static_short_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_SHORT_METHOD_A,
        call_static_short_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_INT_METHOD,
        call_static_int_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_INT_METHOD_V,
        call_static_int_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_INT_METHOD_A,
        call_static_int_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_LONG_METHOD,
        call_static_long_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_LONG_METHOD_V,
        call_static_long_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_LONG_METHOD_A,
        call_static_long_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_FLOAT_METHOD,
        call_static_float_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_FLOAT_METHOD_V,
        call_static_float_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_FLOAT_METHOD_A,
        call_static_float_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_DOUBLE_METHOD,
        call_static_double_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_DOUBLE_METHOD_V,
        call_static_double_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_DOUBLE_METHOD_A,
        call_static_double_method_a_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_VOID_METHOD,
        call_static_void_method_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_VOID_METHOD_V,
        call_static_void_method_v_ffi
    )?;
    set_function!(
        table,
        slot::CALL_STATIC_VOID_METHOD_A,
        call_static_void_method_a_ffi
    )?;
    let aliases = [
        (
            slot::CALL_OBJECT_METHOD,
            slot::CALL_NONVIRTUAL_OBJECT_METHOD,
        ),
        (
            slot::CALL_BOOLEAN_METHOD,
            slot::CALL_NONVIRTUAL_BOOLEAN_METHOD,
        ),
        (slot::CALL_BYTE_METHOD, slot::CALL_NONVIRTUAL_BYTE_METHOD),
        (slot::CALL_CHAR_METHOD, slot::CALL_NONVIRTUAL_CHAR_METHOD),
        (slot::CALL_SHORT_METHOD, slot::CALL_NONVIRTUAL_SHORT_METHOD),
        (slot::CALL_INT_METHOD, slot::CALL_NONVIRTUAL_INT_METHOD),
        (slot::CALL_LONG_METHOD, slot::CALL_NONVIRTUAL_LONG_METHOD),
        (slot::CALL_FLOAT_METHOD, slot::CALL_NONVIRTUAL_FLOAT_METHOD),
        (
            slot::CALL_DOUBLE_METHOD,
            slot::CALL_NONVIRTUAL_DOUBLE_METHOD,
        ),
        (slot::CALL_VOID_METHOD, slot::CALL_NONVIRTUAL_VOID_METHOD),
    ];
    for (instance, nonvirtual) in aliases {
        for offset in 0..3 {
            let address = table
                .slot(instance + offset)
                .ok_or_else(|| "JNI method slot is unavailable".to_string())?;
            table.set_slot(nonvirtual + offset, address)?;
        }
    }
    Ok(())
}

unsafe extern "C" fn fatal_error_ffi(_env: *mut JniEnv, message: *const c_char) {
    if let Some(message) = read_c_bytes(message, MAX_CLASS_NAME_BYTES) {
        eprintln!("[JNI] FatalError: {}", String::from_utf8_lossy(&message));
    }
    std::process::abort();
}

unsafe extern "C" fn push_local_frame_ffi(_env: *mut JniEnv, capacity: i32) -> i32 {
    if capacity < 0 {
        JNI_EINVAL
    } else {
        JNI_OK
    }
}

unsafe extern "C" fn pop_local_frame_ffi(_env: *mut JniEnv, result: *mut c_void) -> *mut c_void {
    result
}

unsafe extern "C" fn get_superclass_ffi(env: *mut JniEnv, _class: *mut c_void) -> *mut c_void {
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut vm) = shared.vm.lock() else {
        return std::ptr::null_mut();
    };
    vm.class_handle("java/lang/Object").get() as *mut c_void
}

unsafe extern "C" fn from_reflected_method_ffi(
    _env: *mut JniEnv,
    method: *mut c_void,
) -> *mut c_void {
    method
}

unsafe extern "C" fn from_reflected_field_ffi(
    _env: *mut JniEnv,
    field: *mut c_void,
) -> *mut c_void {
    field
}

unsafe extern "C" fn to_reflected_method_ffi(
    _env: *mut JniEnv,
    _class: *mut c_void,
    method: *mut c_void,
    _is_static: u8,
) -> *mut c_void {
    method
}

unsafe extern "C" fn to_reflected_field_ffi(
    _env: *mut JniEnv,
    _class: *mut c_void,
    field: *mut c_void,
    _is_static: u8,
) -> *mut c_void {
    field
}

unsafe extern "C" fn get_string_critical_ffi(
    env: *mut JniEnv,
    string: *mut c_void,
    is_copy: *mut u8,
) -> *const u16 {
    if !is_copy.is_null() {
        *is_copy = 0;
    }
    with_string(env, string, |string| string.utf16().as_ptr()).unwrap_or(std::ptr::null())
}

unsafe extern "C" fn release_string_critical_ffi(
    _env: *mut JniEnv,
    _string: *mut c_void,
    _chars: *const u16,
) {
}

unsafe extern "C" fn get_primitive_array_critical_ffi(
    env: *mut JniEnv,
    array: *mut c_void,
    is_copy: *mut u8,
) -> *mut c_void {
    if !is_copy.is_null() {
        *is_copy = 0;
    }
    with_array(env, array as u64, |array| match array {
        Array::Boolean(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Byte(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Char(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Short(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Int(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Long(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Float(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Double(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        Array::Object(values) if !values.is_empty() => values.as_ptr() as *mut c_void,
        _ => std::ptr::null_mut(),
    })
    .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn release_primitive_array_critical_ffi(
    _env: *mut JniEnv,
    _array: *mut c_void,
    _elements: *mut c_void,
    _mode: i32,
) {
}

unsafe extern "C" fn new_direct_byte_buffer_ffi(
    env: *mut JniEnv,
    address: *mut c_void,
    capacity: i64,
) -> *mut c_void {
    if address.is_null() || capacity < 0 {
        return std::ptr::null_mut();
    }
    let Some(shared) = shared_from_env(env) else {
        return std::ptr::null_mut();
    };
    let Ok(mut buffers) = shared.direct_buffers.lock() else {
        return std::ptr::null_mut();
    };
    buffers.insert(address as usize, capacity);
    address
}

unsafe extern "C" fn get_direct_buffer_address_ffi(
    _env: *mut JniEnv,
    buffer: *mut c_void,
) -> *mut c_void {
    buffer
}

unsafe extern "C" fn get_direct_buffer_capacity_ffi(env: *mut JniEnv, buffer: *mut c_void) -> i64 {
    let Some(shared) = shared_from_env(env) else {
        return -1;
    };
    shared
        .direct_buffers
        .lock()
        .ok()
        .and_then(|buffers| buffers.get(&(buffer as usize)).copied())
        .unwrap_or(-1)
}

unsafe extern "C" fn monitor_enter_ffi(_env: *mut JniEnv, _object: *mut c_void) -> i32 {
    JNI_OK
}

unsafe extern "C" fn monitor_exit_ffi(_env: *mut JniEnv, _object: *mut c_void) -> i32 {
    JNI_OK
}

fn install_misc_callbacks(table: &mut JniNativeInterface) -> Result<(), String> {
    set_function!(table, slot::FATAL_ERROR, fatal_error_ffi)?;
    set_function!(table, slot::PUSH_LOCAL_FRAME, push_local_frame_ffi)?;
    set_function!(table, slot::POP_LOCAL_FRAME, pop_local_frame_ffi)?;
    set_function!(table, slot::GET_SUPERCLASS, get_superclass_ffi)?;
    set_function!(
        table,
        slot::FROM_REFLECTED_METHOD,
        from_reflected_method_ffi
    )?;
    set_function!(table, slot::FROM_REFLECTED_FIELD, from_reflected_field_ffi)?;
    set_function!(table, slot::TO_REFLECTED_METHOD, to_reflected_method_ffi)?;
    set_function!(table, slot::TO_REFLECTED_FIELD, to_reflected_field_ffi)?;
    set_function!(table, slot::GET_STRING_CRITICAL, get_string_critical_ffi)?;
    set_function!(
        table,
        slot::RELEASE_STRING_CRITICAL,
        release_string_critical_ffi
    )?;
    set_function!(
        table,
        slot::GET_PRIMITIVE_ARRAY_CRITICAL,
        get_primitive_array_critical_ffi
    )?;
    set_function!(
        table,
        slot::RELEASE_PRIMITIVE_ARRAY_CRITICAL,
        release_primitive_array_critical_ffi
    )?;
    set_function!(
        table,
        slot::NEW_DIRECT_BYTE_BUFFER,
        new_direct_byte_buffer_ffi
    )?;
    set_function!(
        table,
        slot::GET_DIRECT_BUFFER_ADDRESS,
        get_direct_buffer_address_ffi
    )?;
    set_function!(
        table,
        slot::GET_DIRECT_BUFFER_CAPACITY,
        get_direct_buffer_capacity_ffi
    )?;
    set_function!(table, slot::MONITOR_ENTER, monitor_enter_ffi)?;
    set_function!(table, slot::MONITOR_EXIT, monitor_exit_ffi)?;
    Ok(())
}

#[cfg(test)]
mod env_lookup_tests {
    use super::*;

    #[test]
    #[ignore = "benchmark"]
    fn bench_env_lookup_on_four_threads() {
        const CALLS: u32 = 500_000;
        let runtime = JniRuntime::new().unwrap();
        let run = |name: &str, call: fn(*mut JniEnv)| {
            let start = std::time::Instant::now();
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        let env = runtime.attach_current_thread().unwrap();
                        for _ in 0..CALLS {
                            call(env);
                        }
                        runtime.detach_current_thread().unwrap();
                    });
                }
            });
            println!("{name}, 4 threads: {:?}/op", start.elapsed() / CALLS);
        };
        run("env lookup", |env| {
            std::hint::black_box(shared_from_env(env).is_some());
        });
        run("ExceptionCheck", |env| {
            std::hint::black_box(unsafe { exception_check_ffi(env) });
        });
    }

    #[test]
    fn cached_environments_are_rejected_after_detach_and_vm_drop() {
        let first = JniRuntime::new().unwrap();
        let second = JniRuntime::new().unwrap();
        let first_env = first.attach_current_thread().unwrap();
        let second_env = second.attach_current_thread().unwrap();
        for _ in 0..2 {
            assert!(std::ptr::eq(
                shared_from_env(first_env).unwrap(),
                &*first.shared
            ));
            assert!(std::ptr::eq(
                shared_from_env(second_env).unwrap(),
                &*second.shared
            ));
        }
        second.detach_current_thread().unwrap();
        assert!(shared_from_env(second_env).is_none());
        assert!(shared_from_env(first_env).is_some());
        drop(first);
        assert!(shared_from_env(first_env).is_none());
    }

    #[test]
    fn arrays_are_passed_as_whole_handles() {
        use ParameterKind::{Byte, Int, Long, Object};
        assert_eq!(
            parameter_kinds("J[BLjava/lang/String;B[[I[Ljava/lang/String;I"),
            Some(vec![Long, Object, Object, Byte, Object, Object, Int])
        );
        assert_eq!(parameter_kinds("I["), None);
        assert_eq!(parameter_kinds("Ljava/lang/String"), None);
    }
}
