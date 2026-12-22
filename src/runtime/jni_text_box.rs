// SPDX-License-Identifier: Apache-2.0

//! Roblox's requests to open, change and close its on-screen keyboard.
//!
//! They arrive on engine threads and wait here for the main thread. Texts can
//! be passwords, so nothing in this file is ever logged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use super::jni_ffi::JValue;
use super::jni_roblox::{receiver_class, string_argument, ENGINE_CALLBACK_CLASS};
use super::jnivm::{Array, FieldValue, JObjectHandle, Vm};
use super::text_editor::TextBox;

const INFO_CLASS: &str = "com/roblox/engine/jni/model/NativeTextBoxInfo";
const SHOW_SIGNATURE: &str = "(JZ[BLcom/roblox/engine/jni/model/NativeTextBoxInfo;)V";
// Newer Roblox versions append arguments to this constructor.
const INFO_SIGNATURE: &str = "(FFFFFZIIIIIIZZ";

#[derive(Debug, PartialEq)]
pub enum TextCommand {
    Show(TextBox),
    Replace(String),
    Hide,
}

static WAITING: AtomicBool = AtomicBool::new(false);
static COMMANDS: Mutex<Vec<TextCommand>> = Mutex::new(Vec::new());

pub fn push(command: TextCommand) {
    let mut commands = COMMANDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    commands.push(command);
    WAITING.store(true, Ordering::Release);
}

pub fn take() -> Vec<TextCommand> {
    if !WAITING.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut commands = COMMANDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    WAITING.store(false, Ordering::Release);
    std::mem::take(&mut commands)
}

/// Stores what `new NativeTextBoxInfo(...)` was given.
pub fn constructed(vm: &mut Vm, object: JObjectHandle, signature: &str, args: *const JValue) {
    if args.is_null() || !signature.starts_with(INFO_SIGNATURE) {
        return;
    }
    if receiver_class(vm, object.get()).as_deref() != Some(INFO_CLASS) {
        return;
    }
    let float = |index| FieldValue::Float(unsafe { (*args.add(index)).f });
    let boolean = |index| FieldValue::Boolean(unsafe { (*args.add(index)).z } != 0);
    let int = |index| FieldValue::Int(unsafe { (*args.add(index)).i });
    for (name, value) in [
        ("x", float(0)),
        ("y", float(1)),
        ("width", float(2)),
        ("height", float(3)),
        ("multiline", boolean(5)),
        ("textInputType", int(10)),
        ("manualFocusRelease", boolean(12)),
    ] {
        let _ = vm.set_instance_field_named(object.get(), INFO_CLASS, name, value);
    }
}

fn shown(vm: &Vm, args: *const JValue) -> Option<TextCommand> {
    if args.is_null() {
        return None;
    }
    let (handle, text, info) =
        unsafe { ((*args).j, (*args.add(2)).l as u64, (*args.add(3)).l as u64) };
    let Array::Byte(text) = vm.array(text)? else {
        return None;
    };
    let text = String::from_utf8(text.iter().map(|byte| *byte as u8).collect()).ok()?;
    let float = |name| match vm.instance_field_named(info, name) {
        Some(FieldValue::Float(value)) => value,
        _ => 0.0,
    };
    let boolean = |name| {
        matches!(
            vm.instance_field_named(info, name),
            Some(FieldValue::Boolean(true))
        )
    };
    let input_type = match vm.instance_field_named(info, "textInputType") {
        Some(FieldValue::Int(value)) => value,
        _ => 0,
    };
    (handle > 0).then(|| {
        TextCommand::Show(TextBox {
            handle,
            text,
            multiline: boolean("multiline"),
            manual_focus_release: boolean("manualFocusRelease"),
            input_type,
            area: [float("x"), float("y"), float("width"), float("height")],
        })
    })
}

/// The request behind a Java method call, if it is one.
pub fn command(
    vm: &Vm,
    name: &str,
    signature: &str,
    receiver: u64,
    args: *const JValue,
) -> Option<TextCommand> {
    // One request has a static, an activity and an obfuscated callback name.
    if matches!(name, "q" | "d" | "g")
        && receiver_class(vm, receiver).as_deref() != Some(ENGINE_CALLBACK_CLASS)
    {
        return None;
    }
    match (name, signature) {
        ("showKeyboard" | "gameActivity_showKeyboard" | "q", SHOW_SIGNATURE) => shown(vm, args),
        ("hideKeyboard" | "gameActivity_hideKeyboard" | "d", "()V") => Some(TextCommand::Hide),
        (
            "onLuaTextBoxChangedCallback" | "gameActivity_onLuaTextBoxChanged" | "g",
            "(Ljava/lang/String;)V",
        ) => string_argument(vm, args).map(TextCommand::Replace),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_show_request_carries_the_text_and_box_properties() {
        let mut vm = Vm::new();
        let class = vm.class_handle(INFO_CLASS);
        let info = vm.allocate_object(class).unwrap();
        let mut fields = [JValue::zero(); 15];
        fields[0].f = 10.0;
        fields[2].f = 200.0;
        fields[5].z = 1;
        fields[10].i = 5;
        fields[12].z = 1;
        constructed(&mut vm, info, "(FFFFFZIIIIIIZZZ)V", fields.as_ptr());

        let text = vm.new_array(Array::Byte("né".bytes().map(|byte| byte as i8).collect()));
        let mut args = [JValue::zero(); 4];
        args[0].j = 77;
        args[2].l = text.get() as *mut _;
        args[3].l = info.get() as *mut _;
        let shown = command(&vm, "showKeyboard", SHOW_SIGNATURE, 0, args.as_ptr());
        assert_eq!(
            shown,
            Some(TextCommand::Show(TextBox {
                handle: 77,
                text: "né".to_string(),
                multiline: true,
                manual_focus_release: true,
                input_type: 5,
                area: [10.0, 0.0, 200.0, 0.0],
            }))
        );
    }

    #[test]
    fn short_names_only_count_on_the_engine_callback() {
        let mut vm = Vm::new();
        let engine = vm.singleton_object(ENGINE_CALLBACK_CLASS).unwrap().get();
        let other = vm.singleton_object("java/lang/Object").unwrap().get();
        let hide = |receiver| command(&vm, "d", "()V", receiver, std::ptr::null());
        assert_eq!(hide(engine), Some(TextCommand::Hide));
        assert_eq!(hide(other), None);
    }
}
