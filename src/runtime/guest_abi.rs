// SPDX-License-Identifier: Apache-2.0

//! The calling convention of Android's x86-64 libraries.
//!
//! Every function Roblox calls, or that Tophat calls in Roblox, is
//! `extern "sysv64"`. On Linux that is the C convention; on Windows it is not.
//! Rust defines variadic functions only for the host's own convention, so
//! [`guest_variadic!`] builds the argument list by hand.

use std::ffi::c_void;

/// `va_list` of the System V ABI, as the guest passes it by pointer.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VaListTag {
    pub gp_offset: u32,
    pub fp_offset: u32,
    pub overflow_arg_area: *mut c_void,
    pub reg_save_area: *mut c_void,
}

pub type VaList = *mut VaListTag;

impl VaListTag {
    fn next(
        offset: &mut u32,
        end: u32,
        step: u32,
        area: *mut c_void,
        stack: &mut *mut c_void,
    ) -> *mut c_void {
        if *offset < end {
            let slot = area.wrapping_byte_add(*offset as usize);
            *offset += step;
            return slot;
        }
        let slot = *stack;
        *stack = slot.wrapping_byte_add(8);
        slot
    }

    /// Next integer or pointer argument. Narrow ones have undefined upper bits.
    ///
    /// # Safety
    /// The caller of the variadic function must have passed one.
    pub unsafe fn integer(&mut self) -> u64 {
        let area = self.reg_save_area;
        Self::next(
            &mut self.gp_offset,
            48,
            8,
            area,
            &mut self.overflow_arg_area,
        )
        .cast::<u64>()
        .read_unaligned()
    }

    /// Next `double`; `float` arguments are promoted to it.
    ///
    /// # Safety
    /// See [`VaListTag::integer`].
    pub unsafe fn double(&mut self) -> f64 {
        let area = self.reg_save_area;
        Self::next(
            &mut self.fp_offset,
            176,
            16,
            area,
            &mut self.overflow_arg_area,
        )
        .cast::<f64>()
        .read_unaligned()
    }

    /// Next `long double`, which is a 128-bit number on Android.
    ///
    /// # Safety
    /// See [`VaListTag::integer`].
    #[cfg(windows)]
    pub unsafe fn quad(&mut self) -> u128 {
        if self.fp_offset >= 176 {
            let aligned = (self.overflow_arg_area as usize + 15) & !15;
            self.overflow_arg_area = self.overflow_arg_area.with_addr(aligned + 16);
            return (aligned as *const u128).read();
        }
        let slot = self
            .reg_save_area
            .wrapping_byte_add(self.fp_offset as usize);
        self.fp_offset += 16;
        slot.cast::<u128>().read_unaligned()
    }
}

/// Defines a variadic guest function that hands its fixed arguments and a
/// [`VaList`] to `$target`. `$offset` is 8 bytes for each fixed argument and
/// `$list` the register of the argument after them.
#[macro_export]
macro_rules! guest_variadic {
    ($(#[$meta:meta])* $visibility:vis fn $name:ident($($fixed:ty),*) $(-> $result:ty)?, $offset:literal, $list:literal, $target:path) => {
        $(#[$meta])*
        #[unsafe(naked)]
        $visibility unsafe extern "sysv64" fn $name($(_: $fixed),*) $(-> $result)? {
            std::arch::naked_asm!(
                "push rbp",
                "mov rbp, rsp",
                "sub rsp, 208",
                "mov [rsp], rdi",
                "mov [rsp + 8], rsi",
                "mov [rsp + 16], rdx",
                "mov [rsp + 24], rcx",
                "mov [rsp + 32], r8",
                "mov [rsp + 40], r9",
                "test al, al",
                "je 2f",
                "movaps [rsp + 48], xmm0",
                "movaps [rsp + 64], xmm1",
                "movaps [rsp + 80], xmm2",
                "movaps [rsp + 96], xmm3",
                "movaps [rsp + 112], xmm4",
                "movaps [rsp + 128], xmm5",
                "movaps [rsp + 144], xmm6",
                "movaps [rsp + 160], xmm7",
                "2:",
                concat!("mov dword ptr [rsp + 176], ", $offset),
                "mov dword ptr [rsp + 180], 48",
                "lea rax, [rbp + 16]",
                "mov [rsp + 184], rax",
                "mov [rsp + 192], rsp",
                concat!("lea ", $list, ", [rsp + 176]"),
                "call {target}",
                "leave",
                "ret",
                target = sym $target,
            )
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "sysv64" fn sum(first: i64, arguments: VaList) -> f64 {
        let mut arguments = *arguments;
        let mut total = first as f64;
        for _ in 0..8 {
            total = total * 2.0 + arguments.integer() as f64;
        }
        for _ in 0..10 {
            total += arguments.double();
        }
        total
    }
    guest_variadic!(fn variadic_sum(i64) -> f64, "8", "rsi", sum);

    #[test]
    fn variadic_arguments_arrive_from_registers_and_the_stack() {
        type Sum = unsafe extern "sysv64" fn(i64, ...) -> f64;
        let call: Sum = unsafe { std::mem::transmute(variadic_sum as *const ()) };
        let total = unsafe {
            call(
                1, 1_i64, 0_i64, 1_i64, 0_i64, 1_i64, 0_i64, 1_i64, 1_i64, 0.5, 0.5, 0.5, 0.5, 0.5,
                0.5, 0.5, 0.5, 0.25, 0.25,
            )
        };
        assert_eq!(total, f64::from(0b1_1010_1011) + 4.5);
    }
}
