// SPDX-License-Identifier: Apache-2.0

//! Safe JNI VM, class, method and thread-state contracts.
//!
//! This is the host-side model used by the runtime port. Handles are opaque
//! integers; no guest function is called by this module. The C-compatible
//! JNI function tables and executable calls are composed separately.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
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
opaque_handle!(JArrayHandle);
opaque_handle!(JFieldId);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReferenceKind {
    Local,
    Global,
    WeakGlobal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResolvedHandle {
    Class(JObjectHandle),
    String(JStringHandle),
    Array(JArrayHandle),
    Object(JObjectHandle),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FieldValue {
    Boolean(bool),
    Byte(i8),
    Char(u16),
    Short(i16),
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(u64),
}

impl FieldValue {
    pub fn for_signature(signature: &str) -> FieldValue {
        match signature.as_bytes().first().copied() {
            Some(b'Z') => FieldValue::Boolean(false),
            Some(b'B') => FieldValue::Byte(0),
            Some(b'C') => FieldValue::Char(0),
            Some(b'S') => FieldValue::Short(0),
            Some(b'I') => FieldValue::Int(0),
            Some(b'J') => FieldValue::Long(0),
            Some(b'F') => FieldValue::Float(0.0),
            Some(b'D') => FieldValue::Double(0.0),
            _ => FieldValue::Object(0),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldDescriptor {
    pub class_name: String,
    pub name: String,
    pub signature: String,
    pub is_static: bool,
}

#[derive(Clone, Debug)]
pub struct Object {
    pub class: JObjectHandle,
    pub fields: HashMap<String, FieldValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Array {
    Boolean(Vec<u8>),
    Byte(Vec<i8>),
    Char(Vec<u16>),
    Short(Vec<i16>),
    Int(Vec<i32>),
    Long(Vec<i64>),
    Float(Vec<f32>),
    Double(Vec<f64>),
    Object(Vec<u64>),
}

impl Array {
    pub fn len(&self) -> usize {
        match self {
            Array::Boolean(values) => values.len(),
            Array::Byte(values) => values.len(),
            Array::Char(values) => values.len(),
            Array::Short(values) => values.len(),
            Array::Int(values) => values.len(),
            Array::Long(values) => values.len(),
            Array::Float(values) => values.len(),
            Array::Double(values) => values.len(),
            Array::Object(values) => values.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Reference {
    target: u64,
    kind: ReferenceKind,
}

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
    objects: HashMap<JObjectHandle, Object>,
    singletons: HashMap<String, JObjectHandle>,
    arrays: HashMap<JArrayHandle, Box<Array>>,
    references: HashMap<JObjectHandle, Reference>,
    fields: HashMap<JFieldId, FieldDescriptor>,
    field_keys: HashMap<(String, String, String, bool), JFieldId>,
    static_fields: HashMap<JFieldId, FieldValue>,
    named_static_fields: HashMap<(String, String), FieldValue>,
    /// A thread only sees its own exception.
    pending_exceptions: HashMap<ThreadId, JObjectHandle>,
    /// Whether any thread has one, for asking without the lock.
    exception_flag: Arc<AtomicBool>,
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
            objects: HashMap::new(),
            singletons: HashMap::new(),
            arrays: HashMap::new(),
            references: HashMap::new(),
            fields: HashMap::new(),
            field_keys: HashMap::new(),
            static_fields: HashMap::new(),
            named_static_fields: HashMap::new(),
            pending_exceptions: HashMap::new(),
            exception_flag: Arc::default(),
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

    pub fn resolve_handle(&self, raw: u64) -> Option<ResolvedHandle> {
        let mut current = raw;
        for _ in 0..64 {
            if let Some(reference) = self.references.get(&JObjectHandle::from_raw(current)) {
                current = reference.target;
                continue;
            }
            let object = JObjectHandle::from_raw(current);
            if self.class_handles.contains_key(&object) {
                return Some(ResolvedHandle::Class(object));
            }
            if self.strings.contains_key(&JStringHandle::from_raw(current)) {
                return Some(ResolvedHandle::String(JStringHandle::from_raw(current)));
            }
            if self.arrays.contains_key(&JArrayHandle::from_raw(current)) {
                return Some(ResolvedHandle::Array(JArrayHandle::from_raw(current)));
            }
            if self.objects.contains_key(&object) {
                return Some(ResolvedHandle::Object(object));
            }
            return None;
        }
        None
    }

    fn canonical_handle(&self, raw: u64) -> Option<u64> {
        self.resolve_handle(raw)?;
        let mut current = raw;
        for _ in 0..64 {
            if let Some(reference) = self.references.get(&JObjectHandle::from_raw(current)) {
                current = reference.target;
            } else {
                return Some(current);
            }
        }
        None
    }

    pub fn make_reference(&mut self, raw: u64, kind: ReferenceKind) -> Option<JObjectHandle> {
        let target = self.canonical_handle(raw)?;
        let handle = JObjectHandle::from_raw(allocate_handle());
        self.references.insert(handle, Reference { target, kind });
        Some(handle)
    }

    pub fn delete_reference(&mut self, raw: u64, kind: ReferenceKind) -> bool {
        let handle = JObjectHandle::from_raw(raw);
        let matches = self
            .references
            .get(&handle)
            .is_some_and(|reference| reference.kind == kind);
        if matches {
            self.references.remove(&handle);
        }
        matches
    }

    pub fn reference_kind(&self, raw: u64) -> Option<ReferenceKind> {
        if let Some(reference) = self.references.get(&JObjectHandle::from_raw(raw)) {
            return Some(reference.kind);
        }
        self.resolve_handle(raw).map(|_| ReferenceKind::Local)
    }

    pub fn is_same_object(&self, first: u64, second: u64) -> bool {
        if first == 0 || second == 0 {
            return first == second;
        }
        match (self.canonical_handle(first), self.canonical_handle(second)) {
            (Some(first), Some(second)) => first == second,
            _ => false,
        }
    }

    pub fn allocate_object(&mut self, class: JObjectHandle) -> Result<JObjectHandle, i32> {
        if self.class_name(class).is_none() {
            return Err(JNI_EINVAL);
        }
        let handle = JObjectHandle::from_raw(allocate_handle());
        self.objects.insert(
            handle,
            Object {
                class,
                fields: HashMap::new(),
            },
        );
        Ok(handle)
    }

    /// Frees an object that nothing refers to any more.
    pub fn discard_object(&mut self, raw: u64) {
        self.objects.remove(&JObjectHandle::from_raw(raw));
    }

    /// Frees an argument of a call that has returned, and the texts in it. As in
    /// Java, whatever Roblox holds a reference to stays.
    pub fn release_argument(&mut self, raw: u64) {
        let is_held = |vm: &Vm, target| vm.references.values().any(|one| one.target == target);
        if is_held(self, raw) {
            return;
        }
        self.strings.remove(&JStringHandle::from_raw(raw));
        let Some(object) = self.objects.remove(&JObjectHandle::from_raw(raw)) else {
            return;
        };
        for value in object.fields.into_values() {
            if let FieldValue::Object(text) = value {
                if !is_held(self, text) {
                    self.strings.remove(&JStringHandle::from_raw(text));
                }
            }
        }
    }

    /// How many texts and other objects there are, and the texts' size in bytes.
    pub fn usage(&self) -> (usize, usize, usize) {
        let bytes = self.strings.values().map(|text| {
            let utf16 = std::mem::size_of_val(text.utf16());
            utf16 + text.modified_utf8().len()
        });
        let others = self.objects.len() + self.arrays.len() + self.references.len();
        (self.strings.len(), others, bytes.sum())
    }

    pub fn singleton_object(&mut self, class_name: &str) -> Option<JObjectHandle> {
        if let Some(object) = self.singletons.get(class_name) {
            return Some(*object);
        }
        let class = self.class_handle(class_name);
        let object = self.allocate_object(class).ok()?;
        self.singletons.insert(class_name.to_string(), object);
        Some(object)
    }

    pub fn object_class(&self, raw: u64) -> Option<JObjectHandle> {
        let ResolvedHandle::Object(object) = self.resolve_handle(raw)? else {
            return None;
        };
        self.objects.get(&object).map(|object| object.class)
    }

    pub fn is_instance_of(&self, raw: u64, class: JObjectHandle) -> bool {
        let Some(class_name) = self.class_name(class) else {
            return false;
        };
        if class_name == "java/lang/Object" {
            return self.resolve_handle(raw).is_some();
        }
        if let Some(ResolvedHandle::String(_)) = self.resolve_handle(raw) {
            return class_name == "java/lang/String";
        }
        self.object_class(raw)
            .and_then(|object_class| self.class_name(object_class))
            == Some(class_name)
    }

    pub fn is_assignable_from(&self, sub: JObjectHandle, sup: JObjectHandle) -> bool {
        let (Some(sub), Some(sup)) = (self.class_name(sub), self.class_name(sup)) else {
            return false;
        };
        sub == sup || sup == "java/lang/Object"
    }

    pub fn field_id(
        &mut self,
        class_name: &str,
        name: &str,
        signature: &str,
        is_static: bool,
    ) -> Result<JFieldId, i32> {
        if !self.classes.contains_key(class_name) || signature.is_empty() {
            return Err(JNI_EINVAL);
        }
        let key = (
            class_name.to_string(),
            name.to_string(),
            signature.to_string(),
            is_static,
        );
        if let Some(id) = self.field_keys.get(&key) {
            return Ok(*id);
        }
        let id = JFieldId::from_raw(allocate_handle());
        self.fields.insert(
            id,
            FieldDescriptor {
                class_name: class_name.to_string(),
                name: name.to_string(),
                signature: signature.to_string(),
                is_static,
            },
        );
        self.field_keys.insert(key, id);
        if is_static {
            self.static_fields
                .insert(id, FieldValue::for_signature(signature));
        }
        Ok(id)
    }

    fn field_object(&self, raw: u64, field: JFieldId) -> Option<(JObjectHandle, FieldDescriptor)> {
        let ResolvedHandle::Object(object) = self.resolve_handle(raw)? else {
            return None;
        };
        let descriptor = self.fields.get(&field)?.clone();
        if descriptor.is_static
            || self.class_name(self.objects.get(&object)?.class)? != descriptor.class_name
        {
            return None;
        }
        Some((object, descriptor))
    }

    /// Objects made here rather than by Roblox's constructors carry no values of
    /// their own, so a missing one comes from the class's prepared singleton.
    fn stored_field(&self, object: JObjectHandle, name: &str) -> Option<FieldValue> {
        let object = self.objects.get(&object)?;
        object.fields.get(name).copied().or_else(|| {
            let prepared = self.singletons.get(self.class_name(object.class)?)?;
            self.objects.get(prepared)?.fields.get(name).copied()
        })
    }

    pub fn instance_field(&self, raw: u64, field: JFieldId) -> Option<FieldValue> {
        let (object, descriptor) = self.field_object(raw, field)?;
        let default = FieldValue::for_signature(&descriptor.signature);
        let stored = self
            .stored_field(object, &descriptor.name)
            .filter(|value| std::mem::discriminant(value) == std::mem::discriminant(&default));
        Some(stored.unwrap_or(default))
    }

    pub fn instance_field_named(&self, raw: u64, name: &str) -> Option<FieldValue> {
        let ResolvedHandle::Object(object) = self.resolve_handle(raw)? else {
            return None;
        };
        if let Some(value) = self.stored_field(object, name) {
            return Some(value);
        }
        let class_name = self.class_name(self.objects.get(&object)?.class)?;
        let field = self.fields.iter().find(|(_, descriptor)| {
            !descriptor.is_static && descriptor.class_name == class_name && descriptor.name == name
        })?;
        self.instance_field(raw, *field.0)
    }

    pub fn set_instance_field_named(
        &mut self,
        raw: u64,
        class_name: &str,
        name: &str,
        value: FieldValue,
    ) -> Result<(), i32> {
        let ResolvedHandle::Object(object) = self.resolve_handle(raw).ok_or(JNI_EINVAL)? else {
            return Err(JNI_EINVAL);
        };
        let actual_class = self
            .class_name(self.objects.get(&object).ok_or(JNI_EINVAL)?.class)
            .ok_or(JNI_EINVAL)?
            .to_string();
        if actual_class != class_name {
            return Err(JNI_EINVAL);
        }
        if let FieldValue::Object(target) = value {
            if target != 0 && self.resolve_handle(target).is_none() {
                return Err(JNI_EINVAL);
            }
        }
        self.objects
            .get_mut(&object)
            .ok_or(JNI_EINVAL)?
            .fields
            .insert(name.to_string(), value);
        Ok(())
    }

    pub fn set_instance_field(
        &mut self,
        raw: u64,
        field: JFieldId,
        value: FieldValue,
    ) -> Result<(), i32> {
        let (object, descriptor) = self.field_object(raw, field).ok_or(JNI_EINVAL)?;
        if let FieldValue::Object(target) = value {
            if target != 0 && self.resolve_handle(target).is_none() {
                return Err(JNI_EINVAL);
            }
        }
        let expected = FieldValue::for_signature(&descriptor.signature);
        if std::mem::discriminant(&expected) != std::mem::discriminant(&value) {
            return Err(JNI_EINVAL);
        }
        self.objects
            .get_mut(&object)
            .ok_or(JNI_EINVAL)?
            .fields
            .insert(descriptor.name, value);
        Ok(())
    }

    fn static_field_parts(
        &self,
        class: u64,
        field: JFieldId,
    ) -> Option<(JObjectHandle, FieldDescriptor)> {
        let ResolvedHandle::Class(class) = self.resolve_handle(class)? else {
            return None;
        };
        let descriptor = self.fields.get(&field)?.clone();
        if !descriptor.is_static || self.class_name(class)? != descriptor.class_name {
            return None;
        }
        Some((class, descriptor))
    }

    pub fn static_field(&self, class: u64, field: JFieldId) -> Option<FieldValue> {
        let (_, descriptor) = self.static_field_parts(class, field)?;
        let default = FieldValue::for_signature(&descriptor.signature);
        if let Some(value) = self
            .named_static_fields
            .get(&(descriptor.class_name.clone(), descriptor.name.clone()))
            .filter(|value| std::mem::discriminant(*value) == std::mem::discriminant(&default))
        {
            return Some(*value);
        }
        if let Some(value) = self.static_fields.get(&field) {
            return Some(*value);
        }
        Some(default)
    }

    pub fn static_field_named(&self, class: u64, name: &str) -> Option<FieldValue> {
        let ResolvedHandle::Class(class_handle) = self.resolve_handle(class)? else {
            return None;
        };
        let class_name = self.class_name(class_handle)?.to_string();
        if let Some(value) = self
            .named_static_fields
            .get(&(class_name.clone(), name.to_string()))
        {
            return Some(*value);
        }
        let field = self.fields.iter().find(|(_, descriptor)| {
            descriptor.is_static && descriptor.class_name == class_name && descriptor.name == name
        })?;
        self.static_field(class, *field.0)
    }

    pub fn set_static_field_named(
        &mut self,
        class: u64,
        class_name: &str,
        name: &str,
        value: FieldValue,
    ) -> Result<(), i32> {
        let ResolvedHandle::Class(class_handle) = self.resolve_handle(class).ok_or(JNI_EINVAL)?
        else {
            return Err(JNI_EINVAL);
        };
        let actual_class = self.class_name(class_handle).ok_or(JNI_EINVAL)?.to_string();
        if actual_class != class_name {
            return Err(JNI_EINVAL);
        }
        if let FieldValue::Object(target) = value {
            if target != 0 && self.resolve_handle(target).is_none() {
                return Err(JNI_EINVAL);
            }
        }
        self.named_static_fields
            .insert((class_name.to_string(), name.to_string()), value);
        Ok(())
    }

    pub fn set_static_field(
        &mut self,
        class: u64,
        field: JFieldId,
        value: FieldValue,
    ) -> Result<(), i32> {
        let (_, descriptor) = self.static_field_parts(class, field).ok_or(JNI_EINVAL)?;
        if let FieldValue::Object(target) = value {
            if target != 0 && self.resolve_handle(target).is_none() {
                return Err(JNI_EINVAL);
            }
        }
        let current = self
            .static_fields
            .get(&field)
            .copied()
            .unwrap_or_else(|| FieldValue::for_signature(&descriptor.signature));
        if std::mem::discriminant(&current) != std::mem::discriminant(&value) {
            return Err(JNI_EINVAL);
        }
        self.static_fields.insert(field, value);
        self.named_static_fields
            .insert((descriptor.class_name, descriptor.name), value);
        Ok(())
    }

    pub fn new_array(&mut self, array: Array) -> JArrayHandle {
        let handle = JArrayHandle::from_raw(allocate_handle());
        self.arrays.insert(handle, Box::new(array));
        handle
    }

    pub fn array(&self, raw: u64) -> Option<&Array> {
        let ResolvedHandle::Array(array) = self.resolve_handle(raw)? else {
            return None;
        };
        self.arrays.get(&array).map(Box::as_ref)
    }

    pub fn array_mut(&mut self, raw: u64) -> Option<&mut Array> {
        let ResolvedHandle::Array(array) = self.resolve_handle(raw)? else {
            return None;
        };
        self.arrays.get_mut(&array).map(|array| array.as_mut())
    }

    pub fn object_array_element(&self, raw: u64, index: usize) -> Option<u64> {
        match self.array(raw)? {
            Array::Object(values) => values.get(index).copied(),
            _ => None,
        }
    }

    pub fn set_object_array_element(
        &mut self,
        raw: u64,
        index: usize,
        value: u64,
    ) -> Result<(), i32> {
        if value != 0 && self.resolve_handle(value).is_none() {
            return Err(JNI_EINVAL);
        }
        match self.array_mut(raw).ok_or(JNI_EINVAL)? {
            Array::Object(values) => {
                let slot = values.get_mut(index).ok_or(JNI_EINVAL)?;
                *slot = value;
                Ok(())
            }
            _ => Err(JNI_EINVAL),
        }
    }

    pub fn throw(&mut self, raw: u64) -> Result<(), i32> {
        let target = self.canonical_handle(raw).ok_or(JNI_EINVAL)?;
        self.set_exception(JObjectHandle::from_raw(target));
        Ok(())
    }

    pub fn throw_new(&mut self, class: u64) -> Result<JObjectHandle, i32> {
        let Some(ResolvedHandle::Class(class)) = self.resolve_handle(class) else {
            return Err(JNI_EINVAL);
        };
        let object = self.allocate_object(class)?;
        self.set_exception(object);
        Ok(object)
    }

    fn set_exception(&mut self, object: JObjectHandle) {
        self.pending_exceptions
            .insert(std::thread::current().id(), object);
        self.exception_flag.store(true, Ordering::Release);
    }

    /// The current thread's exception.
    pub fn exception_occurred(&self) -> Option<JObjectHandle> {
        self.pending_exceptions
            .get(&std::thread::current().id())
            .copied()
    }

    /// Clears the current thread's exception.
    pub fn clear_exception(&mut self) {
        self.pending_exceptions.remove(&std::thread::current().id());
        let is_any_left = !self.pending_exceptions.is_empty();
        self.exception_flag.store(is_any_left, Ordering::Release);
    }

    pub fn exception_flag(&self) -> Arc<AtomicBool> {
        self.exception_flag.clone()
    }

    pub fn has_exception(&self) -> bool {
        self.exception_occurred().is_some()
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
    fn objects_references_fields_and_arrays_roundtrip() {
        let mut vm = Vm::new();
        let class = vm.class_handle("example/Test");
        let object = vm.allocate_object(class).unwrap();
        assert!(vm.is_instance_of(object.get(), class));
        let object_class = vm.class_handle("java/lang/Object");
        assert!(vm.is_instance_of(object.get(), object_class));
        assert_eq!(vm.object_class(object.get()), Some(class));

        let field = vm.field_id("example/Test", "count", "I", false).unwrap();
        assert_eq!(
            vm.instance_field(object.get(), field),
            Some(FieldValue::Int(0))
        );
        vm.set_instance_field(object.get(), field, FieldValue::Int(42))
            .unwrap();
        assert_eq!(
            vm.instance_field(object.get(), field),
            Some(FieldValue::Int(42))
        );
        assert!(vm
            .set_instance_field(object.get(), field, FieldValue::Long(42))
            .is_err());

        let static_field = vm.field_id("example/Test", "answer", "I", true).unwrap();
        assert_eq!(
            vm.static_field(class.get(), static_field),
            Some(FieldValue::Int(0))
        );
        vm.set_static_field(class.get(), static_field, FieldValue::Int(7))
            .unwrap();
        assert_eq!(
            vm.static_field(class.get(), static_field),
            Some(FieldValue::Int(7))
        );

        let global = vm
            .make_reference(object.get(), ReferenceKind::Global)
            .unwrap();
        assert!(vm.is_same_object(global.get(), object.get()));
        assert_eq!(vm.reference_kind(global.get()), Some(ReferenceKind::Global));
        assert_eq!(vm.object_class(global.get()), Some(class));
        assert!(!vm.delete_reference(global.get(), ReferenceKind::Local));
        assert!(vm.delete_reference(global.get(), ReferenceKind::Global));
        assert!(vm.resolve_handle(global.get()).is_none());

        let array = vm.new_array(Array::Object(vec![object.get(), 0]));
        let local = vm
            .make_reference(array.get(), ReferenceKind::Local)
            .unwrap();
        assert_eq!(vm.object_array_element(local.get(), 0), Some(object.get()));
        vm.set_object_array_element(local.get(), 1, object.get())
            .unwrap();
        assert_eq!(vm.object_array_element(local.get(), 1), Some(object.get()));
        let bytes = vm.new_array(Array::Byte(vec![1, 2]));
        assert!(vm
            .set_object_array_element(bytes.get(), 0, object.get())
            .is_err());
    }

    #[test]
    fn named_fields_survive_field_id_lookup_without_losing_types() {
        let mut vm = Vm::new();
        let class = vm.class_handle("example/Named");
        let object = vm.allocate_object(class).unwrap();
        vm.set_instance_field_named(
            object.get(),
            "example/Named",
            "value",
            FieldValue::Object(object.get()),
        )
        .unwrap();
        let object_field = vm
            .field_id("example/Named", "value", "Ljava/lang/String;", false)
            .unwrap();
        assert_eq!(
            vm.instance_field(object.get(), object_field),
            Some(FieldValue::Object(object.get()))
        );
        assert_eq!(
            vm.instance_field_named(object.get(), "value"),
            Some(FieldValue::Object(object.get()))
        );

        vm.set_instance_field_named(object.get(), "example/Named", "count", FieldValue::Int(9))
            .unwrap();
        let wrong_width = vm.field_id("example/Named", "count", "J", false).unwrap();
        assert_eq!(
            vm.instance_field(object.get(), wrong_width),
            Some(FieldValue::Long(0))
        );

        vm.set_static_field_named(class.get(), "example/Named", "answer", FieldValue::Int(7))
            .unwrap();
        let static_field = vm.field_id("example/Named", "answer", "I", true).unwrap();
        assert_eq!(
            vm.static_field(class.get(), static_field),
            Some(FieldValue::Int(7))
        );
    }

    #[test]
    fn arguments_are_freed_unless_roblox_holds_them() {
        let mut vm = Vm::new();
        let class = vm.class_handle("com/example/Params");
        let object = vm.allocate_object(class).unwrap().get();
        for name in ["held", "loose"] {
            let text = vm.new_string_utf(name.as_bytes()).get();
            vm.set_instance_field_named(
                object,
                "com/example/Params",
                name,
                FieldValue::Object(text),
            )
            .unwrap();
            if name == "held" {
                vm.make_reference(text, ReferenceKind::Global).unwrap();
            }
        }
        let reference = vm.make_reference(object, ReferenceKind::Global).unwrap();
        vm.release_argument(object);
        assert_eq!(vm.string_count(), 2);
        assert!(vm.delete_reference(reference.get(), ReferenceKind::Global));
        vm.release_argument(object);
        assert_eq!(vm.string_count(), 1);
        assert!(vm.resolve_handle(object).is_none());
    }

    #[test]
    fn pending_exceptions_are_explicit_and_clearable() {
        let mut vm = Vm::new();
        let class = vm.class_handle("java/lang/RuntimeException");
        let exception = vm.throw_new(class.get()).unwrap();
        assert!(vm.has_exception() && vm.exception_flag().load(Ordering::Acquire));
        assert_eq!(vm.exception_occurred(), Some(exception));
        vm.clear_exception();
        assert!(!vm.has_exception() && !vm.exception_flag().load(Ordering::Acquire));

        vm.throw_new(class.get()).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert!(!vm.has_exception());
                vm.clear_exception();
            });
        });
        assert!(vm.has_exception() && vm.exception_flag().load(Ordering::Acquire));
        vm.clear_exception();
        assert!(vm.throw(999_999).is_err());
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
