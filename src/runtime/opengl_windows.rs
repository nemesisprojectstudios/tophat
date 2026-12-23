// SPDX-License-Identifier: Apache-2.0

//! Windows has no OpenGL ES of its own, so Roblox only draws with Vulkan there.

pub fn is_active() -> bool {
    false
}

pub fn activate() -> Result<(), String> {
    Err("Roblox needs Vulkan on Windows. Update your graphics card's driver".to_string())
}
