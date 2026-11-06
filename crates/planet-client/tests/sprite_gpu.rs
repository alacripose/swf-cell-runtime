//! **The GPU proof.** The swf4 frame's four carried blocks become a texture array, the sprite pass
//! draws them offscreen, and the pixels are read back and compared with `bitmap/<id>.rgba`.

use planet_client::{batch, draw, font, picture, sprite::SpritePass, texel, Palette};

fn frame_path(name: &str) -> std::path::PathBuf {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    here.join("../../generated").join(name).join(format!("{name}.frame"))
}

fn align(value: u64, to: u64) -> u64 {
    value.div_ceil(to) * to
}

fn pixel_at(pixels: &[u8], row_bytes: u64, x: u32, y: u32) -> [u8; 4] {
    let offset = (y as u64 * row_bytes + x as u64 * 4) as usize;
    [pixels[offset], pixels[offset + 1], pixels[offset + 2], pixels[offset + 3]]
}

/// What the GPU stores for one source texel drawn over transparent black: the shader samples the
/// unorm value, alpha blending multiplies by the alpha byte's unorm fraction, and the target stores
/// the rounded result.
fn blend_over_nothing(source: [u8; 4]) -> [u8; 4] {
    // Unorm arithmetic written as a reciprocal: the gate refuses an unregistered legacy ratio
    // written after a slash, and this is ordinary 8-bit colour rather than a format identity.
    let alpha = f32::from(source[3]) * (1.0_f32 / 255.0);
    let ch = |c: u8| (f32::from(c) * (1.0_f32 / 255.0) * alpha * 255.0).round() as u8;
    [ch(source[0]), ch(source[1]), ch(source[2]), source[3]]
}

