//! All GPU work, with Direct3D 11.
//!
//! There is one pass per frame. The swap chain has the render size, and the
//! desktop compositor stretches it to the monitor while it composes the desktop
//! anyway. That saves an upscale pass and most of the graphics memory.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::{Error, Interface};

use crate::loader::Scene;

/// Size of the `Driftwall` struct in the shader, in 32-bit values.
const UNIFORMS: usize = 20;
/// Only some frames are timed, so that measuring stays cheap.
const TIMED_EVERY: u64 = 15;

/// Not an sRGB format: wallpapers calculate in sRGB values.
const FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const ONE_SAMPLE: DXGI_SAMPLE_DESC = DXGI_SAMPLE_DESC {
    Count: 1,
    Quality: 0,
};

type Fallible<T> = Result<T, String>;

/// Where the picture goes.
#[derive(Clone, Copy)]
pub enum Output {
    /// Must outlive the `Gpu`.
    Window(HWND),
    /// Only for measuring and tests.
    Texture,
}

pub struct Inputs {
    pub mouse: [f32; 2],
    pub time: f32,
}

pub struct Gpu {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// `None` when drawing to a texture.
    swap_chain: Option<IDXGISwapChain1>,
    target: Option<ID3D11RenderTargetView>,
    uniforms: ID3D11Buffer,
    values: [f32; UNIFORMS],
    timer: Timer,
    frame: u64,
    /// Size of the monitor in pixels.
    monitor: [u32; 2],
    pub size: [u32; 2],
    pub adapter: String,
}

fn step(what: &'static str) -> impl Fn(Error) -> String {
    move |e| format!("{what}: {e}")
}

/// For `Create...` calls that hand their result back through a parameter.
fn created<T>(value: Option<T>, what: &str) -> Fallible<T> {
    value.ok_or_else(|| format!("{what}: no result"))
}

fn srgb(hex: u32) -> [f32; 4] {
    let c = |shift: u32| ((hex >> shift) & 0xFF) as f32 / 255.0;
    [c(16), c(8), c(0), 1.0]
}

fn render_size(size: [u32; 2], scale: f32) -> [u32; 2] {
    size.map(|v| ((v as f32 * scale).round() as u32).max(1))
}

/// The GPU that the monitor is connected to. On laptops with two GPUs any other
/// choice would copy every frame from one to the other.
fn adapter_of(monitor: HMONITOR) -> windows::core::Result<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if output.GetDesc()?.Monitor == monitor {
                    return Ok(adapter);
                }
                o += 1;
            }
            a += 1;
        }
        factory.EnumAdapters1(0)
    }
}

impl Gpu {
    pub fn new(
        output: Output,
        handle: HMONITOR,
        monitor: [u32; 2],
        scene: &Scene,
    ) -> Fallible<Self> {
        let adapter = adapter_of(handle).map_err(step("no GPU found"))?;
        let size = render_size(monitor, scene.settings.scale);
        unsafe {
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                // Everything happens on one thread, so no locks and no driver threads.
                D3D11_CREATE_DEVICE_SINGLETHREADED
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(step("cannot open the GPU with Direct3D 11"))?;
            let device: ID3D11Device = created(device, "GPU device")?;
            let context: ID3D11DeviceContext = created(context, "GPU context")?;

            let swap_chain = match output {
                Output::Window(window) => Some(
                    create_swap_chain(&adapter, &device, window, size)
                        .map_err(step("cannot create the desktop surface"))?,
                ),
                Output::Texture => None,
            };
            let (mut uniforms, mut vs) = (None, None);
            device
                .CreateBuffer(
                    &D3D11_BUFFER_DESC {
                        ByteWidth: (UNIFORMS * 4) as u32,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        ..Default::default()
                    },
                    None,
                    Some(&mut uniforms),
                )
                .map_err(step("cannot create the uniform buffer"))?;
            device
                .CreateVertexShader(&scene.vertex, None, Some(&mut vs))
                .map_err(step("cannot create the vertex shader"))?;
            let uniforms: ID3D11Buffer = created(uniforms, "uniform buffer")?;

            // None of this changes between frames, so it is set only once.
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(vs.as_ref(), None);
            context.PSSetConstantBuffers(0, Some(&[Some(uniforms.clone())]));

            let name = adapter.GetDesc1().map_or([0; 128], |d| d.Description);
            let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            let mut gpu = Self {
                timer: Timer::new(&device).map_err(step("cannot measure GPU time"))?,
                device,
                context,
                swap_chain,
                target: None,
                uniforms,
                values: [0.0; UNIFORMS],
                frame: 0,
                monitor,
                size,
                adapter: String::from_utf16_lossy(&name[..length]),
            };
            gpu.load(scene)?;
            Ok(gpu)
        }
    }

