// SPDX-License-Identifier: Apache-2.0

//! Buying Robux. Google Play sells them on Android; here Roblox's own page
//! does, in the browser. Ported from Nightcap's roblox_store_purchase.cc.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::jni_ffi::JValue;
use super::jni_roblox::string_argument;
use super::jnivm::Vm;
use crate::logger::{info, warn};

pub const PAGE: &str = "https://www.roblox.com/upgrades/robux?showHeader=true";
/// Opens a web address with the user's browser.
const BROWSER: &str = if cfg!(windows) {
    "explorer"
} else {
    "xdg-open"
};
const REPEAT: Duration = Duration::from_secs(2);

#[derive(Debug, PartialEq)]
pub struct Purchase {
    pub player: i64,
    pub product: String,
}

static WAITING: AtomicBool = AtomicBool::new(false);
static PURCHASES: Mutex<Vec<Purchase>> = Mutex::new(Vec::new());
static OPENED: Mutex<Option<Instant>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The purchase a Java call asks Google Play for.
pub fn requested(vm: &Vm, name: &str, signature: &str, args: *const JValue) -> Option<Purchase> {
    let is_purchase = name.starts_with("promptNativePurchase")
        && signature.starts_with("(JLjava/lang/String;")
        && signature.ends_with(")V");
    if !is_purchase || args.is_null() {
        return None;
    }
    Some(Purchase {
        player: unsafe { (*args).j },
        product: string_argument(vm, unsafe { args.add(1) }).unwrap_or_default(),
    })
}

pub fn push(purchase: Purchase) {
    lock(&PURCHASES).push(purchase);
    WAITING.store(true, Ordering::Release);
}

/// The purchases since the last call, with the page to buy them on opened.
pub fn take() -> Vec<Purchase> {
    if !WAITING.swap(false, Ordering::AcqRel) {
        return Vec::new();
    }
    let mut opened = lock(&OPENED);
    if opened.is_none_or(|opened| opened.elapsed() >= REPEAT) {
        *opened = Some(Instant::now());
        match std::process::Command::new(BROWSER).arg(PAGE).spawn() {
            Ok(mut browser) => {
                info("Robux are sold in the browser; opened Roblox's page for them");
                std::thread::spawn(move || browser.wait());
            }
            Err(error) => warn(&format!("Cannot open the browser to buy Robux: {error}")),
        }
    }
    std::mem::take(&mut lock(&PURCHASES))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn purchases_are_told_from_other_calls() {
        let mut vm = Vm::new();
        let mut args = [JValue::zero(); 2];
        args[0].j = 7;
        args[1].l = vm.new_string_utf(b"robux80").get() as *mut std::ffi::c_void;
        let ask = |name, signature| requested(&vm, name, signature, args.as_ptr());
        let expected = Some(Purchase {
            player: 7,
            product: "robux80".to_string(),
        });
        assert_eq!(
            ask("promptNativePurchase", "(JLjava/lang/String;)V"),
            expected
        );
        let long = "(JLjava/lang/String;Ljava/lang/String;)V";
        assert_eq!(ask("promptNativePurchaseWithPayload", long), expected);
        assert_eq!(ask("promptNativePurchase", "(J)V"), None);
        assert_eq!(ask("showKeyboard", "(JLjava/lang/String;)V"), None);
    }
}
