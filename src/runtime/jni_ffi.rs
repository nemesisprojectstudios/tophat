// SPDX-License-Identifier: Apache-2.0

//! C-compatible JNI layouts and inspection-only stub tables.
//!
//! Slot order follows the standard JNI native and invocation interfaces. The
//! arrays use pointer-sized words so their C layout is exact on the supported
//! 64-bit targets. These stubs are for layout tests and bring-up only; they do
//! not implement a VM or permit guest execution.

use std::os::raw::c_char;

pub const NATIVE_SLOT_COUNT: usize = 234;
pub const INVOKE_SLOT_COUNT: usize = 8;

pub mod slot {
    pub const RESERVED0: usize = 0;
    pub const RESERVED1: usize = 1;
    pub const RESERVED2: usize = 2;
    pub const RESERVED3: usize = 3;
    pub const GET_VERSION: usize = 4;
    pub const DEFINE_CLASS: usize = 5;
    pub const FIND_CLASS: usize = 6;
    pub const FROM_REFLECTED_METHOD: usize = 7;
    pub const FROM_REFLECTED_FIELD: usize = 8;
    pub const TO_REFLECTED_METHOD: usize = 9;
    pub const GET_SUPERCLASS: usize = 10;
    pub const IS_ASSIGNABLE_FROM: usize = 11;
    pub const TO_REFLECTED_FIELD: usize = 12;
    pub const THROW: usize = 13;
    pub const THROW_NEW: usize = 14;
    pub const EXCEPTION_OCCURRED: usize = 15;
    pub const EXCEPTION_DESCRIBE: usize = 16;
    pub const EXCEPTION_CLEAR: usize = 17;
    pub const FATAL_ERROR: usize = 18;
    pub const PUSH_LOCAL_FRAME: usize = 19;
    pub const POP_LOCAL_FRAME: usize = 20;
    pub const NEW_GLOBAL_REF: usize = 21;
    pub const DELETE_GLOBAL_REF: usize = 22;
    pub const DELETE_LOCAL_REF: usize = 23;
    pub const IS_SAME_OBJECT: usize = 24;
    pub const NEW_LOCAL_REF: usize = 25;
    pub const ENSURE_LOCAL_CAPACITY: usize = 26;
    pub const ALLOC_OBJECT: usize = 27;
    pub const NEW_OBJECT: usize = 28;
    pub const NEW_OBJECT_V: usize = 29;
    pub const NEW_OBJECT_A: usize = 30;
    pub const GET_OBJECT_CLASS: usize = 31;
    pub const IS_INSTANCE_OF: usize = 32;
    pub const GET_METHOD_ID: usize = 33;
    pub const CALL_OBJECT_METHOD: usize = 34;
    pub const CALL_OBJECT_METHOD_V: usize = 35;
    pub const CALL_OBJECT_METHOD_A: usize = 36;
    pub const CALL_BOOLEAN_METHOD: usize = 37;
    pub const CALL_BOOLEAN_METHOD_V: usize = 38;
    pub const CALL_BOOLEAN_METHOD_A: usize = 39;
    pub const CALL_BYTE_METHOD: usize = 40;
    pub const CALL_BYTE_METHOD_V: usize = 41;
    pub const CALL_BYTE_METHOD_A: usize = 42;
    pub const CALL_CHAR_METHOD: usize = 43;
    pub const CALL_CHAR_METHOD_V: usize = 44;
    pub const CALL_CHAR_METHOD_A: usize = 45;
    pub const CALL_SHORT_METHOD: usize = 46;
    pub const CALL_SHORT_METHOD_V: usize = 47;
    pub const CALL_SHORT_METHOD_A: usize = 48;
    pub const CALL_INT_METHOD: usize = 49;
    pub const CALL_INT_METHOD_V: usize = 50;
    pub const CALL_INT_METHOD_A: usize = 51;
    pub const CALL_LONG_METHOD: usize = 52;
    pub const CALL_LONG_METHOD_V: usize = 53;
    pub const CALL_LONG_METHOD_A: usize = 54;
    pub const CALL_FLOAT_METHOD: usize = 55;
    pub const CALL_FLOAT_METHOD_V: usize = 56;
    pub const CALL_FLOAT_METHOD_A: usize = 57;
    pub const CALL_DOUBLE_METHOD: usize = 58;
    pub const CALL_DOUBLE_METHOD_V: usize = 59;
    pub const CALL_DOUBLE_METHOD_A: usize = 60;
    pub const CALL_VOID_METHOD: usize = 61;
    pub const CALL_VOID_METHOD_V: usize = 62;
    pub const CALL_VOID_METHOD_A: usize = 63;
    pub const CALL_NONVIRTUAL_OBJECT_METHOD: usize = 64;
    pub const CALL_NONVIRTUAL_OBJECT_METHOD_V: usize = 65;
    pub const CALL_NONVIRTUAL_OBJECT_METHOD_A: usize = 66;
    pub const CALL_NONVIRTUAL_BOOLEAN_METHOD: usize = 67;
    pub const CALL_NONVIRTUAL_BOOLEAN_METHOD_V: usize = 68;
    pub const CALL_NONVIRTUAL_BOOLEAN_METHOD_A: usize = 69;
    pub const CALL_NONVIRTUAL_BYTE_METHOD: usize = 70;
    pub const CALL_NONVIRTUAL_BYTE_METHOD_V: usize = 71;
    pub const CALL_NONVIRTUAL_BYTE_METHOD_A: usize = 72;
    pub const CALL_NONVIRTUAL_CHAR_METHOD: usize = 73;
    pub const CALL_NONVIRTUAL_CHAR_METHOD_V: usize = 74;
    pub const CALL_NONVIRTUAL_CHAR_METHOD_A: usize = 75;
    pub const CALL_NONVIRTUAL_SHORT_METHOD: usize = 76;
    pub const CALL_NONVIRTUAL_SHORT_METHOD_V: usize = 77;
    pub const CALL_NONVIRTUAL_SHORT_METHOD_A: usize = 78;
    pub const CALL_NONVIRTUAL_INT_METHOD: usize = 79;
    pub const CALL_NONVIRTUAL_INT_METHOD_V: usize = 80;
    pub const CALL_NONVIRTUAL_INT_METHOD_A: usize = 81;
    pub const CALL_NONVIRTUAL_LONG_METHOD: usize = 82;
    pub const CALL_NONVIRTUAL_LONG_METHOD_V: usize = 83;
    pub const CALL_NONVIRTUAL_LONG_METHOD_A: usize = 84;
    pub const CALL_NONVIRTUAL_FLOAT_METHOD: usize = 85;
    pub const CALL_NONVIRTUAL_FLOAT_METHOD_V: usize = 86;
    pub const CALL_NONVIRTUAL_FLOAT_METHOD_A: usize = 87;
    pub const CALL_NONVIRTUAL_DOUBLE_METHOD: usize = 88;
    pub const CALL_NONVIRTUAL_DOUBLE_METHOD_V: usize = 89;
    pub const CALL_NONVIRTUAL_DOUBLE_METHOD_A: usize = 90;
    pub const CALL_NONVIRTUAL_VOID_METHOD: usize = 91;
    pub const CALL_NONVIRTUAL_VOID_METHOD_V: usize = 92;
    pub const CALL_NONVIRTUAL_VOID_METHOD_A: usize = 93;
    pub const GET_FIELD_ID: usize = 94;
    pub const GET_OBJECT_FIELD: usize = 95;
    pub const GET_BOOLEAN_FIELD: usize = 96;
    pub const GET_BYTE_FIELD: usize = 97;
    pub const GET_CHAR_FIELD: usize = 98;
    pub const GET_SHORT_FIELD: usize = 99;
    pub const GET_INT_FIELD: usize = 100;
    pub const GET_LONG_FIELD: usize = 101;
    pub const GET_FLOAT_FIELD: usize = 102;
    pub const GET_DOUBLE_FIELD: usize = 103;
    pub const SET_OBJECT_FIELD: usize = 104;
    pub const SET_BOOLEAN_FIELD: usize = 105;
    pub const SET_BYTE_FIELD: usize = 106;
    pub const SET_CHAR_FIELD: usize = 107;
    pub const SET_SHORT_FIELD: usize = 108;
    pub const SET_INT_FIELD: usize = 109;
    pub const SET_LONG_FIELD: usize = 110;
    pub const SET_FLOAT_FIELD: usize = 111;
    pub const SET_DOUBLE_FIELD: usize = 112;
    pub const GET_STATIC_METHOD_ID: usize = 113;
    pub const CALL_STATIC_OBJECT_METHOD: usize = 114;
    pub const CALL_STATIC_OBJECT_METHOD_V: usize = 115;
    pub const CALL_STATIC_OBJECT_METHOD_A: usize = 116;
    pub const CALL_STATIC_BOOLEAN_METHOD: usize = 117;
    pub const CALL_STATIC_BOOLEAN_METHOD_V: usize = 118;
    pub const CALL_STATIC_BOOLEAN_METHOD_A: usize = 119;
    pub const CALL_STATIC_BYTE_METHOD: usize = 120;
    pub const CALL_STATIC_BYTE_METHOD_V: usize = 121;
    pub const CALL_STATIC_BYTE_METHOD_A: usize = 122;
    pub const CALL_STATIC_CHAR_METHOD: usize = 123;
    pub const CALL_STATIC_CHAR_METHOD_V: usize = 124;
    pub const CALL_STATIC_CHAR_METHOD_A: usize = 125;
    pub const CALL_STATIC_SHORT_METHOD: usize = 126;
    pub const CALL_STATIC_SHORT_METHOD_V: usize = 127;
    pub const CALL_STATIC_SHORT_METHOD_A: usize = 128;
    pub const CALL_STATIC_INT_METHOD: usize = 129;
    pub const CALL_STATIC_INT_METHOD_V: usize = 130;
    pub const CALL_STATIC_INT_METHOD_A: usize = 131;
    pub const CALL_STATIC_LONG_METHOD: usize = 132;
    pub const CALL_STATIC_LONG_METHOD_V: usize = 133;
    pub const CALL_STATIC_LONG_METHOD_A: usize = 134;
    pub const CALL_STATIC_FLOAT_METHOD: usize = 135;
    pub const CALL_STATIC_FLOAT_METHOD_V: usize = 136;
    pub const CALL_STATIC_FLOAT_METHOD_A: usize = 137;
    pub const CALL_STATIC_DOUBLE_METHOD: usize = 138;
    pub const CALL_STATIC_DOUBLE_METHOD_V: usize = 139;
    pub const CALL_STATIC_DOUBLE_METHOD_A: usize = 140;
    pub const CALL_STATIC_VOID_METHOD: usize = 141;
    pub const CALL_STATIC_VOID_METHOD_V: usize = 142;
    pub const CALL_STATIC_VOID_METHOD_A: usize = 143;
    pub const GET_STATIC_FIELD_ID: usize = 144;
    pub const GET_STATIC_OBJECT_FIELD: usize = 145;
    pub const GET_STATIC_BOOLEAN_FIELD: usize = 146;
    pub const GET_STATIC_BYTE_FIELD: usize = 147;
    pub const GET_STATIC_CHAR_FIELD: usize = 148;
    pub const GET_STATIC_SHORT_FIELD: usize = 149;
    pub const GET_STATIC_INT_FIELD: usize = 150;
    pub const GET_STATIC_LONG_FIELD: usize = 151;
    pub const GET_STATIC_FLOAT_FIELD: usize = 152;
    pub const GET_STATIC_DOUBLE_FIELD: usize = 153;
    pub const SET_STATIC_OBJECT_FIELD: usize = 154;
    pub const SET_STATIC_BOOLEAN_FIELD: usize = 155;
    pub const SET_STATIC_BYTE_FIELD: usize = 156;
    pub const SET_STATIC_CHAR_FIELD: usize = 157;
    pub const SET_STATIC_SHORT_FIELD: usize = 158;
    pub const SET_STATIC_INT_FIELD: usize = 159;
    pub const SET_STATIC_LONG_FIELD: usize = 160;
    pub const SET_STATIC_FLOAT_FIELD: usize = 161;
    pub const SET_STATIC_DOUBLE_FIELD: usize = 162;
    pub const NEW_STRING: usize = 163;
    pub const GET_STRING_LENGTH: usize = 164;
    pub const GET_STRING_CHARS: usize = 165;
    pub const RELEASE_STRING_CHARS: usize = 166;
    pub const NEW_STRING_UTF: usize = 167;
    pub const GET_STRING_UTF_LENGTH: usize = 168;
    pub const GET_STRING_UTF_CHARS: usize = 169;
    pub const RELEASE_STRING_UTF_CHARS: usize = 170;
    pub const GET_ARRAY_LENGTH: usize = 171;
    pub const NEW_OBJECT_ARRAY: usize = 172;
    pub const GET_OBJECT_ARRAY_ELEMENT: usize = 173;
    pub const SET_OBJECT_ARRAY_ELEMENT: usize = 174;
    pub const NEW_BOOLEAN_ARRAY: usize = 175;
    pub const NEW_BYTE_ARRAY: usize = 176;
    pub const NEW_CHAR_ARRAY: usize = 177;
    pub const NEW_SHORT_ARRAY: usize = 178;
    pub const NEW_INT_ARRAY: usize = 179;
    pub const NEW_LONG_ARRAY: usize = 180;
    pub const NEW_FLOAT_ARRAY: usize = 181;
    pub const NEW_DOUBLE_ARRAY: usize = 182;
    pub const GET_BOOLEAN_ARRAY_ELEMENTS: usize = 183;
    pub const GET_BYTE_ARRAY_ELEMENTS: usize = 184;
    pub const GET_CHAR_ARRAY_ELEMENTS: usize = 185;
    pub const GET_SHORT_ARRAY_ELEMENTS: usize = 186;
    pub const GET_INT_ARRAY_ELEMENTS: usize = 187;
    pub const GET_LONG_ARRAY_ELEMENTS: usize = 188;
    pub const GET_FLOAT_ARRAY_ELEMENTS: usize = 189;
    pub const GET_DOUBLE_ARRAY_ELEMENTS: usize = 190;
    pub const RELEASE_BOOLEAN_ARRAY_ELEMENTS: usize = 191;
    pub const RELEASE_BYTE_ARRAY_ELEMENTS: usize = 192;
    pub const RELEASE_CHAR_ARRAY_ELEMENTS: usize = 193;
    pub const RELEASE_SHORT_ARRAY_ELEMENTS: usize = 194;
    pub const RELEASE_INT_ARRAY_ELEMENTS: usize = 195;
    pub const RELEASE_LONG_ARRAY_ELEMENTS: usize = 196;
    pub const RELEASE_FLOAT_ARRAY_ELEMENTS: usize = 197;
    pub const RELEASE_DOUBLE_ARRAY_ELEMENTS: usize = 198;
    pub const GET_BOOLEAN_ARRAY_REGION: usize = 199;
    pub const GET_BYTE_ARRAY_REGION: usize = 200;
    pub const GET_CHAR_ARRAY_REGION: usize = 201;
    pub const GET_SHORT_ARRAY_REGION: usize = 202;
    pub const GET_INT_ARRAY_REGION: usize = 203;
    pub const GET_LONG_ARRAY_REGION: usize = 204;
    pub const GET_FLOAT_ARRAY_REGION: usize = 205;
    pub const GET_DOUBLE_ARRAY_REGION: usize = 206;
    pub const SET_BOOLEAN_ARRAY_REGION: usize = 207;
    pub const SET_BYTE_ARRAY_REGION: usize = 208;
    pub const SET_CHAR_ARRAY_REGION: usize = 209;
    pub const SET_SHORT_ARRAY_REGION: usize = 210;
    pub const SET_INT_ARRAY_REGION: usize = 211;
    pub const SET_LONG_ARRAY_REGION: usize = 212;
    pub const SET_FLOAT_ARRAY_REGION: usize = 213;
    pub const SET_DOUBLE_ARRAY_REGION: usize = 214;
    pub const REGISTER_NATIVES: usize = 215;
    pub const UNREGISTER_NATIVES: usize = 216;
    pub const MONITOR_ENTER: usize = 217;
    pub const MONITOR_EXIT: usize = 218;
    pub const GET_JAVA_VM: usize = 219;
    pub const GET_STRING_REGION: usize = 220;
    pub const GET_STRING_UTF_REGION: usize = 221;
    pub const GET_PRIMITIVE_ARRAY_CRITICAL: usize = 222;
    pub const RELEASE_PRIMITIVE_ARRAY_CRITICAL: usize = 223;
    pub const GET_STRING_CRITICAL: usize = 224;
    pub const RELEASE_STRING_CRITICAL: usize = 225;
    pub const NEW_WEAK_GLOBAL_REF: usize = 226;
    pub const DELETE_WEAK_GLOBAL_REF: usize = 227;
    pub const EXCEPTION_CHECK: usize = 228;
    pub const NEW_DIRECT_BYTE_BUFFER: usize = 229;
    pub const GET_DIRECT_BUFFER_ADDRESS: usize = 230;
    pub const GET_DIRECT_BUFFER_CAPACITY: usize = 231;
    pub const GET_OBJECT_REF_TYPE: usize = 232;
    pub const GET_MODULE: usize = 233;
}

