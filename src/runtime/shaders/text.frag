// SPDX-License-Identifier: Apache-2.0
// After a change:
// glslangValidator -V --target-env vulkan1.0 -o text_frag.spv text.frag
#version 450

layout(location = 0) in vec4 shade;
layout(location = 0) out vec4 color;

void main() {
  color = shade;
}