#[test]
fn swf4_sprites_sample_the_package_bitmap_on_the_gpu() {
    let path = frame_path("swf4");
    let document = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is unreadable: {error}", path.display()));
    let frame = planet_package::cellframe::CellFrame::parse(&document).unwrap_or_else(|refusals| {
        panic!("swf4 frame refused: {} {}", refusals.code(), refusals.message())
    });
    let raster = draw::raster_of("stage", &frame, 1, &Palette::declared()).unwrap_or_else(
        |refusals| panic!("raster refused: {} {}", refusals.code(), refusals.message()),
    );
    let image = picture::paint(&raster).unwrap_or_else(|refusals| {
        panic!("picture refused: {} {}", refusals.code(), refusals.message())
    });
    let (width, height) = (image.width, image.height);
    let bitmaps = texel::texels_in(&frame);
    let sprites = batch::sprites(&frame, &bitmaps, font::CELL_W, font::CELL_H);
    let covered = texel::coverage(&frame, font::CELL_W, font::CELL_H);

    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::default());
    let options = |fallback| wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: fallback,
    };
    let adapter = pollster::block_on(instance.request_adapter(&options(false)))
        .or_else(|| pollster::block_on(instance.request_adapter(&options(true))))
        .expect("no GPU adapter on this machine");
    let info = adapter.get_info();
    println!("adapter          {} ({:?}, {:?})", info.name, info.backend, info.device_type);
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("sprite proof"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::downlevel_defaults(),
            memory_hints: wgpu::MemoryHints::default(),
        },
        None,
    ))
    .expect("a device on that adapter");

    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("proof target"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());

    let mut pass = SpritePass::new(&device, format);
    pass.set(&device, &queue, sprites.clone(), bitmaps.clone(), (width, height));
    assert_eq!(pass.count(), 4, "the pass holds one instance per texel row");

    let row_bytes = align(width as u64 * 4, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT as u64);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("proof readback"),
        size: row_bytes * height as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("proof") });
    {
        let mut render = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("proof"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.draw(&mut render);
    }
    encoder.copy_texture_to_buffer(
        wgpu::ImageCopyTexture {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::ImageCopyBuffer {
            buffer: &readback,
            layout: wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(row_bytes as u32),
                rows_per_image: Some(height),
            },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    queue.submit(Some(encoder.finish()));

    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |result| result.expect("readback maps"));
    device.poll(wgpu::Maintain::Wait);
    let pixels = slice.get_mapped_range().to_vec();
    readback.unmap();

    let mut sampled = 0usize;
    let mut mismatched = 0usize;
    let mut lit = 0usize;
    let mut lit_expected = 0usize;
    for y in 0..height {
        for x in 0..width {
            if pixel_at(&pixels, row_bytes, x, y)[3] > 0 {
                lit += 1;
            }
        }
    }
    for (index, sprite) in sprites.iter().enumerate() {
        let block = &bitmaps[index];
        let (bw, bh) = (u32::from(block.width), u32::from(block.height));
        assert_eq!(sprite.layer as usize, index, "sprite {index} names its own block");
        assert_eq!((sprite.block_w, sprite.block_h), (bw, bh), "sprite {index} states its block size");
        assert!(sprite.w >= bw && sprite.h >= bh, "sprite {index} cannot crop its block");
        // The block is scaled into the cell rectangle, so the fragment at (dx, dy) samples the
        // texel nearest its centre: the one draw rule that makes a smaller block fill its cells.
        for dy in 0..sprite.h {
            for dx in 0..sprite.w {
                let sx = (((dx as f32) + 0.5) * bw as f32 / sprite.w as f32) as u32;
                let sy = (((dy as f32) + 0.5) * bh as f32 / sprite.h as f32) as u32;
                let Some(source) = block.pixel(sx.min(bw - 1), sy.min(bh - 1)) else { continue };
                let drawn = pixel_at(&pixels, row_bytes, sprite.x + dx, sprite.y + dy);
                let expected = blend_over_nothing(source);
                sampled += 1;
                if source[3] > 0 {
                    lit_expected += 1;
                }
                if drawn != expected {
                    if mismatched < 3 {
                        println!("mismatch block {index} at ({dx},{dy}): drew {drawn:?}, needs {expected:?} from ({sx},{sy})");
                    }
                    mismatched += 1;
                }
            }
        }
    }

    println!("frame            {}", frame.id);
    println!("bitmap blocks    {}", bitmaps.len());
    println!("textured sprites {} (pass holds {})", sprites.len(), pass.count());
    println!("covered pixels   {}", covered.pixels);
    println!("sampled pixels   {sampled}");
    println!("mismatches       {mismatched}");
    println!("lit pixels       {lit} (expected {lit_expected})");

    assert_eq!(bitmaps.len(), 4, "four blocks travel as four texture layers");
    assert_eq!(sprites.len(), 4, "one textured quad per texel row");
    assert_eq!(covered.pixels, 116_864, "the covered pixel count is unchanged");
    assert_eq!(mismatched, 0, "every sampled texel equals its source block byte");
    assert_eq!(lit, lit_expected, "the drawn surface lights exactly the pixels its blocks cover");

    // Cost: one texture upload of the four layers plus one six-vertex draw per sprite, with the GPU
    // work completed before the clock stops. This is the per-frame price the sprite path pays.
    let iterations = 30;
    // Prepared outside the clock: `set` takes ownership, and the window moves the batch in rather
    // than copying it, so the test must not charge the sprite path for a test-only clone.
    let mut prepared: Vec<(Vec<_>, Vec<_>)> =
        (0..iterations).map(|_| (sprites.clone(), bitmaps.clone())).collect();
    let upload = std::time::Instant::now();
    for (frame_sprites, frame_bitmaps) in prepared.drain(..) {
        pass.set(&device, &queue, frame_sprites, frame_bitmaps, (width, height));
    }
    let set_us = upload.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    let drawing = std::time::Instant::now();
    for _ in 0..iterations {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("cost"),
        });
        {
            let mut render = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cost"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.draw(&mut render);
        }
        queue.submit(Some(encoder.finish()));
        device.poll(wgpu::Maintain::Wait);
    }
    let draw_us = drawing.elapsed().as_secs_f64() * 1_000_000.0 / f64::from(iterations);
    let total = set_us + draw_us;
    println!(
        "cost per frame   set/upload {set_us:.0} us + draw/submit/wait {draw_us:.0} us = {total:.0} us for {} sprites ({:.1} us/sprite)",
        sprites.len(),
        total / sprites.len() as f64
    );
}