pub mod invoke_slot {
    pub const RESERVED0: usize = 0;
    pub const RESERVED1: usize = 1;
    pub const RESERVED2: usize = 2;
    pub const DESTROY_JAVA_VM: usize = 3;
    pub const ATTACH_CURRENT_THREAD: usize = 4;
    pub const DETACH_CURRENT_THREAD: usize = 5;
    pub const GET_ENV: usize = 6;
    pub const ATTACH_CURRENT_THREAD_AS_DAEMON: usize = 7;
}

pub const NATIVE_SLOT_NAMES: [&str; NATIVE_SLOT_COUNT] = [
    "reserved0",
    "reserved1",
    "reserved2",
    "reserved3",
    "GetVersion",
    "DefineClass",
    "FindClass",
    "FromReflectedMethod",
    "FromReflectedField",
    "ToReflectedMethod",
    "GetSuperclass",
    "IsAssignableFrom",
    "ToReflectedField",
    "Throw",
    "ThrowNew",
    "ExceptionOccurred",
    "ExceptionDescribe",
    "ExceptionClear",
    "FatalError",
    "PushLocalFrame",
    "PopLocalFrame",
    "NewGlobalRef",
    "DeleteGlobalRef",
    "DeleteLocalRef",
    "IsSameObject",
    "NewLocalRef",
    "EnsureLocalCapacity",
    "AllocObject",
    "NewObject",
    "NewObjectV",
    "NewObjectA",
    "GetObjectClass",
    "IsInstanceOf",
    "GetMethodID",
    "CallObjectMethod",
    "CallObjectMethodV",
    "CallObjectMethodA",
    "CallBooleanMethod",
    "CallBooleanMethodV",
    "CallBooleanMethodA",
    "CallByteMethod",
    "CallByteMethodV",
    "CallByteMethodA",
    "CallCharMethod",
    "CallCharMethodV",
    "CallCharMethodA",
    "CallShortMethod",
    "CallShortMethodV",
    "CallShortMethodA",
    "CallIntMethod",
    "CallIntMethodV",
    "CallIntMethodA",
    "CallLongMethod",
    "CallLongMethodV",
    "CallLongMethodA",
    "CallFloatMethod",
    "CallFloatMethodV",
    "CallFloatMethodA",
    "CallDoubleMethod",
    "CallDoubleMethodV",
    "CallDoubleMethodA",
    "CallVoidMethod",
    "CallVoidMethodV",
    "CallVoidMethodA",
    "CallNonvirtualObjectMethod",
    "CallNonvirtualObjectMethodV",
    "CallNonvirtualObjectMethodA",
    "CallNonvirtualBooleanMethod",
    "CallNonvirtualBooleanMethodV",
    "CallNonvirtualBooleanMethodA",
    "CallNonvirtualByteMethod",
    "CallNonvirtualByteMethodV",
    "CallNonvirtualByteMethodA",
    "CallNonvirtualCharMethod",
    "CallNonvirtualCharMethodV",
    "CallNonvirtualCharMethodA",
    "CallNonvirtualShortMethod",
    "CallNonvirtualShortMethodV",
    "CallNonvirtualShortMethodA",
    "CallNonvirtualIntMethod",
    "CallNonvirtualIntMethodV",
    "CallNonvirtualIntMethodA",
    "CallNonvirtualLongMethod",
    "CallNonvirtualLongMethodV",
    "CallNonvirtualLongMethodA",
    "CallNonvirtualFloatMethod",
    "CallNonvirtualFloatMethodV",
    "CallNonvirtualFloatMethodA",
    "CallNonvirtualDoubleMethod",
    "CallNonvirtualDoubleMethodV",
    "CallNonvirtualDoubleMethodA",
    "CallNonvirtualVoidMethod",
    "CallNonvirtualVoidMethodV",
    "CallNonvirtualVoidMethodA",
    "GetFieldID",
    "GetObjectField",
    "GetBooleanField",
    "GetByteField",
    "GetCharField",
    "GetShortField",
    "GetIntField",
    "GetLongField",
    "GetFloatField",
    "GetDoubleField",
    "SetObjectField",
    "SetBooleanField",
    "SetByteField",
    "SetCharField",
    "SetShortField",
    "SetIntField",
    "SetLongField",
    "SetFloatField",
    "SetDoubleField",
    "GetStaticMethodID",
    "CallStaticObjectMethod",
    "CallStaticObjectMethodV",
    "CallStaticObjectMethodA",
    "CallStaticBooleanMethod",
    "CallStaticBooleanMethodV",
    "CallStaticBooleanMethodA",
    "CallStaticByteMethod",
    "CallStaticByteMethodV",
    "CallStaticByteMethodA",
    "CallStaticCharMethod",
    "CallStaticCharMethodV",
    "CallStaticCharMethodA",
    "CallStaticShortMethod",
    "CallStaticShortMethodV",
    "CallStaticShortMethodA",
    "CallStaticIntMethod",
    "CallStaticIntMethodV",
    "CallStaticIntMethodA",
    "CallStaticLongMethod",
    "CallStaticLongMethodV",
    "CallStaticLongMethodA",
    "CallStaticFloatMethod",
    "CallStaticFloatMethodV",
    "CallStaticFloatMethodA",
    "CallStaticDoubleMethod",
    "CallStaticDoubleMethodV",
    "CallStaticDoubleMethodA",
    "CallStaticVoidMethod",
    "CallStaticVoidMethodV",
    "CallStaticVoidMethodA",
    "GetStaticFieldID",
    "GetStaticObjectField",
    "GetStaticBooleanField",
    "GetStaticByteField",
    "GetStaticCharField",
    "GetStaticShortField",
    "GetStaticIntField",
    "GetStaticLongField",
    "GetStaticFloatField",
    "GetStaticDoubleField",
    "SetStaticObjectField",
    "SetStaticBooleanField",
    "SetStaticByteField",
    "SetStaticCharField",
    "SetStaticShortField",
    "SetStaticIntField",
    "SetStaticLongField",
    "SetStaticFloatField",
    "SetStaticDoubleField",
    "NewString",
    "GetStringLength",
    "GetStringChars",
    "ReleaseStringChars",
    "NewStringUTF",
    "GetStringUTFLength",
    "GetStringUTFChars",
    "ReleaseStringUTFChars",
    "GetArrayLength",
    "NewObjectArray",
    "GetObjectArrayElement",
    "SetObjectArrayElement",
    "NewBooleanArray",
    "NewByteArray",
    "NewCharArray",
    "NewShortArray",
    "NewIntArray",
    "NewLongArray",
    "NewFloatArray",
    "NewDoubleArray",
    "GetBooleanArrayElements",
    "GetByteArrayElements",
    "GetCharArrayElements",
    "GetShortArrayElements",
    "GetIntArrayElements",
    "GetLongArrayElements",
    "GetFloatArrayElements",
    "GetDoubleArrayElements",
    "ReleaseBooleanArrayElements",
    "ReleaseByteArrayElements",
    "ReleaseCharArrayElements",
    "ReleaseShortArrayElements",
    "ReleaseIntArrayElements",
    "ReleaseLongArrayElements",
    "ReleaseFloatArrayElements",
    "ReleaseDoubleArrayElements",
    "GetBooleanArrayRegion",
    "GetByteArrayRegion",
    "GetCharArrayRegion",
    "GetShortArrayRegion",
    "GetIntArrayRegion",
    "GetLongArrayRegion",
    "GetFloatArrayRegion",
    "GetDoubleArrayRegion",
    "SetBooleanArrayRegion",
    "SetByteArrayRegion",
    "SetCharArrayRegion",
    "SetShortArrayRegion",
    "SetIntArrayRegion",
    "SetLongArrayRegion",
    "SetFloatArrayRegion",
    "SetDoubleArrayRegion",
    "RegisterNatives",
    "UnregisterNatives",
    "MonitorEnter",
    "MonitorExit",
    "GetJavaVM",
    "GetStringRegion",
    "GetStringUTFRegion",
    "GetPrimitiveArrayCritical",
    "ReleasePrimitiveArrayCritical",
    "GetStringCritical",
    "ReleaseStringCritical",
    "NewWeakGlobalRef",
    "DeleteWeakGlobalRef",
    "ExceptionCheck",
    "NewDirectByteBuffer",
    "GetDirectBufferAddress",
    "GetDirectBufferCapacity",
    "GetObjectRefType",
    "GetModule",
];

