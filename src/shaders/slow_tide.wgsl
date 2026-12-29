struct Driftwall {
    resolution: vec2f, // render size in pixels
    mouse: vec2f,      // 0..1, origin top left
    time: f32,         // seconds, already multiplied by speed
    pad0: f32,
    pad1: vec2f,
    color1: vec4f,     // sRGB values, 0..1
    color2: vec4f,
    color3: vec4f,
}

@group(0) @binding(0) var<uniform> dw: Driftwall;

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let uv = pos.xy / dw.resolution;
    let aspect = dw.resolution.x / dw.resolution.y;
    let x = uv.x * aspect;

    var color = mix(dw.color1.rgb, dw.color2.rgb, uv.y * 0.6);

    for (var i = 0; i < 4; i++) {
        let n = f32(i);
        let wave = 0.45 + n * 0.13
            + 0.05 * sin(x * (1.6 + n * 0.5) + dw.time * (0.20 + n * 0.04) + n * 1.7);
        let body = smoothstep(wave, wave + 0.25, uv.y);
        color = mix(color, dw.color3.rgb, body * 0.16);
    }

    return vec4f(color, 1.0);
}
