//! All GPU work, with Direct3D 11.
//!
//! There is one pass per frame. The swap chain has the render size, and the
//! desktop compositor stretches it to the monitor while it composes the desktop
//! anyway. That saves an upscale pass and most of the graphics memory.

use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::{Error, Interface};

use crate::shader::{self, ShaderStage};

/// Size of the `Driftwall` struct in the shader, in 32-bit values.
const UNIFORMS: usize = 20;
/// Only some frames are timed, so that measuring stays cheap.
const TIMED_EVERY: u64 = 15;

type Fallible<T> = Result<T, String>;

pub struct Setup {
    /// Must outlive the `Gpu`.
    pub window: HWND,
    pub monitor: HMONITOR,
    /// Size of the monitor in pixels.
    pub size: [u32; 2],
    pub scale: f32,
    pub colors: [u32; 3],
    pub gpu_time: bool,
}

pub struct Inputs {
    pub mouse: [f32; 2],
    pub time: f32,
}

pub struct Gpu {
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    uniforms: ID3D11Buffer,
    values: [f32; UNIFORMS],
    timer: Option<Timer>,
    frame: u64,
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
    pub fn new(setup: &Setup) -> Fallible<Self> {
        let adapter = adapter_of(setup.monitor).map_err(step("no GPU found"))?;
        let size = render_size(setup.size, setup.scale);

        let vertex = shader::compile(
            include_str!("shaders/fullscreen.wgsl"),
            ShaderStage::Vertex,
            "vs_main",
        )?;
        let pixel = shader::compile(
            include_str!("shaders/slow_tide.wgsl"),
            ShaderStage::Fragment,
            "fs_main",
        )?;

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

            let dxgi: IDXGIDevice1 = device.cast().map_err(step("no DXGI device"))?;
            dxgi.SetMaximumFrameLatency(1)
                .map_err(step("cannot limit the frame queue"))?;
            let factory: IDXGIFactory2 = adapter.GetParent().map_err(step("no DXGI factory"))?;
            let swap_chain = factory
                .CreateSwapChainForHwnd(
                    &device,
                    setup.window,
                    &DXGI_SWAP_CHAIN_DESC1 {
                        Width: size[0],
                        Height: size[1],
                        // Not an sRGB format: wallpapers calculate in sRGB values.
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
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
                .map_err(step("cannot create the desktop surface"))?;

            let back: ID3D11Texture2D = swap_chain
                .GetBuffer(0)
                .map_err(step("cannot read the desktop surface"))?;
            let (mut target, mut uniforms, mut vs, mut ps) = (None, None, None, None);
            device
                .CreateRenderTargetView(&back, None, Some(&mut target))
                .map_err(step("cannot draw to the desktop surface"))?;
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
                .CreateVertexShader(&vertex, None, Some(&mut vs))
                .map_err(step("cannot create the vertex shader"))?;
            device
                .CreatePixelShader(&pixel, None, Some(&mut ps))
                .map_err(step("cannot create the wallpaper shader"))?;
            let uniforms: ID3D11Buffer = created(uniforms, "uniform buffer")?;

            // None of this changes between frames, so it is set only once.
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(vs.as_ref(), None);
            context.PSSetShader(ps.as_ref(), None);
            context.PSSetConstantBuffers(0, Some(&[Some(uniforms.clone())]));
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: size[0] as f32,
                Height: size[1] as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));

            let mut values = [0.0; UNIFORMS];
            values[0] = size[0] as f32;
            values[1] = size[1] as f32;
            values[8..].copy_from_slice(setup.colors.map(srgb).as_flattened());

            let timer = if setup.gpu_time {
                Some(Timer::new(&device).map_err(step("cannot measure GPU time"))?)
            } else {
                None
            };
            let name = adapter
                .GetDesc1()
                .map(|d| d.Description)
                .unwrap_or([0; 128]);
            let length = name.iter().position(|&c| c == 0).unwrap_or(name.len());

            Ok(Self {
                context,
                swap_chain,
                target,
                uniforms,
                values,
                timer,
                frame: 0,
                adapter: String::from_utf16_lossy(&name[..length]),
            })
        }
    }

    /// Draws one frame. Returns the GPU time of an earlier frame when one is ready.
    pub fn render(&mut self, inputs: &Inputs) -> Fallible<Option<f32>> {
        self.values[2..4].copy_from_slice(&inputs.mouse);
        self.values[4] = inputs.time;
        let context = &self.context;

        let gpu_ms = self.timer.as_mut().and_then(|t| t.collect(context));
        let timer = self
            .timer
            .as_mut()
            .filter(|t| self.frame.is_multiple_of(TIMED_EVERY) && !t.pending);
        self.frame += 1;

        unsafe {
            context.UpdateSubresource(&self.uniforms, 0, None, self.values.as_ptr().cast(), 0, 0);
            // Presenting unbinds the target, so this one is set for every frame.
            context.OMSetRenderTargets(Some(std::slice::from_ref(&self.target)), None);
            match timer {
                Some(t) => t.measure(context, || context.Draw(3, 0)),
                None => context.Draw(3, 0),
            }
            self.swap_chain
                .Present(1, DXGI_PRESENT(0))
                .ok()
                .map_err(step("the GPU stopped working"))?;
        }
        Ok(gpu_ms)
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
        if range.Frequency == 0 {
            return None;
        }
        self.pending = false;
        let begin: u64 = read(context, &self.begin);
        let end: u64 = read(context, &self.end);
        (!range.Disjoint.as_bool() && begin != 0 && end > begin)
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
}
