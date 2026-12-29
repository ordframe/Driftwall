//! Turns a WGSL shader into Direct3D 11 bytecode: WGSL -> naga -> HLSL -> FXC.
//!
//! naga checks the shader before Windows or the driver sees it and keeps array
//! accesses inside their bounds. `rules` adds what naga does not check: that the
//! shader ends soon. Wallpapers are compiled in a helper process, see `loader`.

use std::error::Error;

use naga::back::hlsl;
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{Module, ShaderStage};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::core::PCSTR;

use crate::rules;
use crate::wallpaper::{Problem, WGSL_FILE};

/// The vertex shader that belongs to every wallpaper.
pub fn compile_vertex() -> Result<Vec<u8>, String> {
    let source = include_str!("shaders/fullscreen.wgsl");
    let module = naga::front::wgsl::parse_str(source).map_err(|e| e.message().to_string())?;
    let info = validator().validate(&module).map_err(|e| e.to_string())?;
    let (hlsl, name) = to_hlsl(&module, &info, ShaderStage::Vertex, "vs_main")?;
    to_bytecode(&hlsl, &name, c"vs_5_0")
}

/// Checks a wallpaper shader against the format and compiles it.
pub fn compile_wallpaper(source: &str) -> Result<Vec<u8>, Vec<Problem>> {
    let (module, info) = check(source)?;
    to_hlsl(&module, &info, ShaderStage::Fragment, "fs_main")
        .and_then(|(hlsl, name)| to_bytecode(&hlsl, &name, c"ps_5_0"))
        .map_err(|e| {
            vec![Problem::new(
                WGSL_FILE,
                0,
                format!("the shader cannot be compiled for Direct3D: {e}"),
                "Simplify the part that the message describes. Avoid divisions by zero and very large constants.",
            )]
        })
}

fn validator() -> Validator {
    Validator::new(ValidationFlags::all(), Capabilities::empty())
}

fn check(source: &str) -> Result<(Module, ModuleInfo), Vec<Problem>> {
    let module = naga::front::wgsl::parse_str(source).map_err(|e| {
        // The label often says more than the message.
        let label = e.labels().next().map(|(_, text)| text.to_string());
        let mut message = e.message().to_string();
        if let Some(label) = label.filter(|l| !l.is_empty() && !message.contains(l.as_str())) {
            message += &format!(" ({label})");
        }
        vec![problem(source, e.location(source), message)]
    })?;
    // Before the validator, because these messages explain more.
    let broken = rules::check(&module, source);
    if !broken.is_empty() {
        return Err(broken);
    }
    let info = validator().validate(&module).map_err(|e| {
        let mut message = e.as_inner().to_string();
        let mut cause = e.as_inner().source();
        while let Some(c) = cause {
            message += &format!(": {c}");
            cause = c.source();
        }
        vec![problem(source, e.location(source), message)]
    })?;
    Ok((module, info))
}

fn problem(source: &str, at: Option<naga::SourceLocation>, message: String) -> Problem {
    let (line, column) = at.map_or((0, 0), |a| (a.line_number, a.line_position));
    let text = source
        .lines()
        .nth(line.saturating_sub(1) as usize)
        .unwrap_or("");
    let fix = hint(text, &message);
    Problem {
        column,
        ..Problem::new(WGSL_FILE, line, message, fix)
    }
}

