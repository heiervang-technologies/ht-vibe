use super::{Component, ShaderCode, ShaderCodeError};
use crate::{components::ComponentAudio, Renderable, Renderer};
use chrono::Timelike;
use pollster::FutureExt;
use std::borrow::Cow;
use vibe_audio::{
    fetcher::Fetcher, BarProcessor, BarProcessorConfig, BpmDetector, BpmDetectorConfig,
    CubicSplineInterpolation, SampleProcessor,
};
use wgpu::include_wgsl;

const ENTRYPOINT: &str = "main";

pub struct FragmentCanvasDescriptor<'a, F: Fetcher> {
    pub sample_processor: &'a SampleProcessor<F>,
    pub audio_conf: BarProcessorConfig,
    pub renderer: &'a Renderer,
    pub format: wgpu::TextureFormat,

    // fragment shader relevant stuff
    pub fragment_code: ShaderCode,
    pub img: Option<image::DynamicImage>,
}

struct TextureCtx {
    sampler: wgpu::Sampler,
    _texture: wgpu::Texture,
    tv: wgpu::TextureView,
}

pub struct FragmentCanvas {
    bar_processor: BarProcessor<CubicSplineInterpolation>,
    bpm_detector: BpmDetector,
    last_bpm: Option<f32>,
    pending_pick: Option<u32>,

    // GPU uniform buffers (bindings 0-14, see fragment_preamble.wgsl)
    iresolution: wgpu::Buffer,
    freqs: wgpu::Buffer,
    itime: wgpu::Buffer,
    imouse: wgpu::Buffer,
    ibpm: wgpu::Buffer,
    icolors: wgpu::Buffer,
    imouseclick: wgpu::Buffer,
    ilocaltime: wgpu::Buffer,
    ikeys: wgpu::Buffer,
    igamestate: wgpu::Buffer,
    iaistate: wgpu::Buffer,
    iprojectiles: wgpu::Buffer,
    islow: wgpu::Buffer,
    _itexture: Option<TextureCtx>,

    // Click state (normalized [0,1] coordinates, see Component::update_mouse_click)
    last_click_pos: (f32, f32),
    last_click_time: f32,
    resolution: [u32; 2],

    bind_group0: wgpu::BindGroup,

    pipeline: wgpu::RenderPipeline,

    // GPU readback for pixel (0,0) — used by shaders that encode data there.
    // See post_render() for the full pipeline documentation.
    readback_buffer: wgpu::Buffer,
    readback_frames_remaining: u8, // countdown: try reading for N frames after click
    surface_format: wgpu::TextureFormat, // needed to decode pixel byte order (BGRA vs RGBA)
}

