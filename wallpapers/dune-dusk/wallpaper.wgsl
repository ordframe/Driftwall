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

// Sine of time with the phase wrapped first, so large times stay smooth.
fn cycle(freq: f32) -> f32 {
    return TAU * fract(dw.time * freq);
}

// Height of the dune crest: broad waves with one sharp fold.
fn crest(x: f32, seed: f32) -> f32 {
    let fold = abs(sin(x * 1.45 + seed * 2.2 + 0.35 * sin(x * 1.1 + seed)));
    return 0.125 * (1.0 - fold) + 0.026 * sin(x * 2.3 + seed * 4.1) + 0.006 * sin(x * 6.7 + seed);
}

@fragment
fn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {
    let px = 1.0 / max(min(dw.resolution.x, dw.resolution.y), 1.0);
    let p = pos.xy * px;               // the short screen side is 1.0
    let size = dw.resolution * px;
    let y = p.y / size.y;

    let dusk = dw.color1.rgb;
    let ember = dw.color2.rgb;
    let gold = dw.color3.rgb;

    // Sky: dark at the top, where most icons are, glowing at the horizon
    let glow = smoothstep(0.05, 0.62, y);
    var color = mix(dusk, ember, glow * glow * 0.92);

    // Low sun behind haze, breathing very slowly
    let sun = vec2f(size.x * 0.70, size.y * 0.50);
    let d = length(p - sun);
    let breath = 0.94 + 0.06 * sin(cycle(0.021));
    color = mix(color, gold, 0.50 * exp(-d * 4.2) * breath);
    color = mix(color, gold, 0.62 * smoothstep(0.077, 0.071, d));

    // Thin cloud bands drift across the sun
    let drift = sin(p.x * 1.7 + cycle(0.0061)) + 0.6 * sin(p.x * 3.9 - cycle(0.0043) + 1.3);
    let band = sin(y * 46.0 + drift * 1.4) * 0.5 + 0.5;
    let sky_part = smoothstep(0.24, 0.40, y) * (1.0 - smoothstep(0.50, 0.60, y));
    color = mix(color, mix(dusk, ember, 0.62), band * band * sky_part * 0.34);

    // Four dunes from far to near
    for (var i = 0; i < 4; i++) {
        let n = f32(i);
        let x = p.x * (1.25 - 0.2 * n) + n * 3.1;
        let top = size.y * (0.60 + 0.105 * n) - crest(x, n) * (0.55 + 0.35 * n);
        let depth = p.y - top;

        // The side that faces the sun is lit, the other one lies in shadow
        // The edge between them bends down from the crest.
        let bent = x + max(depth, 0.0) * (0.55 + 0.25 * sin(x * 1.7 + n));
        let slope = (crest(bent + 0.012, n) - crest(bent - 0.012, n)) * 41.0;
        let side = clamp((sun.x - p.x) * 2.2, -1.0, 1.0);
        let lit = smoothstep(-0.16, 0.16, 0.05 - slope * side);
        let shade = mix(0.24, 0.80 - 0.10 * n, lit);
        var sand = mix(dusk * 0.80, ember, shade);
        sand = mix(sand, gold, 0.30 * lit * exp(-max(depth, 0.0) * 13.0));

        // Wind ripples and sand that blows over the crest
        let ripple = sin(depth * (150.0 - 26.0 * n) + sin(x * 7.0) * 1.6 + cycle(0.017));
        sand *= 1.0 + 0.030 * ripple * exp(-max(depth, 0.0) * 5.0);
        let gust = 0.5 + 0.5 * sin(x * 3.1 - cycle(0.043) + n * 1.9);
        let veil = exp(-max(-depth, 0.0) * 42.0) * gust * gust * 0.26;
        color = mix(color, mix(ember, gold, 0.55), veil);

        // Far dunes fade into the haze
        sand = mix(sand, mix(ember, gold, 0.22), 0.40 - 0.13 * n);
        color = mix(color, sand, smoothstep(-px, px, depth));
    }

    // The foreground gets darker, so labels stay readable
    color *= 1.0 - 0.34 * smoothstep(0.80, 1.0, y);

    // Fixed grain below one 8-bit step hides banding
    let grain = fract(sin(dot(floor(pos.xy), vec2f(12.9898, 78.233))) * 43758.547) - 0.5;
    return vec4f(color + grain / 255.0, 1.0);
}
