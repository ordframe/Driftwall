//! Turns a WGSL shader into Direct3D 11 bytecode: WGSL -> naga -> HLSL -> FXC.
//!
//! naga checks the shader before Windows or the driver sees it, and it keeps
//! array accesses inside their bounds. It does NOT stop a shader that runs too
//! long: its loop limit is about 2^64 rounds and only keeps the compiler from
//! treating endless loops as undefined behavior. The loop rules of the wallpaper
//! format need their own check before wallpapers from files are loaded.

use naga::back::hlsl;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::core::PCSTR;

pub use naga::ShaderStage;

pub fn compile(source: &str, stage: ShaderStage, entry_point: &str) -> Result<Vec<u8>, String> {
    let (hlsl, entry_point) = to_hlsl(source, stage, entry_point)?;
    let target = match stage {
        ShaderStage::Vertex => c"vs_5_0",
        _ => c"ps_5_0",
    };
    to_bytecode(&hlsl, &entry_point, target)
}

/// Returns the HLSL text and the name of the entry point in it.
fn to_hlsl(
    source: &str,
    stage: ShaderStage,
    entry_point: &str,
) -> Result<(String, String), String> {
    let module = naga::front::wgsl::parse_str(source).map_err(|e| e.emit_to_string(source))?;
    let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .map_err(|e| e.emit_to_string(source))?;

    let mut options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_0,
        fake_missing_bindings: false,
        restrict_indexing: true,
        force_loop_bounding: true,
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
        .write(&module, &info, None)
        .map_err(|e| format!("cannot translate the shader: {e}"))?;
    let name = written
        .entry_point_names
        .into_iter()
        .next()
        .ok_or_else(|| format!("the shader has no entry point {entry_point}"))?
        .map_err(|e| format!("cannot translate {entry_point}: {e}"))?;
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
        (result, _) => {
            let detail = errors
                .map(|e| String::from_utf8_lossy(&bytes(&e)).into_owned())
                .or_else(|| result.err().map(|e| e.to_string()));
            Err(format!(
                "cannot compile the shader: {}",
                detail.unwrap_or_default()
            ))
        }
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

    const HEADER: &str = "@group(0) @binding(0) var<uniform> t: vec4f;\n";

    fn fragment(body: &str) -> String {
        format!(
            "{HEADER}@fragment fn fs_main(@builtin(position) p: vec4f) -> @location(0) vec4f {{ {body} }}"
        )
    }

    #[test]
    fn every_wallpaper_in_the_repository_compiles() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/wallpapers");
        for entry in std::fs::read_dir(folder).unwrap() {
            let file = entry.unwrap().path().join("wallpaper.wgsl");
            if let Ok(source) = std::fs::read_to_string(&file) {
                compile(&source, ShaderStage::Fragment, "fs_main")
                    .unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            }
        }
    }

    #[test]
    fn array_access_stays_inside_the_bounds() {
        let source =
            fragment("var a = array<f32, 4>(1.0, 2.0, 3.0, 4.0); return vec4f(a[u32(p.x)]);");
        let (hlsl, _) = to_hlsl(&source, ShaderStage::Fragment, "fs_main").unwrap();
        assert!(hlsl.contains("min(uint("), "{hlsl}");
    }

    #[test]
    fn errors_name_the_line() {
        let source = fragment("\n\nreturn vec4f(missing);");
        let error = compile(&source, ShaderStage::Fragment, "fs_main").unwrap_err();
        assert!(
            error.contains("missing") && error.contains(":4:"),
            "{error}"
        );
    }

    #[test]
    fn other_bindings_are_refused() {
        let source = "@group(0) @binding(1) var<uniform> other: vec4f;
            @fragment fn fs_main() -> @location(0) vec4f { return other; }";
        assert!(compile(source, ShaderStage::Fragment, "fs_main").is_err());
    }
}