pub const INVOKE_SLOT_NAMES: [&str; INVOKE_SLOT_COUNT] = [
    "reserved0",
    "reserved1",
    "reserved2",
    "DestroyJavaVM",
    "AttachCurrentThread",
    "DetachCurrentThread",
    "GetEnv",
    "AttachCurrentThreadAsDaemon",
];

const REAL_SLOT_NAMES: &[&str] = &[
    "CallDoubleMethod",
    "CallDoubleMethodA",
    "CallDoubleMethodV",
    "CallFloatMethod",
    "CallFloatMethodA",
    "CallFloatMethodV",
    "CallNonvirtualDoubleMethod",
    "CallNonvirtualDoubleMethodA",
    "CallNonvirtualDoubleMethodV",
    "CallNonvirtualFloatMethod",
    "CallNonvirtualFloatMethodA",
    "CallNonvirtualFloatMethodV",
    "CallStaticDoubleMethod",
    "CallStaticDoubleMethodA",
    "CallStaticDoubleMethodV",
    "CallStaticFloatMethod",
    "CallStaticFloatMethodA",
    "CallStaticFloatMethodV",
    "GetDoubleField",
    "GetFloatField",
    "GetStaticDoubleField",
    "GetStaticFloatField",
];

#[repr(C)]
pub struct JniNativeInterface {
    slots: [usize; NATIVE_SLOT_COUNT],
}

