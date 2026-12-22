// SPDX-License-Identifier: Apache-2.0
// One rectangle of a text picture. After a change:
// glslangValidator -V --target-env vulkan1.0 -o text_vert.spv text.vert
#version 450

layout(location = 0) in ivec2 position;
layout(location = 1) in uvec2 size;
layout(location = 2) in vec4 color;
layout(push_constant) uniform Target {
  vec2 pixel;
  float gamma;
};
layout(location = 0) out vec4 shade;

void main() {
  vec2 corner = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1);
  gl_Position = vec4((vec2(position) + corner * vec2(size)) * pixel - 1.0, 0.0, 1.0);
  shade = vec4(pow(color.rgb, vec3(gamma)), color.a);
}