/// The usual mistakes of people and AIs that think in GLSL or HLSL.
fn hint(line: &str, message: &str) -> &'static str {
    let line = line.split("//").next().unwrap_or("").trim_start();
    let calls = |name: &str| {
        line.match_indices(name).any(|(at, _)| {
            let before = line[..at].chars().next_back();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.')
                && line[at + name.len()..].starts_with('(')
        })
    };
    let glsl = [
        "float ",
        "int ",
        "vec2 ",
        "vec3 ",
        "vec4 ",
        "void ",
        "uniform ",
        "precision ",
        "#",
        "in ",
        "out ",
        "float2 ",
        "float3 ",
        "float4 ",
    ];
    if line.contains('?') {
        "WGSL has no ?: operator. Use select(value_if_false, value_if_true, condition)."
    } else if glsl.iter().any(|g| line.starts_with(g)) || line.contains("gl_") {
        "This is GLSL or HLSL. In WGSL write let x = 1.0; or var x: f32 = 1.0; and fn name(a: f32) -> f32."
    } else if calls("mod") || calls("fmod") {
        "WGSL has no mod(). Use a - b * floor(a / b)."
    } else if calls("atan") && line.contains(',') {
        "Use atan2(y, x) for two arguments."
    } else if calls("lerp") {
        "Use mix(a, b, t) instead of lerp."
    } else if calls("frac") {
        "Use fract(x) instead of frac."
    } else if calls("texture") || message.contains("texture") {
        "Textures are not available. Calculate the pattern instead."
    } else if [
        "conver",
        "wrong type",
        "expected to be",
        "InvalidBinaryOperand",
    ]
    .iter()
    .any(|m| message.contains(m))
    {
        "The types do not match. WGSL never converts by itself: use f32(x), i32(x) or u32(x), and the same vector size on both sides. The cause can be in an earlier line that calculates this value."
    } else if message.contains("no definition in scope") {
        "Declare this name before using it, or correct its spelling."
    } else {
        "Correct this line to valid WGSL."
    }
}

/// Returns the HLSL text and the name of the entry point in it.
fn to_hlsl(
    module: &Module,
    info: &ModuleInfo,
    stage: ShaderStage,
    entry_point: &str,
) -> Result<(String, String), String> {
    let mut options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_0,
        fake_missing_bindings: false,
        restrict_indexing: true,
        // `rules` has already played every loop through. naga's own limit of
        // 2^64 rounds would only keep the compiler from optimizing them.
        force_loop_bounding: false,
        ..Default::default()
    };
    // The only input a wallpaper may use: the `Driftwall` struct.
    options.binding_map.insert(
        naga::ResourceBinding {
            group: 0,
            binding: 0,
        },
        hlsl::BindTarget::default(),
    );
    let pipeline = hlsl::PipelineOptions {
        entry_point: Some((stage, entry_point.into())),
        ..Default::default()
    };

    let mut text = String::new();
    let written = hlsl::Writer::new(&mut text, &options, &pipeline)
        .write(module, info, None)
        .map_err(|e| e.to_string())?;
    let name = written
        .entry_point_names
        .into_iter()
        .next()
        .ok_or("there is no entry point")?
        .map_err(|e| e.to_string())?;
    Ok((text, name))
}