impl JniNativeInterface {
    pub fn zeroed() -> JniNativeInterface {
        JniNativeInterface {
            slots: [0; NATIVE_SLOT_COUNT],
        }
    }

    pub fn slot(&self, index: usize) -> Option<usize> {
        self.slots.get(index).copied()
    }

    pub fn set_slot(&mut self, index: usize, function: usize) -> Result<(), String> {
        let slot = self
            .slots
            .get_mut(index)
            .ok_or_else(|| format!("JNI native slot {index} is out of bounds"))?;
        *slot = function;
        Ok(())
    }

    pub fn slots(&self) -> &[usize; NATIVE_SLOT_COUNT] {
        &self.slots
    }

    pub fn stubbed() -> Result<JniNativeInterface, String> {
        stubbed_native_interface()
    }
}

#[repr(C)]
pub struct JniInvokeInterface {
    slots: [usize; INVOKE_SLOT_COUNT],
}

impl JniInvokeInterface {
    pub fn zeroed() -> JniInvokeInterface {
        JniInvokeInterface {
            slots: [0; INVOKE_SLOT_COUNT],
        }
    }

    pub fn slot(&self, index: usize) -> Option<usize> {
        self.slots.get(index).copied()
    }

    pub fn set_slot(&mut self, index: usize, function: usize) -> Result<(), String> {
        let slot = self
            .slots
            .get_mut(index)
            .ok_or_else(|| format!("JNI invoke slot {index} is out of bounds"))?;
        *slot = function;
        Ok(())
    }