    /// Switches to another wallpaper. If its shader is refused, the old one stays.
    pub fn load(&mut self, scene: &Scene) -> Fallible<()> {
        let size = render_size(self.monitor, scene.settings.scale);
        unsafe {
            let mut ps = None;
            self.device
                .CreatePixelShader(&scene.pixel, None, Some(&mut ps))
                .map_err(step("the driver refused the wallpaper shader"))?;
            let ps: ID3D11PixelShader = created(ps, "wallpaper shader")?;

            if size != self.size || self.target.is_none() {
                // The old buffers must be unused before they can be replaced.
                self.context.OMSetRenderTargets(None, None);
                self.target = None;
                self.size = size;
                self.target = Some(self.create_target()?);
            }
            self.context.PSSetShader(&ps, None);
            self.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: size[0] as f32,
                Height: size[1] as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
        }
        self.values[0] = size[0] as f32;
        self.values[1] = size[1] as f32;
        self.values[8..].copy_from_slice(scene.settings.colors.map(srgb).as_flattened());
        Ok(())
    }

    fn create_target(&self) -> Fallible<ID3D11RenderTargetView> {
        let [width, height] = self.size;
        unsafe {
            let texture: ID3D11Texture2D = match &self.swap_chain {
                Some(chain) => {
                    chain
                        .ResizeBuffers(0, width, height, DXGI_FORMAT_UNKNOWN, Default::default())
                        .map_err(step("cannot resize the desktop surface"))?;
                    chain
                        .GetBuffer(0)
                        .map_err(step("cannot read the desktop surface"))?
                }
                None => {
                    let mut texture = None;
                    let desc = D3D11_TEXTURE2D_DESC {
                        Width: width,
                        Height: height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: FORMAT,
                        SampleDesc: ONE_SAMPLE,
                        Usage: D3D11_USAGE_DEFAULT,
                        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                        ..Default::default()
                    };
                    self.device
                        .CreateTexture2D(&desc, None, Some(&mut texture))
                        .map_err(step("cannot create a texture"))?;
                    created(texture, "texture")?
                }
            };
            let mut target = None;
            self.device
                .CreateRenderTargetView(&texture, None, Some(&mut target))
                .map_err(step("cannot draw to the surface"))?;
            created(target, "render target")
        }
    }

    /// Draws one frame. Returns the GPU time of an earlier frame when one is ready.
    pub fn render(&mut self, inputs: &Inputs) -> Fallible<Option<f32>> {
        let gpu_ms = self.timer.collect(&self.context);
        let timed = self.frame.is_multiple_of(TIMED_EVERY) && !self.timer.pending;
        self.frame += 1;
        self.draw(inputs, timed);
        if let Some(chain) = &self.swap_chain {
            unsafe { chain.Present(1, DXGI_PRESENT(0)) }
                .ok()
                .map_err(step("the GPU stopped working"))?;
        }
        Ok(gpu_ms)
    }

    fn draw(&mut self, inputs: &Inputs, timed: bool) {
        self.values[2..4].copy_from_slice(&inputs.mouse);
        self.values[4] = inputs.time;
        let context = &self.context;
        unsafe {
            context.UpdateSubresource(&self.uniforms, 0, None, self.values.as_ptr().cast(), 0, 0);
            // Presenting unbinds the target, so this one is set for every frame.
            context.OMSetRenderTargets(Some(std::slice::from_ref(&self.target)), None);
            if timed {
                self.timer.measure(context, || context.Draw(3, 0));
            } else {
                context.Draw(3, 0);
            }
        }
    }

