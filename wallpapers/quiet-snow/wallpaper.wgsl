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

// Integer hash: stays stable however long the wallpaper runs.
fn hash3(p: vec3i) -> vec3f {
    var v = bitcast<vec3u>(p) * 1664525u + vec3u(1013904223u);
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v = v ^ (v >> vec3u(16u));
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    return vec3f(v >> vec3u(8u)) / 16777216.0;
}

// Sine of time with the phase wrapped first, so large times stay smooth.
fn slow_wave(freq: f32, phase: f32) -> f32 {
    return sin(TAU * fract(dw.time * freq + phase));
}

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let px = 1.0 / max(min(dw.resolution.x, dw.resolution.y), 1.0);
    let p = pos.xy * px;               // the short screen side is 1.0
    let height = dw.resolution.y * px;
    let y = p.y / height;

    let night = dw.color1.rgb;
    let haze = dw.color2.rgb;
    let snow = dw.color3.rgb;

    // Sky, brightest just above the hills
    var color = mix(night, haze, 0.10 + 0.72 * smoothstep(0.0, 0.72, y));

    // Three hills from far to near, the first two with fir trees
    for (var i = 0; i < 3; i++) {
        let n = f32(i);
        let ground = height * (0.68 + 0.105 * n)
            + 0.034 * sin(p.x * (2.1 - 0.35 * n) + n * 2.4 + 0.6)
            + 0.012 * sin(p.x * (4.7 + n) + n * 4.1);
        let up = ground - p.y;

        let spacing = 0.052 + 0.040 * n;
        let gx = p.x / spacing + n * 11.7;
        let col = floor(gx);
        let h = hash3(vec3i(i32(col), i, 91));
        let grove = 0.55 + 0.45 * sin(col * 0.55 + n * 2.0);
        let has_tree = step(h.y, grove) * step(n, 1.5);
        let tall = (0.032 + 0.058 * fract(h.x * 7.0 + h.z)) * (1.0 + 0.75 * n);
        let k = clamp(up / tall, 0.0, 1.0);
        let half_width = tall * 0.2 * (1.0 - k) * (1.0 - 0.38 * fract(k * 5.0));
        let dx = abs(gx - col - 0.5 - (h.z - 0.5) * 0.30) * spacing;
        let tree = has_tree
            * (1.0 - smoothstep(-px, px, dx - half_width))
            * (1.0 - smoothstep(tall - 2.0 * px, tall, up));
        color = mix(color, mix(night, haze, 0.50 - 0.28 * n), tree);

        let crest = exp(-max(-up, 0.0) * 9.0);
        let hill = mix(night, haze, 0.80 - 0.20 * n) + snow * (0.03 + (0.13 + 0.04 * n) * crest);
        color = mix(color, hill, smoothstep(-px, px, -up));
    }

    // Falling snow: one cell lookup per layer, far to near
    let wind = 0.05 * slow_wave(0.0207, 0.0);
    var cover = 0.0;
    for (var i = 0; i < 6; i++) {
        let z = f32(i) / 5.0;
        let cell = mix(0.085, 0.23, z);

        let gx = (p.x - wind * (0.4 + 0.6 * z)) / cell + z * 36.5;
        let col = floor(gx);
        let hc = hash3(vec3i(i32(col), i, 17));

        // Columns fall at their own pace and wrap seamlessly after 64 rows
        let rate = mix(0.022, 0.062, z) * (0.85 + 0.3 * hc.x) / cell;
        let gy = p.y / cell - 64.0 * fract(dw.time * rate / 64.0 + hc.y);
        let row = floor(gy);
        let h = hash3(vec3i(i32(col), i32(row) & 63, i + 40));

        let sway = 0.008 * slow_wave(0.14, h.x * 5.0 + h.y);
        let local = (vec2f(gx - col, gy - row) - 0.5 - (h.xy - 0.5) * vec2f(0.66, 0.88)) * cell;
        let d = length(local - vec2f(sway, 0.0));

        // Flakes smaller than a pixel get wider and fainter instead of flickering
        let r = mix(0.0014, 0.0034, z * z) * (0.85 + 0.3 * hc.z);
        let wide = max(r, 1.1 * px);
        let fade = (r * r) / (wide * wide);
        let flake = 1.0 - smoothstep(wide * 0.35, wide * 1.45, d);
        cover = max(cover, flake * fade * (0.42 + 0.33 * z) * step(h.z, 0.7));
    }
    color = mix(color, snow, cover);

    // Fixed grain below one 8-bit step hides banding in the dark sky
    let grain = hash3(vec3i(i32(pos.x), i32(pos.y), 5)).x - 0.5;
    return vec4f(color + grain / 255.0, 1.0);
}
