// Driftwall's own passes: the fullscreen triangle and the upscale blit.

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4f(p * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var bilinear: sampler;
@group(0) @binding(2) var<uniform> texel: vec4f; // xy = 1 / surface size

@fragment
fn fs_upscale(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    return textureSampleLevel(source, bilinear, pos.xy * texel.xy, 0.0);
}