fn to_bytecode(hlsl: &str, entry_point: &str, target: &std::ffi::CStr) -> Result<Vec<u8>, String> {
    let name = format!("{entry_point}\0");
    let (mut code, mut errors) = (None, None);
    let result = unsafe {
        D3DCompile(
            hlsl.as_ptr().cast(),
            hlsl.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(name.as_ptr()),
            PCSTR(target.as_ptr().cast()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    match (result, code) {
        (Ok(()), Some(code)) => Ok(bytes(&code)),
        (result, _) => Err(errors
            .map(|e| {
                String::from_utf8_lossy(&bytes(&e))
                    .trim_end_matches(['\0', '\n'])
                    .to_string()
            })
            .or_else(|| result.err().map(|e| e.to_string()))
            .unwrap_or_default()),
    }
}

fn bytes(blob: &ID3DBlob) -> Vec<u8> {
    // SAFETY: the blob owns this many bytes for as long as it is borrowed.
    unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast(), blob.GetBufferSize()).to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../wallpapers/slow-tide/wallpaper.wgsl");

    /// The example with other code in `fs_main` and extra code in front of it.
    fn shader(extra: &str, body: &str) -> String {
        let head = &EXAMPLE[..EXAMPLE.find("@fragment").unwrap()];
        format!(
            "{head}{extra}\n@fragment\nfn fs_main(@builtin(position) pos: vec4f) -> @location(0) vec4f {{\n{body}\nreturn vec4f(x);\n}}\n"
        )
    }

    fn error(source: &str) -> Problem {
        let found = check(source).expect_err("this must be refused");
        assert!(found.iter().all(|p| !p.fix.is_empty()), "{found:?}");
        found[0].clone()
    }

    fn message(body: &str) -> String {
        error(&shader("", &format!("var x = 0.0;\n{body}"))).message
    }

    fn accept(extra: &str, body: &str) {
        let source = shader(extra, &format!("var x = 0.0;\n{body}"));
        if let Err(e) = compile_wallpaper(&source) {
            panic!("{}", e[0]);
        }
    }

    #[test]
    fn built_in_shaders_compile() {
        compile_vertex().unwrap();
        compile_wallpaper(EXAMPLE).unwrap();
    }

    #[test]
    fn every_wallpaper_in_the_repository_compiles() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/wallpapers");
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                let source = crate::wallpaper::Source::read(&path).unwrap();
                crate::wallpaper::Settings::parse(&source.json).unwrap();
                if let Err(e) = compile_wallpaper(&source.wgsl) {
                    panic!("{}: {}", path.display(), e[0]);
                }
                // Normal wallpapers must never come near the limit.
                let (module, _) = check(&source.wgsl).unwrap();
                let work = rules::work(&module, &source.wgsl);
                println!("{}: {work} operations", path.display());
                assert!(work > 0 && work < rules::MAX_WORK / 10);
            }
        }
    }

    #[test]
    fn array_access_stays_inside_the_bounds() {
        let source = shader(
            "",
            "var a = array<f32, 4>(1.0, 2.0, 3.0, 4.0); let x = a[u32(pos.x)];",
        );
        let (module, info) = check(&source).unwrap();
        let (hlsl, _) = to_hlsl(&module, &info, ShaderStage::Fragment, "fs_main").unwrap();
        assert!(hlsl.contains("min(uint("), "{hlsl}");
    }

    #[test]
    fn loops_with_a_fixed_limit_are_accepted() {
        accept("", "for (var i = 0; i < 32; i++) { x += 0.1; }");
        accept("", "for (var i = 8u; i > 0u; i -= 2u) { x += 0.1; }");
        accept("", "for (var i = 0.0; i <= 4.0; i += 1.0) { x += i; }");
        accept("const N = 5;", "for (var i = 0; i < N; i++) { x += 0.1; }");
        accept(
            "const N: i32 = 4 * 8;",
            "for (var i = 1; i < N; i++) { if x > 9.0 { break; } x += 1.0; }",
        );
        accept(
            "",
            "for (var i = 0; i < 16; i++) { x += 0.1; } for (var i = 0; i < 16; i++) { x += 0.1; }",
        );
        // Only one side of a branch runs.
        accept(
            "",
            "if pos.x > 9.0 { for (var i = 0; i < 30; i++) { x += 0.1; } } else { for (var i = 0; i < 30; i++) { x += 0.2; } }",
        );
    }

    #[test]
    fn loops_without_a_fixed_limit_are_refused() {
        for body in [
            "loop { x += dw.time; if x > 9.0 { break; } }",
            "while x < 9.0 { x += dw.time; }",
            "for (var i = 0; i < i32(pos.x); i++) { x += 0.1; }",
            "for (var i = i32(pos.x); i < 9; i++) { x += 0.1; }",
            "for (var i = 0; i < 9; i += i32(pos.x)) { x += 0.1; }",
            "for (var i = 0; i < 9; i++) { i = 0; }",
            "for (var i = 0; i < 9; i++) { let p = &i; *p = 0; }",
            "for (var i = 0; i < 9; ) { x += 0.1; }",
            "for (var i = 0; ; i++) { x += 0.1; }",
            "loop { x += 0.1; continuing { break if x > 9.0; } }",
        ] {
            assert!(message(body).contains("no fixed limit"), "{body}");
        }
        let hidden = shader(
            "fn reset(p: ptr<function, i32>) { *p = 0; }",
            "var x = 0.0; for (var i = 0; i < 9; i++) { reset(&i); }",
        );
        assert!(error(&hidden).message.contains("no fixed limit"));
    }

    #[test]
    fn loops_that_never_end_or_run_too_long_are_refused() {
        assert!(message("for (var i = 0; i < 33; i++) { x += 0.1; }").contains("more than 32"));
        assert!(message("for (var i = 0; i < 9; i--) { x += 0.1; }").contains("more than 32"));
        assert!(message("for (var i = 0; i != 9; i += 2) { x += 0.1; }").contains("more than 32"));
        assert!(
            message("for (var i = 0.0; i < 9.0; i += 0.0) { x += 0.1; }").contains("more than 32")
        );
        let twice = "for (var i = 0; i < 17; i++) { x += 0.1; }";
        assert!(message(&format!("{twice}\n{twice}")).contains("34 loop iterations"));
    }

    #[test]
    fn nested_loops_are_refused_even_through_functions() {
        let inner = "for (var j = 0; j < 2; j++) { x += 0.1; }";
        assert!(message(&format!("for (var i = 0; i < 2; i++) {{ {inner} }}")).contains("nested"));
        let source = shader(
            "fn f() -> f32 { var x = 0.0; for (var j = 0; j < 2; j++) { x += 0.1; } return x; }",
            "var x = 0.0;\nfor (var i = 0; i < 2; i++) { x += f(); }",
        );
        assert!(error(&source).message.contains("called inside a loop"));
    }

    #[test]
    fn calls_count_towards_the_loop_limit() {
        let f =
            "fn f() -> f32 { var x = 0.0; for (var j = 0; j < 20; j++) { x += 0.1; } return x; }";
        let source = shader(f, "let x = f() + f();");
        assert!(error(&source).message.contains("40 loop iterations"));
    }

    #[test]
    fn a_small_file_cannot_hide_endless_work() {
        let mut extra = "fn f0(a: f32) -> f32 { return sin(a); }\n".to_string();
        for i in 1..30 {
            let call = format!("f{}(a)", i - 1);
            extra += &format!(
                "fn f{i}(a: f32) -> f32 {{ return {call} + {call} + {call} + {call}; }}\n"
            );
        }
        let source = shader(&extra, "let x = f29(pos.x);");
        assert!(error(&source).message.contains("too complex"));
        let large = shader(
            "var<private> a: array<f32, 9000000>;",
            "let x = a[u32(pos.x)];",
        );
        assert!(error(&large).message.contains("larger than"));
    }

    #[test]
    fn the_interface_must_stay_unchanged() {
        let changed = |from: &str, to: &str| {
            assert!(EXAMPLE.contains(from), "{from}");
            error(&EXAMPLE.replace(from, to)).message
        };
        assert!(changed("mouse: vec2f,", "cursor: vec2f,").contains("struct"));
        assert!(changed("pad0: f32,", "pad0: u32,").contains("struct"));
        assert!(changed("fs_main", "main").contains("entry point"));
        assert!(changed("@location(0) vec4f", "@location(1) vec4f").contains("signature"));
        assert!(changed("@binding(0)", "@binding(1)").contains("binding"));
        let extra = shader(
            "@group(0) @binding(1) var t: texture_2d<f32>;",
            "let x = textureLoad(t, vec2i(0), 0).r;",
        );
        assert!(error(&extra).message.contains("may be used as input"));
        assert!(
            error(&shader("override o: f32 = 1.0;", "let x = o;"))
                .message
                .contains("override")
        );
        assert!(error("").message.contains("missing"));
    }

    #[test]
    fn errors_name_line_and_fix() {
        let line = |text: &str| {
            let source = shader("", text);
            let at = source.lines().position(|l| l == text).unwrap() as u32 + 1;
            let e = error(&source);
            assert_eq!(e.line, at, "{e}");
            e
        };
        assert!(
            line("let x = pos.x > 1.0 ? 1.0 : 0.0;")
                .fix
                .contains("select")
        );
        assert!(line("float x = 1.0;").fix.contains("GLSL"));
        assert!(line("let x = mod(pos.x, 2.0);").fix.contains("floor"));
        assert!(line("let x = missing;").fix.contains("Declare"));
        assert!(line("let x: f32 = vec2i(1).x;").fix.contains("converts"));
    }

    #[test]
    fn garbage_never_panics() {
        for source in [
            "\0",
            "fn",
            "}}}}",
            "@fragment fn fs_main() {}",
            "ä€😀",
            &"(".repeat(60_000),
        ] {
            assert!(check(source).is_err());
        }
    }
}
