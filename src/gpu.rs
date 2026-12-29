//! All GPU work: one wallpaper pass and, below full render scale, one upscale pass.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::task::{Context, Poll, Waker};

use wgpu::rwh::{RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle};

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// Size of the `Driftwall` struct in the shader.
const UNIFORM_SIZE: u64 = 80;
/// Reading GPU timestamps back costs a little, so only some frames are measured.
const TIMED_EVERY: u64 = 15;

type Fallible<T> = Result<T, String>;

pub struct Inputs {
    pub mouse: [f32; 2],
    pub time: f32,
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    render_size: [u32; 2],
    colors: [[f32; 4]; 3],
    uniforms: wgpu::Buffer,
    bind: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
    upscale: Option<Upscale>,
    timer: Option<Timer>,
    lost: Arc<AtomicBool>,
    frame: u64,
    pub adapter: String,
}

struct Upscale {
    target: wgpu::TextureView,
    bind: wgpu::BindGroup,
    pipeline: wgpu::RenderPipeline,
}

struct Timer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: wgpu::Buffer,
    state: Arc<AtomicU8>,
    period: f32,
}

const IDLE: u8 = 0;
const PENDING: u8 = 1;
const READY: u8 = 2;
const FAILED: u8 = 3;

/// wgpu's native futures finish without an executor, so polling in place is enough.
fn wait<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
            return value;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn srgb(hex: u32) -> [f32; 4] {
    let c = |shift: u32| ((hex >> shift) & 0xFF) as f32 / 255.0;
    [c(16), c(8), c(0), 1.0]
}

impl Gpu {
    /// `hwnd` must outlive the returned value.
    pub fn new(
        hwnd: isize,
        size: [u32; 2],
        scale: f32,
        colors: [u32; 3],
        gpu_time: bool,
    ) -> Fallible<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        desc.flags = wgpu::InstanceFlags::empty();
        // Part of Windows, so there is no compiler DLL to ship.
        desc.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::Fxc;
        let instance = wgpu::Instance::new(desc);

        let handle = Win32WindowHandle::new(hwnd.try_into().map_err(|_| "no window")?);
        // SAFETY: the caller keeps the window alive until this Gpu is dropped.
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new())),
                raw_window_handle: RawWindowHandle::Win32(handle),
            })
        }
        .map_err(|e| format!("cannot create the surface: {e}"))?;

        // Low power picks the integrated GPU on laptops with two.
        let adapter = wait(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| format!("no DirectX 12 GPU found: {e}"))?;

        let timing = if gpu_time {
            adapter.features() & wgpu::Features::TIMESTAMP_QUERY
        } else {
            wgpu::Features::empty()
        };
        let limits = wgpu::Limits {
            // wgpu reserves 32 bytes for each of these up front, 32 MB by default.
            max_non_sampler_bindings: 256,
            ..wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits())
        };
        let (device, queue) = wait(adapter.request_device(&wgpu::DeviceDescriptor {
            required_features: timing,
            required_limits: limits,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .map_err(|e| format!("cannot open the GPU: {e}"))?;

        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Relaxed));

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: FORMAT,
            color_space: Default::default(),
            width: size[0],
            height: size[1],
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 1,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
        };
        surface.configure(&device, &config);

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let common = shader(&device, include_str!("shaders/present.wgsl"));
        let wallpaper = shader(&device, include_str!("shaders/slow_tide.wgsl"));
        let pipeline = pipeline(&device, &common, &wallpaper, "fs_main");
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[entry(0, uniforms.as_entire_binding())],
        });

        let render_size = size.map(|v| ((v as f32 * scale).round() as u32).max(1));
        let upscale = (render_size != size)
            .then(|| Upscale::new(&device, &queue, &common, size, render_size));
        let timer = (!timing.is_empty()).then(|| Timer::new(&device, &queue));
        let info = adapter.get_info();

        Ok(Self {
            device,
            queue,
            surface,
            config,
            render_size,
            colors: colors.map(srgb),
            uniforms,
            bind,
            pipeline,
            upscale,
            timer,
            lost,
            frame: 0,
            adapter: info.name,
        })
    }

    /// Draws one frame. Returns the GPU time of an earlier frame when one is ready.
    pub fn render(&mut self, inputs: &Inputs) -> Fallible<Option<f32>> {
        if self.lost.load(Ordering::Relaxed) {
            return Err("the GPU device was lost".into());
        }
        let gpu_ms = match &self.timer {
            Some(t) => t.collect(&self.device),
            None => None,
        };

        use wgpu::CurrentSurfaceTexture as Next;
        let output = match self.surface.get_current_texture() {
            Next::Success(t) => t,
            Next::Suboptimal(_) | Next::Outdated => {
                self.surface.configure(&self.device, &self.config);
                return Ok(gpu_ms);
            }
            Next::Timeout | Next::Occluded => return Ok(gpu_ms),
            Next::Lost => return Err("the desktop surface was lost".into()),
            Next::Validation => return Err("the desktop surface is invalid".into()),
        };
        let screen = output.texture.create_view(&Default::default());

        self.queue
            .write_buffer(&self.uniforms, 0, &self.uniform_bytes(inputs));

        let timer = self
            .timer
            .as_ref()
            .filter(|t| self.frame.is_multiple_of(TIMED_EVERY) && t.is_idle());
        self.frame += 1;

        let mut encoder = self.device.create_command_encoder(&Default::default());
        let single = self.upscale.is_none();
        let target = self.upscale.as_ref().map_or(&screen, |u| &u.target);
        draw(
            &mut encoder,
            target,
            &self.pipeline,
            &self.bind,
            timer.map(|t| t.writes(true, single)),
        );
        if let Some(u) = &self.upscale {
            let writes = timer.map(|t| t.writes(false, true));
            draw(&mut encoder, &screen, &u.pipeline, &u.bind, writes);
        }
        if let Some(t) = timer {
            t.resolve(&mut encoder);
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
        if let Some(t) = timer {
            t.request();
        }
        Ok(gpu_ms)
    }

    fn uniform_bytes(&self, inputs: &Inputs) -> [u8; UNIFORM_SIZE as usize] {
        let mut values = [0f32; UNIFORM_SIZE as usize / 4];
        values[0] = self.render_size[0] as f32;
        values[1] = self.render_size[1] as f32;
        values[2..4].copy_from_slice(&inputs.mouse);
        values[4] = inputs.time;
        values[8..].copy_from_slice(self.colors.as_flattened());
        let mut bytes = [0; UNIFORM_SIZE as usize];
        for (chunk, v) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            *chunk = v.to_le_bytes();
        }
        bytes
    }
}

