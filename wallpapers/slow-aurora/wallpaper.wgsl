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

const TAU = 6.2831853;

// Phase of a slow cycle, wrapped so that large times stay smooth.
fn cycle(freq: f32) -> f32 {
    return TAU * fract(dw.time * freq);
}

fn hash2(p: vec2i) -> vec2f {
    var v = bitcast<vec2u>(p) * 1664525u + vec2u(1013904223u);
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> vec2u(16u));
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    return vec2f(v >> vec2u(8u)) / 16777216.0;
}

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let px = 1.0 / max(min(dw.resolution.x, dw.resolution.y), 1.0);
    let p = pos.xy * px;               // the short screen side is 1.0
    let height = dw.resolution.y * px;
    let y = p.y / height;

    let night = dw.color1.rgb;
    let green = dw.color2.rgb;
    let violet = dw.color3.rgb;

    var color = mix(night, night * 1.5 + green * 0.10, smoothstep(0.2, 0.85, y));

    // Still stars, at most one per cell
    let cell = floor(p / 0.055);
    let h = hash2(vec2i(cell));
    let star = length(p - (cell + 0.06 + 0.88 * h) * 0.055);
    let bright = max(fract(h.x * 57.0 + h.y * 13.0) - 0.35, 0.0) * 1.5;
    color += vec3f(0.62, 0.68, 0.80) * bright * bright * bright
        * (1.0 - smoothstep(0.4 * px, 0.0016 + px, star)) * (1.0 - smoothstep(0.55, 0.8, y));

    // Three curtains of light, far to near
    for (var i = 0; i < 3; i++) {
        let n = f32(i);
        let x = p.x * (1.15 - 0.2 * n) + n * 2.3;
        let sway = sin(x * 1.9 + cycle(0.0110 - 0.0023 * n) + n)
            + 0.55 * sin(x * 3.7 - cycle(0.0170 + 0.0031 * n) + n * 2.6)
            + 0.22 * sin(x * 7.9 + cycle(0.0230) + n * 4.4);
        let foot = height * (0.44 + 0.095 * n) + 0.068 * sway;
        let up = (foot - p.y) / height;

        // Soft vertical rays that lean with the curtain
        let r = x * 21.0 + sway * 5.0;
        let rays = 0.72 + 0.17 * sin(r + cycle(0.031)) + 0.11 * sin(r * 2.3 - cycle(0.047));
        let reach = 5.2 + 1.5 * sin(x * 2.6 - cycle(0.0131) + n * 1.8);
        let body = smoothstep(-0.018, 0.045, up) * exp(-max(up, 0.0) * reach);
        let part = 0.60 + 0.40 * sin(x * 1.3 + cycle(0.0083) + n * 2.2);

        let tint = mix(green, violet, smoothstep(0.03, 0.34, up));
        color += tint * body * rays * part * (0.50 - 0.09 * n);
    }

    // Two dark ridges at the bottom
    for (var i = 0; i < 2; i++) {
        let n = f32(i);
        let ridge = height * (0.83 + 0.075 * n)
            - 0.034 * abs(sin(p.x * (2.1 - 0.6 * n) + n * 1.9 + 0.7))
            - 0.014 * sin(p.x * 5.3 + n * 3.0) - 0.004 * sin(p.x * 17.0 + n);
        let land = night * (0.95 - 0.45 * n) + green * (0.050 - 0.030 * n);
        color = mix(color, land, smoothstep(-px, px, p.y - ridge));
    }

    // Fixed grain below one 8-bit step hides banding
    let grain = hash2(vec2i(pos.xy) + 4096).x - 0.5;
    return vec4f(color + grain / 255.0, 1.0);
}