    pub fn slots(&self) -> &[usize; INVOKE_SLOT_COUNT] {
        &self.slots
    }
}

#[repr(C)]
pub struct JniEnv {
    pub functions: *const JniNativeInterface,
}

#[repr(C)]
pub struct JavaVm {
    pub functions: *const JniInvokeInterface,
}

#[repr(C)]
pub struct JniNativeMethod {
    pub name: *mut c_char,
    pub signature: *mut c_char,
    pub function: *mut std::ffi::c_void,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union JValue {
    pub z: u8,
    pub b: i8,
    pub c: u16,
    pub s: i16,
    pub i: i32,
    pub j: i64,
    pub f: f32,
    pub d: f64,
    pub l: *mut std::ffi::c_void,
}

impl JValue {
    pub fn zero() -> JValue {
        JValue { j: 0 }
    }
}

#[repr(C)]
pub struct JavaVmAttachArgs {
    pub version: i32,
    pub name: *mut c_char,
    pub group: *mut std::ffi::c_void,
}

#[cfg(target_pointer_width = "64")]
unsafe extern "C" fn stub_word() -> u64 {
    0
}

#[cfg(target_pointer_width = "64")]
unsafe extern "C" fn stub_real() -> f64 {
    0.0
}

unsafe extern "C" fn get_version_ffi(_env: *mut JniEnv) -> i32 {
    0x0001_0006
}

#[cfg(target_pointer_width = "64")]
fn stubbed_native_interface() -> Result<JniNativeInterface, String> {
    let mut table = JniNativeInterface::zeroed();
    for (index, name) in NATIVE_SLOT_NAMES.iter().enumerate() {
        table.slots[index] = if REAL_SLOT_NAMES.contains(name) {
            stub_real as *const () as usize
        } else {
            stub_word as *const () as usize
        };
    }
    table.slots[slot::GET_VERSION] = get_version_ffi as *const () as usize;
    Ok(table)
}

#[cfg(not(target_pointer_width = "64"))]
fn stubbed_native_interface() -> Result<JniNativeInterface, String> {
    Err("JNI stub tables currently require a 64-bit target".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_layout_and_slot_order_match_jni() {
        assert_eq!(
            std::mem::size_of::<JniNativeInterface>(),
            NATIVE_SLOT_COUNT * std::mem::size_of::<usize>()
        );
        assert_eq!(slot::GET_VERSION, 4);
        assert_eq!(slot::FIND_CLASS, 6);
        assert_eq!(slot::REGISTER_NATIVES, 215);
        assert_eq!(slot::GET_MODULE, 233);
        assert_eq!(NATIVE_SLOT_NAMES[slot::FIND_CLASS], "FindClass");
        assert_eq!(NATIVE_SLOT_NAMES[slot::REGISTER_NATIVES], "RegisterNatives");
        let mut table = JniNativeInterface::stubbed().unwrap();
        assert!(table.slot(slot::FIND_CLASS).is_some_and(|value| value != 0));
        // Call it: function addresses are not unique across codegen units.
        let get_version: unsafe extern "C" fn(*mut JniEnv) -> i32 =
            unsafe { std::mem::transmute(table.slot(slot::GET_VERSION).unwrap()) };
        assert_eq!(unsafe { get_version(std::ptr::null_mut()) }, 0x0001_0006);
        assert_eq!(table.slot(NATIVE_SLOT_COUNT), None);
        assert!(table.set_slot(NATIVE_SLOT_COUNT, 1).is_err());
    }

    #[test]
    fn invocation_and_handle_layouts_match_c() {
        assert_eq!(
            std::mem::size_of::<JniInvokeInterface>(),
            INVOKE_SLOT_COUNT * std::mem::size_of::<usize>()
        );
        assert_eq!(invoke_slot::GET_ENV, 6);
        assert_eq!(
            INVOKE_SLOT_NAMES[invoke_slot::ATTACH_CURRENT_THREAD],
            "AttachCurrentThread"
        );
        assert_eq!(std::mem::size_of::<JniEnv>(), std::mem::size_of::<usize>());
        assert_eq!(std::mem::size_of::<JavaVm>(), std::mem::size_of::<usize>());
        assert_eq!(
            std::mem::size_of::<JniNativeMethod>(),
            3 * std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<JavaVmAttachArgs>(),
            3 * std::mem::size_of::<usize>()
        );
        let table = JniInvokeInterface::zeroed();
        assert_eq!(table.slot(INVOKE_SLOT_COUNT), None);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn c_byte_offsets_match_the_reference_probe() {
        assert_eq!(std::mem::size_of::<JniNativeInterface>(), 1872);
        assert_eq!(slot::GET_VERSION * 8, 32);
        assert_eq!(slot::FIND_CLASS * 8, 48);
        assert_eq!(slot::REGISTER_NATIVES * 8, 1720);
        assert_eq!(slot::GET_MODULE * 8, 1864);
        assert_eq!(std::mem::size_of::<JniInvokeInterface>(), 64);
        assert_eq!(invoke_slot::ATTACH_CURRENT_THREAD * 8, 32);
        assert_eq!(invoke_slot::GET_ENV * 8, 48);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn version_stub_returns_jni_1_6() {
        assert_eq!(
            unsafe { get_version_ffi(std::ptr::null_mut()) },
            0x0001_0006
        );
        let table = JniNativeInterface::stubbed().unwrap();
        assert_ne!(
            table.slot(slot::CALL_DOUBLE_METHOD),
            table.slot(slot::FIND_CLASS)
        );
    }
}
