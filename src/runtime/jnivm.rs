// SPDX-License-Identifier: Apache-2.0

//! Safe JNI VM, class, method and thread-state contracts.
//!
//! This is the host-side model used by the runtime port. Handles are opaque
//! integers; no guest function is called by this module. The C-compatible
//! JNI function tables and executable calls are composed separately.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;

pub use super::jni_string::JString;

pub const JNI_OK: i32 = 0;
pub const JNI_ERR: i32 = -1;
pub const JNI_EDETACHED: i32 = -2;
pub const JNI_EVERSION: i32 = -3;
pub const JNI_ENOMEM: i32 = -4;
pub const JNI_EEXIST: i32 = -5;
pub const JNI_EINVAL: i32 = -6;
pub const JNI_VERSION_1_1: i32 = 0x0001_0001;
pub const JNI_VERSION_1_2: i32 = 0x0001_0002;
pub const JNI_VERSION_1_4: i32 = 0x0001_0004;
pub const JNI_VERSION_1_6: i32 = 0x0001_0006;

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

pub fn is_supported_version(version: i32) -> bool {
    matches!(
        version,
        JNI_VERSION_1_1 | JNI_VERSION_1_2 | JNI_VERSION_1_4 | JNI_VERSION_1_6
    )
}

fn allocate_handle() -> u64 {
    NEXT_HANDLE.fetch_add(1, Ordering::Relaxed)
}

macro_rules! opaque_handle {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub struct $name(u64);

        impl $name {
            pub fn get(self) -> u64 {
                self.0
            }

            pub fn from_raw(value: u64) -> Self {
                Self(value)
            }
        }
    };
}

