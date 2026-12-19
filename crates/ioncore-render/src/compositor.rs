use std::sync::Arc;

use crate::RenderError;

/// Shared alpha mask atlas for shell chrome text. Uploaded once per device
/// generation; the UI thread only builds vertex streams in normalized device
/// coordinates.
pub struct UiAssets {
    pub width: u32,
    pub height: u32,
    pub alpha: Arc<Vec<u8>>,
}

impl std::fmt::Debug for UiAssets {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UiAssets")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.alpha.len())
            .finish()
    }
}

/// One shell frame in normalized device coordinates (y up). `page` is the
/// destination rect of the imported browser frame; solids and texts are
/// triangle lists laid over it.
#[derive(Debug, Default)]
pub struct UiScreen {
    pub page: [f32; 4],
    pub solids: Vec<[f32; 12]>,
    pub texts: Vec<[f32; 8]>,
}

pub const SOLID_FLOATS: usize = 12;
pub const TEXT_FLOATS: usize = 8;

/// CPU-visible vertex buffer grown on demand; the worker only ever submits it.
pub struct DynamicBuffer {
    buffer: wgpu::Buffer,
    capacity: u64,
}

impl DynamicBuffer {
    pub fn upload(
        slot: &mut Option<Self>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        label: &str,
        data: &[u8],
    ) {
        let needed = (data.len() as u64).max(64);
        if slot
            .as_ref()
            .is_none_or(|current| current.capacity < needed)
        {
            *slot = Some(Self {
                buffer: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: needed,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                capacity: needed,
            });
        }
        if let Some(current) = slot {
            queue.write_buffer(&current.buffer, 0, data);
        }
    }

    pub fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }
}

pub fn encode_vertices<const N: usize>(items: &[[f32; N]]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(items.len() * N * 4);
    for item in items {
        for value in item {
            bytes.extend_from_slice(&value.to_ne_bytes());
        }
    }
    bytes
}

/// GPU-only composition. Imported texture ownership and producer fences must
/// be established by the native adapter before creating a source binding.
pub struct Compositor {
    page_pipeline: wgpu::RenderPipeline,
    source_layout: wgpu::BindGroupLayout,
    page_uniform: wgpu::Buffer,
    page_bind: wgpu::BindGroup,
    solid_pipeline: wgpu::RenderPipeline,
    text_pipeline: wgpu::RenderPipeline,
    atlas_layout: wgpu::BindGroupLayout,
}

fn target(format: wgpu::TextureFormat) -> wgpu::ColorTargetState {
    wgpu::ColorTargetState {
        format,
        blend: None,
        write_mask: wgpu::ColorWrites::ALL,
    }
}

fn blended_target(format: wgpu::TextureFormat) -> wgpu::ColorTargetState {
    wgpu::ColorTargetState {
        format,
        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
    }
}

impl Compositor {
    pub async fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) -> Result<Self, RenderError> {
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let page_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ioncore GPU composite"),
            source: wgpu::ShaderSource::Wgsl(include_str!("composite.wgsl").into()),
        });
        let ui_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ioncore shell chrome"),
            source: wgpu::ShaderSource::Wgsl(include_str!("ui.wgsl").into()),
        });
        let page_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("page rect layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                count: None,
            }],
        });
        let source_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("page texture layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let atlas_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui atlas layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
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
        let page_pipeline = {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("page compositor layout"),
                bind_group_layouts: &[&page_layout, &source_layout],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("page compositor"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &page_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &page_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(target(format))],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let solid_pipeline = {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ui solid layout"),
                bind_group_layouts: &[],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("ui solid pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &ui_shader,
                    entry_point: Some("vs_solid"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: (SOLID_FLOATS * 4) as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 0,
                                shader_location: 0,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 8,
                                shader_location: 1,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 24,
                                shader_location: 2,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 40,
                                shader_location: 3,
                            },
                        ],
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &ui_shader,
                    entry_point: Some("fs_solid"),
                    compilation_options: Default::default(),
                    targets: &[Some(blended_target(format))],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let text_pipeline = {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ui text layout"),
                bind_group_layouts: &[&atlas_layout],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("ui text pipeline"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &ui_shader,
                    entry_point: Some("vs_text"),
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: (TEXT_FLOATS * 4) as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 0,
                                shader_location: 0,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 8,
                                shader_location: 1,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 16,
                                shader_location: 2,
                            },
                        ],
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &ui_shader,
                    entry_point: Some("fs_text"),
                    compilation_options: Default::default(),
                    targets: &[Some(blended_target(format))],
                }),
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let page_uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("page rect uniform"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        {
            let mut mapped = page_uniform.slice(..).get_mapped_range_mut();
            for (slot, value) in mapped
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([-1.0f32, -1.0, 1.0, 1.0])
            {
                slot.copy_from_slice(&value.to_ne_bytes());
            }
        }
        page_uniform.unmap();
        let page_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("page rect bind"),
            layout: &page_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: page_uniform.as_entire_binding(),
            }],
        });
        if let Some(error) = validation.pop().await {
            return Err(RenderError::Validation(error.to_string()));
        }
        Ok(Self {
            page_pipeline,
            source_layout,
            page_uniform,
            page_bind,
            solid_pipeline,
            text_pipeline,
            atlas_layout,
        })
    }

    pub fn bind_source(
        &self,
        device: &wgpu::Device,
        source: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("leased page texture"),
            layout: &self.source_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(source),
            }],
        })
    }

    pub fn bind_atlas(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        assets: &UiAssets,
    ) -> wgpu::BindGroup {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ui font atlas"),
            size: wgpu::Extent3d {
                width: assets.width,
                height: assets.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &assets.alpha,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(assets.width),
                rows_per_image: Some(assets.height),
            },
            wgpu::Extent3d {
                width: assets.width,
                height: assets.height,
                depth_or_array_layers: 1,
            },
        );
        let view = texture.create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ui atlas sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ui atlas bind"),
            layout: &self.atlas_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
            ],
        })
    }

    pub fn write_page_rect(&self, queue: &wgpu::Queue, rect: [f32; 4]) {
        let mut bytes = [0u8; 16];
        for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(rect) {
            slot.copy_from_slice(&value.to_ne_bytes());
        }
        queue.write_buffer(&self.page_uniform, 0, &bytes);
    }

    /// Draw only the imported page fullscreen, without shell chrome.
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        source: Option<&wgpu::BindGroup>,
        queue: &wgpu::Queue,
    ) {
        self.write_page_rect(queue, [-1.0, -1.0, 1.0, 1.0]);
        self.encode_scene(encoder, target, source, None, None);
    }

    pub fn encode_scene(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        source: Option<&wgpu::BindGroup>,
        solids: Option<(&wgpu::Buffer, u32)>,
        texts: Option<(&wgpu::Buffer, u32, &wgpu::BindGroup)>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("ioncore composite pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.025,
                        g: 0.03,
                        b: 0.04,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some(source) = source {
            pass.set_pipeline(&self.page_pipeline);
            pass.set_bind_group(0, &self.page_bind, &[]);
            pass.set_bind_group(1, source, &[]);
            pass.draw(0..3, 0..1);
        }
        if let Some((buffer, count)) = solids
            && count > 0
        {
            pass.set_pipeline(&self.solid_pipeline);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..count, 0..1);
        }
        if let Some((buffer, count, atlas)) = texts
            && count > 0
        {
            pass.set_pipeline(&self.text_pipeline);
            pass.set_bind_group(0, atlas, &[]);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..count, 0..1);
        }
    }
}