fn shader(device: &wgpu::Device, source: &'static str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl(source.into()),
    })
}

fn entry(binding: u32, resource: wgpu::BindingResource) -> wgpu::BindGroupEntry {
    wgpu::BindGroupEntry { binding, resource }
}

fn pipeline(
    device: &wgpu::Device,
    vertex: &wgpu::ShaderModule,
    fragment: &wgpu::ShaderModule,
    entry_point: &str,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: None,
        layout: None,
        vertex: wgpu::VertexState {
            module: vertex,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: fragment,
            entry_point: Some(entry_point),
            compilation_options: Default::default(),
            targets: &[Some(FORMAT.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn draw(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    pipeline: &wgpu::RenderPipeline,
    bind: &wgpu::BindGroup,
    timestamp_writes: Option<wgpu::RenderPassTimestampWrites>,
) {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                // Every pixel is overwritten; clearing is cheaper than loading old content.
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        timestamp_writes,
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind, &[]);
    pass.draw(0..3, 0..1);
}

impl Upscale {
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        common: &wgpu::ShaderModule,
        size: [u32; 2],
        render_size: [u32; 2],
    ) -> Self {
        let target = device
            .create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width: render_size[0],
                    height: render_size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                texture_binding_view_dimension: None,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let texel = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&(1.0 / size[0] as f32).to_le_bytes());
        bytes[4..8].copy_from_slice(&(1.0 / size[1] as f32).to_le_bytes());
        queue.write_buffer(&texel, 0, &bytes);

        let pipeline = pipeline(device, common, common, "fs_upscale");
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                entry(0, wgpu::BindingResource::TextureView(&target)),
                entry(1, wgpu::BindingResource::Sampler(&sampler)),
                entry(2, texel.as_entire_binding()),
            ],
        });
        Self {
            target,
            bind,
            pipeline,
        }
    }
}

impl Timer {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 16,
                usage,
                mapped_at_creation: false,
            })
        };
        Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: None,
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            read: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            state: Arc::new(AtomicU8::new(IDLE)),
            period: queue.get_timestamp_period(),
        }
    }

    fn is_idle(&self) -> bool {
        self.state.load(Ordering::Acquire) == IDLE
    }

    fn writes(&self, begin: bool, end: bool) -> wgpu::RenderPassTimestampWrites<'_> {
        wgpu::RenderPassTimestampWrites {
            query_set: &self.queries,
            beginning_of_pass_write_index: begin.then_some(0),
            end_of_pass_write_index: end.then_some(1),
        }
    }

    fn resolve(&self, encoder: &mut wgpu::CommandEncoder) {
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.read, 0, 16);
    }

    fn request(&self) {
        self.state.store(PENDING, Ordering::Release);
        let state = self.state.clone();
        self.read.map_async(wgpu::MapMode::Read, .., move |r| {
            state.store(if r.is_ok() { READY } else { FAILED }, Ordering::Release);
        });
    }

    fn collect(&self, device: &wgpu::Device) -> Option<f32> {
        if self.state.load(Ordering::Acquire) == PENDING {
            let _ = device.poll(wgpu::PollType::Poll);
        }
        if self.state.load(Ordering::Acquire) != READY {
            return None;
        }
        let ticks = self.read.get_mapped_range(..).ok().map(|view| {
            let tick = |i: usize| {
                let mut b = [0; 8];
                b.copy_from_slice(&view[i..i + 8]);
                u64::from_le_bytes(b)
            };
            tick(8).saturating_sub(tick(0))
        });
        self.read.unmap();
        self.state.store(IDLE, Ordering::Release);
        ticks.map(|t| t as f32 * self.period / 1e6)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn colors_keep_their_srgb_values() {
        assert_eq!(super::srgb(0xFF0033), [1.0, 0.0, 0.2, 1.0]);
    }
}