opaque_handle!(JavaVmHandle);
opaque_handle!(JniEnvHandle);
opaque_handle!(JObjectHandle);
opaque_handle!(JMethodId);
opaque_handle!(JStringHandle);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MethodDescriptor {
    pub name: String,
    pub signature: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NativeMethod {
    pub name: String,
    pub signature: String,
    pub function: usize,
}

pub struct Class {
    name: String,
    methods: HashMap<(String, String), JMethodId>,
    native_methods: HashMap<(String, String), NativeMethod>,
}

impl Class {
    fn new(name: &str) -> Class {
        Class {
            name: name.to_string(),
            methods: HashMap::new(),
            native_methods: HashMap::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn method_count(&self) -> usize {
        self.methods.len()
    }

    pub fn native_method_count(&self) -> usize {
        self.native_methods.len()
    }
}

pub struct Vm {
    java_vm: JavaVmHandle,
    classes: HashMap<String, Class>,
    class_handles: HashMap<JObjectHandle, String>,
    class_keys: HashMap<String, JObjectHandle>,
    methods: HashMap<JMethodId, MethodDescriptor>,
    method_keys: HashMap<(String, String), JMethodId>,
    strings: HashMap<JStringHandle, Box<JString>>,
    attachments: HashMap<ThreadId, JniEnvHandle>,
}

impl Vm {
    pub fn new() -> Vm {
        Vm {
            java_vm: JavaVmHandle(allocate_handle()),
            classes: HashMap::new(),
            class_handles: HashMap::new(),
            class_keys: HashMap::new(),
            methods: HashMap::new(),
            method_keys: HashMap::new(),
            strings: HashMap::new(),
            attachments: HashMap::new(),
        }
    }

    pub fn java_vm(&self) -> JavaVmHandle {
        self.java_vm
    }

    pub fn register_class(&mut self, name: &str) -> &mut Class {
        self.classes
            .entry(name.to_string())
            .or_insert_with(|| Class::new(name))
    }

    pub fn find_class(&self, name: &str) -> Option<&Class> {
        self.classes.get(name)
    }

    pub fn class_count(&self) -> usize {
        self.classes.len()
    }

    pub fn class_handle(&mut self, name: &str) -> JObjectHandle {
        self.register_class(name);
        if let Some(handle) = self.class_keys.get(name) {
            return *handle;
        }
        let handle = JObjectHandle(allocate_handle());
        self.class_keys.insert(name.to_string(), handle);
        self.class_handles.insert(handle, name.to_string());
        handle
    }

    pub fn class_name(&self, handle: JObjectHandle) -> Option<&str> {
        self.class_handles.get(&handle).map(String::as_str)
    }

    pub fn get_method_id(
        &mut self,
        class_name: &str,
        name: &str,
        signature: &str,
    ) -> Result<JMethodId, i32> {
        if !self.classes.contains_key(class_name) {
            return Err(JNI_EINVAL);
        }
        let key = (name.to_string(), signature.to_string());
        let id = if let Some(id) = self.method_keys.get(&key) {
            *id
        } else {
            let id = JMethodId(allocate_handle());
            self.methods.insert(
                id,
                MethodDescriptor {
                    name: name.to_string(),
                    signature: signature.to_string(),
                },
            );
            self.method_keys.insert(key.clone(), id);
            id
        };
        self.classes
            .get_mut(class_name)
            .ok_or(JNI_EINVAL)?
            .methods
            .insert(key, id);
        Ok(id)
    }

    pub fn find_method(&self, class_name: &str, name: &str, signature: &str) -> Option<JMethodId> {
        self.classes
            .get(class_name)?
            .methods
            .get(&(name.to_string(), signature.to_string()))
            .copied()
    }

    pub fn method_descriptor(&self, id: JMethodId) -> Option<&MethodDescriptor> {
        self.methods.get(&id)
    }

    pub fn register_natives(
        &mut self,
        class_name: &str,
        methods: &[NativeMethod],
    ) -> Result<(), i32> {
        if methods.is_empty() {
            return Ok(());
        }
        let class = self.classes.get_mut(class_name).ok_or(JNI_EINVAL)?;
        for method in methods {
            class.native_methods.insert(
                (method.name.clone(), method.signature.clone()),
                method.clone(),
            );
        }
        Ok(())
    }

    pub fn native_method(
        &self,
        class_name: &str,
        name: &str,
        signature: &str,
    ) -> Option<&NativeMethod> {
        self.classes
            .get(class_name)?
            .native_methods
            .get(&(name.to_string(), signature.to_string()))
    }

    pub fn unregister_natives(&mut self, class_name: &str) -> Result<(), i32> {
        let class = self.classes.get_mut(class_name).ok_or(JNI_EINVAL)?;
        class.native_methods.clear();
        Ok(())
    }

    pub fn new_string_utf(&mut self, input: &[u8]) -> JStringHandle {
        self.insert_string(JString::from_modified_utf8(input))
    }

    pub fn new_string_utf16(&mut self, input: &[u16]) -> JStringHandle {
        self.insert_string(JString::from_utf16(input))
    }

    fn insert_string(&mut self, string: JString) -> JStringHandle {
        let handle = JStringHandle(allocate_handle());
        self.strings.insert(handle, Box::new(string));
        handle
    }

    pub fn string(&self, handle: JStringHandle) -> Option<&JString> {
        self.strings.get(&handle).map(Box::as_ref)
    }

    pub fn string_count(&self) -> usize {
        self.strings.len()
    }

    pub fn attach_current_thread(&mut self, thread: ThreadId) -> JniEnvHandle {
        if let Some(handle) = self.attachments.get(&thread) {
            return *handle;
        }
        let handle = JniEnvHandle(allocate_handle());
        self.attachments.insert(thread, handle);
        handle
    }

    pub fn get_env(&self, thread: ThreadId, version: i32) -> Result<JniEnvHandle, i32> {
        if !is_supported_version(version) {
            return Err(JNI_EVERSION);
        }
        self.attachments.get(&thread).copied().ok_or(JNI_EDETACHED)
    }

    pub fn detach_current_thread(&mut self, thread: ThreadId) -> Result<(), i32> {
        self.attachments
            .remove(&thread)
            .map(|_| ())
            .ok_or(JNI_EDETACHED)
    }

    pub fn is_attached(&self, thread: ThreadId) -> bool {
        self.attachments.contains_key(&thread)
    }
}

impl Default for Vm {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_and_method_ids_are_interned() {
        let mut vm = Vm::new();
        vm.register_class("example/First");
        vm.register_class("example/Second");
        vm.register_class("example/First");
        assert_eq!(vm.class_count(), 2);
        assert_eq!(
            vm.find_class("example/First").unwrap().name(),
            "example/First"
        );
        assert!(vm.find_class("missing").is_none());

        let first = vm.get_method_id("example/First", "run", "()V").unwrap();
        let second = vm.get_method_id("example/Second", "run", "()V").unwrap();
        assert_eq!(first, second);
        assert_eq!(vm.find_method("example/First", "run", "()V"), Some(first));
        assert_eq!(vm.method_descriptor(first).unwrap().name, "run");
        assert_eq!(vm.method_descriptor(first).unwrap().signature, "()V");
        assert_eq!(vm.get_method_id("missing", "run", "()V"), Err(JNI_EINVAL));
        let handle = vm.class_handle("example/First");
        assert_eq!(vm.class_handle("example/First"), handle);
        assert_eq!(vm.class_name(handle), Some("example/First"));
        assert!(vm.class_name(JObjectHandle(999_999)).is_none());
    }

    #[test]
    fn native_registration_and_removal_are_scoped_to_a_class() {
        let mut vm = Vm::new();
        assert_eq!(vm.register_natives("missing", &[]), Ok(()));
        vm.register_class("example/Native");
        let methods = [NativeMethod {
            name: "run".to_string(),
            signature: "()V".to_string(),
            function: 0x1234,
        }];
        vm.register_natives("example/Native", &methods).unwrap();
        assert_eq!(
            vm.native_method("example/Native", "run", "()V"),
            Some(&methods[0])
        );
        assert_eq!(
            vm.find_class("example/Native")
                .unwrap()
                .native_method_count(),
            1
        );
        vm.unregister_natives("example/Native").unwrap();
        assert!(vm.native_method("example/Native", "run", "()V").is_none());
        assert_eq!(vm.unregister_natives("missing"), Err(JNI_EINVAL));
    }

    #[test]
    fn strings_have_stable_handles_and_both_representations() {
        let mut vm = Vm::new();
        let first = vm.new_string_utf(b"hello");
        let second = vm.new_string_utf16(&[0xd83d, 0xde00]);
        assert_ne!(first, second);
        assert_eq!(vm.string_count(), 2);
        assert_eq!(vm.string(first).unwrap().utf8(), "hello");
        assert_eq!(vm.string(second).unwrap().utf8(), "😀");
        let chars = vm.string(first).unwrap().modified_utf8().as_ptr();
        for index in 0..128 {
            vm.new_string_utf(format!("string-{index}").as_bytes());
        }
        assert_eq!(vm.string(first).unwrap().modified_utf8().as_ptr(), chars);
        assert!(vm.string(JStringHandle(999_999)).is_none());
    }

    #[test]
    fn attachment_is_per_thread_and_detach_is_checked() {
        let mut vm = Vm::new();
        let thread = std::thread::current().id();
        let other = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let env = vm.attach_current_thread(thread);
        assert_eq!(vm.attach_current_thread(thread), env);
        assert_eq!(vm.get_env(thread, JNI_VERSION_1_6), Ok(env));
        assert_eq!(vm.get_env(thread, 0), Err(JNI_EVERSION));
        assert_eq!(vm.get_env(other, JNI_VERSION_1_6), Err(JNI_EDETACHED));
        assert_eq!(vm.detach_current_thread(other), Err(JNI_EDETACHED));
        assert!(vm.is_attached(thread));
        assert_eq!(vm.detach_current_thread(thread), Ok(()));
        assert!(!vm.is_attached(thread));
        assert_eq!(vm.get_env(thread, JNI_VERSION_1_6), Err(JNI_EDETACHED));
    }
}