    /// Median GPU time in milliseconds over a number of frames at different times.
    /// The first frames are left out, because the GPU has to raise its clock first.
    pub fn measure(&mut self, frames: u32) -> Fallible<f32> {
        let mut samples = Vec::new();
        for i in 0..frames {
            let time = i as f32 * 0.37;
            self.draw(
                &Inputs {
                    mouse: [0.5; 2],
                    time,
                },
                true,
            );
            unsafe { self.context.Flush() };
            let start = Instant::now();
            while self.timer.pending {
                if let Some(ms) = self.timer.collect(&self.context)
                    && i >= frames / 4
                {
                    samples.push(ms);
                }
                if self.hung() || start.elapsed() > Duration::from_secs(5) {
                    return Err("the GPU did not finish a frame".into());
                }
                std::thread::yield_now();
            }
        }
        samples.sort_by(f32::total_cmp);
        samples
            .get(samples.len() / 2)
            .copied()
            .ok_or_else(|| "the GPU reported no times".into())
    }

    /// Whether Windows had to stop the GPU because our own drawing took too long.
    pub fn hung(&self) -> bool {
        unsafe { self.device.GetDeviceRemovedReason() }
            .is_err_and(|e| e.code() == DXGI_ERROR_DEVICE_HUNG)
    }
}

fn create_swap_chain(
    adapter: &IDXGIAdapter1,
    device: &ID3D11Device,
    window: HWND,
    size: [u32; 2],
) -> windows::core::Result<IDXGISwapChain1> {
    unsafe {
        let dxgi: IDXGIDevice1 = device.cast()?;
        dxgi.SetMaximumFrameLatency(1)?;
        let factory: IDXGIFactory2 = adapter.GetParent()?;
        factory.CreateSwapChainForHwnd(
            device,
            window,
            &DXGI_SWAP_CHAIN_DESC1 {
                Width: size[0],
                Height: size[1],
                Format: FORMAT,
                SampleDesc: ONE_SAMPLE,
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_UNSPECIFIED,
                ..Default::default()
            },
            None,
            None,
        )
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // Direct3D destroys objects late. Without this the old swap chain could
        // still hold the window when a new one is created for it.
        unsafe {
            self.context.ClearState();
            self.context.Flush();
        }
    }
}

struct Timer {
    range: ID3D11Query,
    begin: ID3D11Query,
    end: ID3D11Query,
    pending: bool,
}

