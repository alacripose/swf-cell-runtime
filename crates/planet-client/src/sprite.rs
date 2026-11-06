//! **The sprite pass, as one unit.** A frame's carried bitmaps become one padded texture array; each
//! `texel` row becomes one instance that samples its own block. This module owns the shader, the
//! pipeline, the sampler and the instance buffer, so the window and the offscreen proof drive the
//! same code rather than two copies of it.

use planet_package::texels::Texels;
use wgpu::util::DeviceExt;

use crate::batch::Sprite;
use crate::present::{self, SpriteInstance};

const SPRITE_SHADER: &str = r#"
struct Sprite {
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) layer: vec4<f32>,
};
struct VertexOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) layer: f32,
};
@group(0) @binding(0) var blocks: texture_2d_array<f32>;
@group(0) @binding(1) var sampler_: sampler;
@vertex
fn vertex(@builtin(vertex_index) index: u32, instance: Sprite) -> VertexOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let corner = corners[index];
    var out: VertexOut;
    out.position = vec4<f32>(
        instance.rect.x + corner.x * instance.rect.z,
        instance.rect.y + corner.y * instance.rect.w, 0.0, 1.0);
    out.uv = vec2<f32>(
        instance.uv.x + corner.x * (instance.uv.z - instance.uv.x),
        instance.uv.y + corner.y * (instance.uv.w - instance.uv.y));
    out.layer = instance.layer.x;
    return out;
}
@fragment
fn fragment(in: VertexOut) -> @location(0) vec4<f32> {
    return textureSample(blocks, sampler_, in.uv, i32(in.layer));
}
"#;

/// The sprite pass: one pipeline, one bind group, one instance buffer.
pub struct SpritePass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bind_group: wgpu::BindGroup,
    texture: wgpu::Texture,
    buffer: wgpu::Buffer,
    capacity: u64,
    count: u32,
    sprites: Vec<Sprite>,
    layer_size: (u32, u32),
}

impl SpritePass {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sprites"),
            source: wgpu::ShaderSource::Wgsl(SPRITE_SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sprite blocks"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let attributes = [
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 2 },
        ];
        let buffers = [wgpu::VertexBufferLayout {
            array_stride: SpriteInstance::STRIDE as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &attributes,
        }];
        let targets = [Some(wgpu::ColorTargetState {
            format,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sprites"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sprites"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vertex",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &buffers,
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fragment",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sprite sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let texture = blank_texture(device, 1);
        let view = texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sprite blocks"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sprites"),
            contents: &[0u8; SpriteInstance::STRIDE as usize],
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        Self {
            pipeline,
            layout,
            sampler,
            bind_group,
            texture,
            buffer,
            capacity: SpriteInstance::STRIDE as u64,
            count: 0,
            sprites: Vec::new(),
            layer_size: (1, 1),
        }
    }

    pub fn count(&self) -> u32 {
        self.count
    }
}

impl SpritePass {
    /// Takes the frame's sprites and their carried blocks, rebuilding the texture array and the
    /// instance buffer. Layers are padded to the largest block; `uv` covers only the real bitmap.
    pub fn set(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        sprites: Vec<Sprite>,
        bitmaps: Vec<Texels>,
        viewport: (u32, u32),
    ) {
        self.sprites = sprites;
        self.count = self.sprites.len() as u32;
        if self.sprites.is_empty() || bitmaps.is_empty() {
            self.count = 0;
            return;
        }
        let layer_w = u32::from(bitmaps.iter().map(|t| t.width).max().unwrap_or(1)).max(1);
        let layer_h = u32::from(bitmaps.iter().map(|t| t.height).max().unwrap_or(1)).max(1);
        self.layer_size = (layer_w, layer_h);
        let rebuilt = self.texture.width() != layer_w
            || self.texture.height() != layer_h
            || self.texture.depth_or_array_layers() as usize != bitmaps.len();
        if rebuilt {
            self.texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sprite blocks"),
                size: wgpu::Extent3d {
                    width: layer_w,
                    height: layer_h,
                    depth_or_array_layers: bitmaps.len() as u32,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = self.texture.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });
            self.bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sprite blocks"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
        }
        // One upload for the whole array: every layer laid out at the padded width, so the cost is
        // one staging write per frame rather than one per carried block.
        let layer_bytes_len = (4 * layer_w * layer_h) as usize;
        let mut layers = vec![0u8; layer_bytes_len * bitmaps.len()];
        for (index, texels) in bitmaps.iter().enumerate() {
            let (bw, bh) = (u32::from(texels.width), u32::from(texels.height));
            let base = index * layer_bytes_len;
            let raw: Vec<u8> = texels.pixels.iter().flatten().copied().collect();
            if bw == layer_w {
                layers[base..base + raw.len()].copy_from_slice(&raw);
            } else {
                let row_bytes = (bw * 4) as usize;
                for row in 0..bh {
                    let src = (row * bw * 4) as usize;
                    let dst = base + (row * layer_w * 4) as usize;
                    layers[dst..dst + row_bytes].copy_from_slice(&raw[src..src + row_bytes]);
                }
            }
        }
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &layers,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4 * layer_w),
                rows_per_image: Some(layer_h),
            },
            wgpu::Extent3d {
                width: layer_w,
                height: layer_h,
                depth_or_array_layers: bitmaps.len() as u32,
            },
        );
        let instances = present::sprite_instances(&self.sprites, (layer_w, layer_h), viewport);
        let bytes = present::sprite_bytes(&instances);
        if bytes.len() as u64 > self.capacity {
            self.buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sprites"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.capacity = bytes.len() as u64;
        }
        queue.write_buffer(&self.buffer, 0, &bytes);
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        if self.count == 0 {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        pass.draw(0..6, 0..self.count);
    }
}

fn blank_texture(device: &wgpu::Device, layers: u32) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("sprite blocks"),
        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    texture
}

impl SpritePass {
    /// Re-project the sprites already handed over, for a surface that changed size.
    pub fn set_viewport(&mut self, queue: &wgpu::Queue, viewport: (u32, u32)) {
        if self.sprites.is_empty() || self.layer_size == (1, 1) {
            return;
        }
        let bytes = present::sprite_bytes(&present::sprite_instances(
            &self.sprites,
            self.layer_size,
            viewport,
        ));
        queue.write_buffer(&self.buffer, 0, &bytes);
    }
}