impl FragmentCanvas {
    pub fn new<F: Fetcher>(desc: &FragmentCanvasDescriptor<F>) -> Result<Self, ShaderCodeError> {
        let device = desc.renderer.device();
        let queue = desc.renderer.queue();
        let bar_processor = BarProcessor::new(desc.sample_processor, desc.audio_conf.clone());
        let total_amount_bars = bar_processor.total_amount_bars_per_channel();
        let bpm_detector = BpmDetector::new(desc.sample_processor, BpmDetectorConfig::default());

        let iresolution = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iResolution` buffer"),
            size: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let freqs = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `freqs` buffer"),
            size: (std::mem::size_of::<f32>() * total_amount_bars) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let itime = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iTime` buffer"),
            size: std::mem::size_of::<f32>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let imouse = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iMouse` buffer"),
            size: std::mem::size_of::<[f32; 2]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let ibpm = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iBPM` buffer"),
            size: std::mem::size_of::<f32>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let icolors = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iColors` buffer"),
            // 4 colors as vec4f (vec4 for alignment, xyz = rgb, w = unused)
            size: (std::mem::size_of::<[f32; 4]>() * 4) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let imouseclick = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iMouseClick` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let ilocaltime = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iLocalTime` buffer"),
            size: std::mem::size_of::<f32>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let ikeys = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iKeys` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let igamestate = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iGameState` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let iaistate = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iAIState` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let iprojectiles = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iProjectiles` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let islow = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: `iSlow` buffer"),
            size: std::mem::size_of::<[f32; 4]>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let itexture = desc.img.as_ref().map(|img| {
            let sampler = device.create_sampler(&crate::util::DEFAULT_SAMPLER_DESCRIPTOR);
            let texture = crate::util::load_img_to_texture(device, queue, img);
            let tv = texture.create_view(&wgpu::TextureViewDescriptor::default());

            TextureCtx {
                sampler,
                _texture: texture,
                tv,
            }
        });

        let bind_group0_layout = {
            let mut entries = vec![
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iBPM
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iColors
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iMouseClick
                wgpu::BindGroupLayoutEntry {
                    binding: 8,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iLocalTime
                wgpu::BindGroupLayoutEntry {
                    binding: 9,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iKeys
                wgpu::BindGroupLayoutEntry {
                    binding: 10,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iGameState
                wgpu::BindGroupLayoutEntry {
                    binding: 11,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iAIState
                wgpu::BindGroupLayoutEntry {
                    binding: 12,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iProjectiles
                wgpu::BindGroupLayoutEntry {
                    binding: 13,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // iSlow
                wgpu::BindGroupLayoutEntry {
                    binding: 14,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ];

            if let Some(_texture) = &itexture {
                entries.extend_from_slice(&[
                    wgpu::BindGroupLayoutEntry {
                        binding: 6,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 7,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                ]);
            }

            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Fragment canvas: Bind group 0 layout"),
                entries: &entries,
            })
        };

        let pipeline = {
            let vertex_module =
                device.create_shader_module(include_wgsl!("../utils/full_screen_vertex.wgsl"));

            let fragment_module = {
                let source = desc.fragment_code.source().map_err(ShaderCodeError::from)?;

                let shader_source = match desc.fragment_code.language {
                    super::ShaderLanguage::Wgsl => {
                        const PREAMBLE: &str = include_str!("./fragment_preamble.wgsl");
                        let full_code = format!("{}\n{}", PREAMBLE, source);
                        wgpu::ShaderSource::Wgsl(Cow::Owned(full_code))
                    }
                    super::ShaderLanguage::Glsl => {
                        const PREAMBLE: &str = include_str!("./fragment_preamble.glsl");
                        let full_code = format!("{}\n{}", PREAMBLE, source);
                        wgpu::ShaderSource::Glsl {
                            shader: Cow::Owned(full_code),
                            stage: wgpu::naga::ShaderStage::Fragment,
                            defines: &[],
                        }
                    }
                };

                let err_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("Fragment canvas fragment module"),
                    source: shader_source,
                });

                if let Some(err) = err_scope.pop().block_on() {
                    return Err(ShaderCodeError::ParseError(err));
                }

                module
            };

            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Fragment canvas: Pipeline layout"),
                bind_group_layouts: &[Some(&bind_group0_layout)],
                ..Default::default()
            });

            device.create_render_pipeline(&crate::util::simple_pipeline_descriptor(
                crate::util::SimpleRenderPipelineDescriptor {
                    label: "Fragment canvas render pipeline",
                    layout: Some(&pipeline_layout),
                    vertex: wgpu::VertexState {
                        module: &vertex_module,
                        entry_point: None,
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        buffers: &[],
                    },
                    fragment: wgpu::FragmentState {
                        module: &fragment_module,
                        entry_point: Some(ENTRYPOINT),
                        compilation_options: wgpu::PipelineCompilationOptions::default(),
                        targets: &[Some(wgpu::ColorTargetState {
                            format: desc.format,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::all(),
                        })],
                    },
                },
            ))
        };

        let bind_group0 = {
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: iresolution.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: freqs.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: itime.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: imouse.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: ibpm.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: icolors.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: imouseclick.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: ilocaltime.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 10,
                    resource: ikeys.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 11,
                    resource: igamestate.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: iaistate.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 13,
                    resource: iprojectiles.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 14,
                    resource: islow.as_entire_binding(),
                },
            ];

            if let Some(texture) = &itexture {
                entries.extend_from_slice(&[
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::Sampler(&texture.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&texture.tv),
                    },
                ]);
            }

            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Fragment canvas: Bind group 0"),
                layout: &bind_group0_layout,
                entries: &entries,
            })
        };

        let readback_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fragment canvas: readback staging buffer"),
            size: 256, // wgpu requires bytes_per_row to be multiple of COPY_BYTES_PER_ROW_ALIGNMENT (256)
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Ok(Self {
            bar_processor,
            bpm_detector,
            last_bpm: None,
            pending_pick: None,

            iresolution,
            freqs,
            itime,
            imouse,
            ibpm,
            icolors,
            imouseclick,
            ilocaltime,
            ikeys,
            igamestate,
            iaistate,
            iprojectiles,
            islow,
            _itexture: itexture,

            last_click_pos: (-1.0, -1.0),
            last_click_time: 0.0,
            resolution: [0, 0],

            bind_group0,

            pipeline,

            readback_buffer,
            readback_frames_remaining: 0,
            surface_format: desc.format,
        })
    }
}

impl Renderable for FragmentCanvas {
    fn render_with_renderpass(&self, pass: &mut wgpu::RenderPass) {
        pass.set_bind_group(0, &self.bind_group0, &[]);
        pass.set_pipeline(&self.pipeline);
        pass.draw(0..4, 0..1);
    }
}

impl<F: Fetcher> ComponentAudio<F> for FragmentCanvas {
    fn update_audio(&mut self, queue: &wgpu::Queue, processor: &SampleProcessor<F>) {
        // Update frequency bars
        let bar_values = self.bar_processor.process_bars(processor);
        queue.write_buffer(&self.freqs, 0, bytemuck::cast_slice(&bar_values[0]));

        // Update BPM
        let bpm = self.bpm_detector.process(processor);
        queue.write_buffer(&self.ibpm, 0, bytemuck::bytes_of(&bpm));
        self.last_bpm = Some(bpm);
    }
}

impl Component for FragmentCanvas {
    fn update_resolution(&mut self, renderer: &crate::Renderer, new_resolution: [u32; 2]) {
        self.resolution = new_resolution;
        let queue = renderer.queue();

        queue.write_buffer(
            &self.iresolution,
            0,
            bytemuck::cast_slice(&[new_resolution[0] as f32, new_resolution[1] as f32]),
        );
    }

    fn update_time(&mut self, queue: &wgpu::Queue, new_time: f32) {
        queue.write_buffer(&self.itime, 0, bytemuck::bytes_of(&new_time));

        // Write current wall-clock time as hours since midnight
        let now = chrono::Local::now();
        let local_time =
            now.hour() as f32 + now.minute() as f32 / 60.0 + now.second() as f32 / 3600.0;
        queue.write_buffer(&self.ilocaltime, 0, bytemuck::bytes_of(&local_time));
    }

    fn update_mouse_position(&mut self, queue: &wgpu::Queue, new_pos: (f32, f32)) {
        queue.write_buffer(
            &self.imouse,
            0,
            bytemuck::cast_slice(&[new_pos.0, new_pos.1]),
        );
    }

    /// Handle a mouse click.
    ///
    /// Click-to-interact pipeline overview:
    ///   1. Caller normalizes pixel coords to [0,1] and calls this method.
    ///   2. We write the click to the GPU uniform `iMouseClick` (vec4f: x, y, time, 0).
    ///   3. We start GPU readback: for the next few frames, `post_render` copies pixel (0,0)
    ///      from the rendered texture. The shader encodes a clicked entity ID there.
    ///   4. When readback finds a hit, the id is stored and handed out once by `take_pick`.
    fn update_mouse_click(&mut self, queue: &wgpu::Queue, pos: (f32, f32), time: f32) {
        self.last_click_pos = pos;
        self.last_click_time = time;
        queue.write_buffer(
            &self.imouseclick,
            0,
            bytemuck::cast_slice(&[pos.0, pos.1, time, 0.0]),
        );

        if pos.0 >= 0.0 {
            // Start GPU readback: the shader may encode a hit entity id at pixel (0,0).
            // We check for up to 6 frames to give the GPU time to render the click.
            self.readback_frames_remaining = 6;
        }
    }

    /// GPU readback for shader-encoded click data.
    ///
    /// Some shaders encode hit-test results at pixel (0,0):
    ///   - The shader writes a marked pixel at (0,0): green = 165/255 and blue = 90/255
    ///     (`PICK_MARK_G`/`PICK_MARK_B`), red = `entity_id + 1` (0 = no hit).
    ///   - Without the mark the pixel is ordinary scene colour and is ignored, so shaders
    ///     that do not report picks never produce one.
    ///
    /// This method copies pixel (0,0) to a staging buffer, maps it, and decodes the red
    /// pixel. On a hit, the id is stored and returned once by `take_pick`.
    fn post_render(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture) {
        if self.readback_frames_remaining == 0 {
            return;
        }

        // Copy pixel (0,0) from rendered surface texture to staging buffer.
        // The staging buffer is 256 bytes (wgpu requires COPY_BYTES_PER_ROW_ALIGNMENT).
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.readback_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(encoder.finish()));

        // Map the buffer synchronously and read the pixel.
        let buffer_slice = self.readback_buffer.slice(..4);
        let (tx, rx) = std::sync::mpsc::channel();
        buffer_slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });

        if rx.recv().ok().and_then(|r| r.ok()).is_some() {
            let data = buffer_slice.get_mapped_range();
            let bytes: [u8; 4] = [data[0], data[1], data[2], data[3]];
            drop(data);
            self.readback_buffer.unmap();

            match decode_pick_pixel(bytes, self.surface_format) {
                PickPixel::Hit(id) => {
                    self.pending_pick = Some(id);
                    self.readback_frames_remaining = 0;
                }
                // The shader answered "nothing there": stop reading back.
                PickPixel::Miss => self.readback_frames_remaining = 0,
                // Ordinary scene colour: this shader does not report picks (or has not
                // rendered the click yet). Never treat it as an id.
                PickPixel::Scene => self.readback_frames_remaining -= 1,
            }
        } else {
            self.readback_buffer.unmap();
            self.readback_frames_remaining -= 1;
        }
    }

    fn bpm(&self) -> Option<f32> {
        self.last_bpm
    }

    fn take_pick(&mut self) -> Option<u32> {
        self.pending_pick.take()
    }

    fn update_keys(&mut self, queue: &wgpu::Queue, keys: [f32; 4]) {
        queue.write_buffer(&self.ikeys, 0, bytemuck::cast_slice(&keys));
    }

    fn update_game_state(&mut self, queue: &wgpu::Queue, state: [f32; 4], ai: [f32; 4]) {
        queue.write_buffer(&self.igamestate, 0, bytemuck::cast_slice(&state));
        queue.write_buffer(&self.iaistate, 0, bytemuck::cast_slice(&ai));
    }

    fn update_combat(&mut self, queue: &wgpu::Queue, projectiles: [f32; 4], slow: [f32; 4]) {
        queue.write_buffer(&self.iprojectiles, 0, bytemuck::cast_slice(&projectiles));
        queue.write_buffer(&self.islow, 0, bytemuck::cast_slice(&slow));
    }

    fn update_colors(&mut self, queue: &wgpu::Queue, colors: &[[f32; 3]; 4]) {
        // Convert to vec4 format for GPU alignment (xyz = rgb, w = 1.0)
        let colors_vec4: [[f32; 4]; 4] = [
            [colors[0][0], colors[0][1], colors[0][2], 1.0],
            [colors[1][0], colors[1][1], colors[1][2], 1.0],
            [colors[2][0], colors[2][1], colors[2][2], 1.0],
            [colors[3][0], colors[3][1], colors[3][2], 1.0],
        ];

        queue.write_buffer(&self.icolors, 0, bytemuck::cast_slice(&colors_vec4));
    }
}

/// Green and blue bytes that mark pixel (0,0) as a pick answer rather than scene colour.
pub const PICK_MARK_G: u8 = 165;
pub const PICK_MARK_B: u8 = 90;

#[derive(Debug, PartialEq, Eq)]
enum PickPixel {
    Hit(u32),
    Miss,
    Scene,
}

fn decode_pick_pixel(bytes: [u8; 4], format: wgpu::TextureFormat) -> PickPixel {
    let (r, g, b) = match format {
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => {
            (bytes[2], bytes[1], bytes[0])
        }
        _ => (bytes[0], bytes[1], bytes[2]),
    };
    if g != PICK_MARK_G || b != PICK_MARK_B {
        return PickPixel::Scene;
    }
    match r {
        0 => PickPixel::Miss,
        r => PickPixel::Hit(u32::from(r) - 1),
    }
}

#[cfg(test)]
mod pick_tests {
    use super::*;
    use wgpu::TextureFormat::{Bgra8Unorm, Rgba8Unorm};

    #[test]
    fn marked_pixel_decodes_in_both_byte_orders() {
        assert_eq!(
            decode_pick_pixel([21, 165, 90, 255], Rgba8Unorm),
            PickPixel::Hit(20)
        );
        assert_eq!(
            decode_pick_pixel([90, 165, 21, 255], Bgra8Unorm),
            PickPixel::Hit(20)
        );
        assert_eq!(
            decode_pick_pixel([0, 165, 90, 255], Rgba8Unorm),
            PickPixel::Miss
        );
    }

    #[test]
    fn scene_colour_is_never_a_pick() {
        // Sky-ish top-left pixel: red is non-zero but there is no mark.
        assert_eq!(
            decode_pick_pixel([68, 80, 104, 255], Rgba8Unorm),
            PickPixel::Scene
        );
        assert_eq!(
            decode_pick_pixel([104, 80, 68, 255], Bgra8Unorm),
            PickPixel::Scene
        );
    }
}