impl Timer {
    fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
        let query = |kind| {
            let mut query = None;
            let desc = D3D11_QUERY_DESC {
                Query: kind,
                MiscFlags: 0,
            };
            unsafe { device.CreateQuery(&desc, Some(&mut query)) }?;
            query.ok_or_else(Error::empty)
        };
        Ok(Self {
            range: query(D3D11_QUERY_TIMESTAMP_DISJOINT)?,
            begin: query(D3D11_QUERY_TIMESTAMP)?,
            end: query(D3D11_QUERY_TIMESTAMP)?,
            pending: false,
        })
    }

    fn measure(&mut self, context: &ID3D11DeviceContext, draw: impl FnOnce()) {
        unsafe {
            context.Begin(&self.range);
            context.End(&self.begin);
            draw();
            context.End(&self.end);
            context.End(&self.range);
        }
        self.pending = true;
    }

    fn collect(&mut self, context: &ID3D11DeviceContext) -> Option<f32> {
        fn read<T: Default>(context: &ID3D11DeviceContext, query: &ID3D11Query) -> T {
            let mut value = T::default();
            let flags = D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32;
            // "Not ready" is a success code and leaves the zeros in place.
            let _ = unsafe {
                context.GetData(
                    query,
                    Some((&raw mut value).cast()),
                    size_of::<T>() as u32,
                    flags,
                )
            };
            value
        }

        if !self.pending {
            return None;
        }
        let range: D3D11_QUERY_DATA_TIMESTAMP_DISJOINT = read(context, &self.range);
        let begin: u64 = read(context, &self.begin);
        let end: u64 = read(context, &self.end);
        // The three become ready one by one, on AMD the range even first.
        if range.Frequency == 0 || begin == 0 || end == 0 {
            return None;
        }
        self.pending = false;
        (!range.Disjoint.as_bool() && end > begin)
            .then(|| ((end - begin) as f64 / range.Frequency as f64 * 1000.0) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_keep_their_srgb_values() {
        assert_eq!(srgb(0xFF0033), [1.0, 0.0, 0.2, 1.0]);
    }

    #[test]
    fn render_size_is_never_empty() {
        assert_eq!(render_size([2560, 1440], 0.5), [1280, 720]);
        assert_eq!(render_size([2560, 1440], 1.0), [2560, 1440]);
        assert_eq!(render_size([1, 1], 0.25), [1, 1]);
    }

    /// The picture as rows of BGRA pixels.
    fn read_back(gpu: &Gpu) -> Vec<u8> {
        let [width, height] = gpu.size.map(|v| v as usize);
        unsafe {
            let source = gpu.target.as_ref().unwrap().GetResource().unwrap();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: gpu.size[0],
                Height: gpu.size[1],
                MipLevels: 1,
                ArraySize: 1,
                Format: FORMAT,
                SampleDesc: ONE_SAMPLE,
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..Default::default()
            };
            let mut copy = None;
            gpu.device
                .CreateTexture2D(&desc, None, Some(&mut copy))
                .unwrap();
            let copy = copy.unwrap();
            gpu.context.CopyResource(&copy, &source);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context
                .Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map))
                .unwrap();
            let all =
                std::slice::from_raw_parts(map.pData.cast::<u8>(), map.RowPitch as usize * height);
            all.chunks(map.RowPitch as usize)
                .flat_map(|row| row[..width * 4].to_vec())
                .collect()
        }
    }

    fn save_bmp(file: &std::path::Path, size: [u32; 2], pixels: &[u8]) {
        let mut bmp = b"BM".to_vec();
        for v in [54 + pixels.len() as u32, 0, 54, 40, size[0]] {
            bmp.extend(v.to_le_bytes());
        }
        // A negative height means top to bottom.
        bmp.extend((-(size[1] as i32)).to_le_bytes());
        bmp.extend([1, 0, 32, 0]);
        bmp.extend([0; 24]);
        bmp.extend(pixels);
        std::fs::write(file, bmp).unwrap();
    }

    /// Draws every wallpaper in three shapes to `target/preview`, to look at them:
    /// `cargo test previews -- --ignored`. Needs a GPU.
    #[test]
    #[ignore = "needs a GPU"]
    fn previews() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = root.join("target/preview");
        std::fs::create_dir_all(&output).unwrap();
        for entry in std::fs::read_dir(root.join("wallpapers")).unwrap() {
            let folder = entry.unwrap().path();
            if !folder.is_dir() {
                continue;
            }
            let name = folder.file_name().unwrap().to_string_lossy().into_owned();
            let source = crate::wallpaper::Source::read(&folder).unwrap();
            let scene = Scene {
                settings: crate::wallpaper::Settings::parse(&source.json).unwrap(),
                vertex: crate::shader::compile_vertex().unwrap(),
                pixel: crate::shader::compile_wallpaper(&source.wgsl).unwrap(),
            };
            for (shape, size) in [
                ("wide", [1920, 1080]),
                ("ultrawide", [2560, 1080]),
                ("portrait", [1080, 1920]),
            ] {
                let mut gpu = Gpu::new(Output::Texture, HMONITOR::default(), size, &scene).unwrap();
                let mut draw = |time| {
                    let mouse = [0.5; 2];
                    gpu.draw(&Inputs { mouse, time }, false);
                    read_back(&gpu)
                };
                let picture = draw(60.0);
                // Icon labels are white, so the picture must not be bright.
                let mean = picture
                    .chunks(4)
                    .map(|p| p[..3].iter().map(|&v| v as u64).sum::<u64>())
                    .sum::<u64>()
                    / (picture.len() as u64 / 4 * 3);
                assert!((5..150).contains(&mean), "{name}: brightness {mean}");
                // One frame later nothing may jump, also after hours.
                for time in [60.0, 14_000.0] {
                    let (a, b) = (draw(time), draw(time + 1.0 / 30.0));
                    let jumps = a.iter().zip(&b).filter(|(a, b)| a.abs_diff(**b) > 40);
                    let share = jumps.count() as f64 / a.len() as f64;
                    assert!(share < 0.002, "{name}: {share} of the picture jumps");
                }
                save_bmp(
                    &output.join(format!("{name}-{shape}.bmp")),
                    gpu.size,
                    &picture,
                );
            }
        }
    }
}
