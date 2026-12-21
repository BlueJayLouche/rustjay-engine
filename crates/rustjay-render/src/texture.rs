//! Texture types for wgpu. All textures use BGRA8 format.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static TEXTURE_GEN: AtomicU64 = AtomicU64::new(1);

/// Whether a device with these limits can hold a `width`×`height` texture.
/// An input frame is whatever size its sender says (NDI, Syphon, Spout, a
/// camera), and creating a texture past the limit is a validation error that
/// panics the render thread.
pub fn fits(limits: &wgpu::Limits, width: u32, height: u32) -> bool {
    let max = limits.max_texture_dimension_2d;
    (1..=max).contains(&width) && (1..=max).contains(&height)
}

/// A GPU texture with its view, sampler, and dimensions.
pub struct Texture {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
    pub width: u32,
    pub height: u32,
    /// Monotonic counter; bumped on every allocation for cache-key use.
    pub generation: u64,
}

impl Texture {
    /// Wrap an existing wgpu texture.
    pub fn from_wgpu_texture(
        texture: wgpu::Texture,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Self {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        Self {
            texture,
            view,
            sampler,
            width,
            height,
            generation: TEXTURE_GEN.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Create a texture from raw BGRA pixel data.
    pub fn from_bgra(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        label: &str,
        data: &[u8],
    ) -> Self {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        Self {
            texture,
            view,
            sampler,
            width,
            height,
            generation: TEXTURE_GEN.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Create a render-target texture at the working format (8-bit, or f16 when
    /// `RUSTJAY_RT_FORMAT=f16`). Use [`Self::create_render_target_with_format`] for
    /// textures that must hold a specific format — e.g. a `copy_texture_to_texture`
    /// destination of an 8-bit input, where a raw copy requires matching formats.
    pub fn create_render_target(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        label: &str,
    ) -> Self {
        Self::create_render_target_with_format(
            device,
            width,
            height,
            label,
            rustjay_core::working_format(),
        )
    }

    /// Create a render-target texture with an explicit format.
    pub fn create_render_target_with_format(
        device: &wgpu::Device,
        width: u32,
        height: u32,
        label: &str,
        format: wgpu::TextureFormat,
    ) -> Self {
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        Self {
            texture,
            view,
            sampler,
            width,
            height,
            generation: TEXTURE_GEN.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Update the texture contents from raw pixel data.
    pub fn update(&self, queue: &wgpu::Queue, data: &[u8]) {
        let expected = self.width as usize * self.height as usize * 4;
        if data.len() != expected {
            log::warn!(
                "Texture update data size mismatch: got {} bytes, expected {} for {}x{}",
                data.len(),
                expected,
                self.width,
                self.height
            );
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(self.width * 4),
                rows_per_image: Some(self.height),
            },
            wgpu::Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Fill the texture with black.
    pub fn clear_to_black(&self, queue: &wgpu::Queue) {
        let black = vec![0u8; self.width as usize * self.height as usize * 4];
        self.update(queue, &black);
    }
}

/// Manages an engine input texture, including external (Syphon/NDI) sources.
pub struct InputTexture {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pub texture: Option<Texture>,
    has_data: bool,
    ext_view: Option<wgpu::TextureView>,
    ext_sampler: Option<wgpu::Sampler>,
    pub texture_generation: u64,
    /// The size last refused, and whether that's been said yet.
    refused: Option<((u32, u32), bool)>,
}

impl InputTexture {
    /// Create a new input texture manager.
    pub fn new(device: Arc<wgpu::Device>, queue: Arc<wgpu::Queue>) -> Self {
        Self {
            device,
            queue,
            texture: None,
            has_data: false,
            ext_view: None,
            ext_sampler: None,
            texture_generation: 0, // 'no data' sentinel; first mutation bumps from global
            refused: None,
        }
    }

    /// Ensure the backing texture exists at the given size. `false`, and the
    /// texture left as it is, for a size this device can't hold.
    pub fn ensure_size(&mut self, width: u32, height: u32) -> bool {
        if !fits(&self.device.limits(), width, height) {
            return false;
        }
        match &self.texture {
            Some(tex) if tex.width == width && tex.height == height => {}
            _ => {
                log::info!("Creating input texture: {}x{}", width, height);
                self.texture = Some(Texture::from_bgra(
                    &self.device,
                    &self.queue,
                    width,
                    height,
                    "Input Texture",
                    &vec![0u8; width as usize * height as usize * 4],
                ));
                self.texture_generation = TEXTURE_GEN.fetch_add(1, Ordering::Relaxed);
            }
        }
        true
    }

    /// Size the texture for an input's frame, or refuse the frame: one past
    /// this device's limit would be a validation panic on the render thread
    /// (kovvbojAV/kovvboj#47). A refused frame isn't shown: the texture is
    /// cleared to black once, rather than the last frame staying up or a
    /// stand-in being made every frame, and [`take_refusal`](Self::take_refusal)
    /// says why.
    fn accept(&mut self, width: u32, height: u32) -> bool {
        if self.ensure_size(width, height) {
            self.refused = None;
            return true;
        }
        if self.refused.is_none_or(|(size, _)| size != (width, height)) {
            self.refused = Some(((width, height), false));
            if let Some(texture) = &self.texture {
                texture.clear_to_black(&self.queue);
            }
        }
        self.has_data = false;
        false
    }

    /// Why the input isn't shown, once per refused size: its frames don't fit
    /// this GPU's texture limit.
    pub fn take_refusal(&mut self) -> Option<String> {
        let ((width, height), said) = self.refused.as_mut()?;
        if std::mem::replace(said, true) {
            return None;
        }
        let max = self.device.limits().max_texture_dimension_2d;
        Some(format!(
            "Input frame {width}×{height} doesn't fit this GPU's {max} px texture limit, so it isn't shown"
        ))
    }

    /// Upload raw pixel data, resizing if necessary.
    pub fn update(&mut self, data: &[u8], width: u32, height: u32) {
        let expected = width as usize * height as usize * 4;
        if data.len() != expected {
            log::warn!(
                "InputTexture update data size mismatch: got {} bytes, expected {} for {}x{}",
                data.len(),
                expected,
                width,
                height
            );
            return;
        }
        if self.ext_view.is_some() {
            self.ext_view = None;
            self.ext_sampler = None;
        }
        if !self.accept(width, height) {
            return;
        }
        if let Some(ref tex) = self.texture {
            tex.update(&self.queue, data);
            self.has_data = true;
        }
    }

    /// Upload from a buffer the producer already filled in GPU-visible memory.
    ///
    /// The NDI receive thread writes frames straight into mapped buffers, so this
    /// only encodes the copy rather than paying for a memcpy the way
    /// [`update`](Self::update) does. `bytes_per_row` is the buffer's row stride,
    /// which the producer has already aligned for a copy and which is normally
    /// wider than `width * 4`.
    pub fn update_from_buffer(
        &mut self,
        buffer: &wgpu::Buffer,
        bytes_per_row: u32,
        width: u32,
        height: u32,
    ) {
        if self.ext_view.is_some() {
            self.ext_view = None;
            self.ext_sampler = None;
        }
        if !self.accept(width, height) {
            return;
        }
        let Some(ref dest) = self.texture else { return };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Input Texture Buffer Copy"),
            });
        encoder.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::TexelCopyTextureInfo {
                texture: &dest.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(std::iter::once(encoder.finish()));
        self.has_data = true;
    }

    /// Take ownership of an existing wgpu texture.
    pub fn swap_texture(&mut self, source: wgpu::Texture) {
        let width = source.width();
        let height = source.height();
        self.texture = Some(Texture::from_wgpu_texture(
            source,
            &self.device,
            width,
            height,
        ));
        self.has_data = true;
        self.texture_generation = TEXTURE_GEN.fetch_add(1, Ordering::Relaxed);
    }

    /// Copy contents from another wgpu texture.
    pub fn update_from_texture(&mut self, source: &wgpu::Texture) {
        let width = source.width();
        let height = source.height();
        if !self.accept(width, height) {
            return;
        }
        if let Some(ref dest) = self.texture {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Input Texture Copy"),
                });
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: source,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &dest.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
            self.queue.submit(std::iter::once(encoder.finish()));
            self.has_data = true;
        }
    }

    /// Use an external texture as the input source.
    ///
    /// Also copies into `self.texture` so plugins that need `raw_input` (e.g. delta's
    /// FrameHistory) see a non-None value even when the source is Syphon / IOSurface-backed.
    /// The Syphon output texture is created with COPY_SRC so this GPU blit is valid.
    pub fn set_external_texture(&mut self, tex: &wgpu::Texture) {
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        // Sampler parameters never change — create once and reuse.
        if self.ext_sampler.is_none() {
            self.ext_sampler = Some(self.device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Nearest,
                ..Default::default()
            }));
        }
        self.ext_view = Some(view);
        // GPU-to-GPU blit so raw_input is non-None for plugins that need the owned texture.
        self.update_from_texture(tex);
        self.has_data = true;
        self.texture_generation = TEXTURE_GEN.fetch_add(1, Ordering::Relaxed);
    }

    /// Clear the external texture reference.
    pub fn clear_external_texture(&mut self) {
        self.ext_view = None;
        self.ext_sampler = None;
        self.texture_generation = TEXTURE_GEN.fetch_add(1, Ordering::Relaxed);
    }

    /// Return the texture view to bind in shaders.
    pub fn binding_view(&self) -> Option<&wgpu::TextureView> {
        self.ext_view
            .as_ref()
            .or_else(|| self.texture.as_ref().map(|t| &t.view))
    }

    /// Return the sampler to bind in shaders.
    pub fn binding_sampler(&self) -> Option<&wgpu::Sampler> {
        self.ext_sampler
            .as_ref()
            .or_else(|| self.texture.as_ref().map(|t| &t.sampler))
    }

    /// Return the owned texture's view, if any.
    pub fn view(&self) -> Option<&wgpu::TextureView> {
        self.texture.as_ref().map(|t| &t.view)
    }

    /// Whether an external texture is currently set.
    pub fn has_external_texture(&self) -> bool {
        self.ext_view.is_some()
    }

    /// Whether any input data has been provided.
    pub fn has_data(&self) -> bool {
        self.has_data
    }

    /// Return the resolution of the input texture, defaulting to 1920x1080.
    pub fn resolution(&self) -> (u32, u32) {
        self.texture
            .as_ref()
            .map(|t| (t.width, t.height))
            .unwrap_or((1920, 1080))
    }
}

/// Texture that holds the previous frame's output for feedback effects.
pub struct PreviousFrameTexture {
    pub texture: Texture,
}

impl PreviousFrameTexture {
    /// Create a new feedback texture with the given dimensions.
    pub fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        Self {
            texture: Texture::create_render_target(device, width, height, "Previous Frame"),
        }
    }

    /// Resize the feedback texture.
    pub fn resize(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        self.texture = Texture::create_render_target(device, width, height, "Previous Frame");
    }

    /// Copy the contents of `source` into this feedback texture.
    pub fn copy_from(&self, encoder: &mut wgpu::CommandEncoder, source: &wgpu::Texture) {
        let width = self.texture.width.min(source.width());
        let height = self.texture.height.min(source.height());
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: source,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_frame_fits_up_to_the_limit_on_both_sides() {
        let limits = wgpu::Limits::default();
        let max = limits.max_texture_dimension_2d;
        assert!(super::fits(&limits, max, 1) && super::fits(&limits, 1, max));
        assert!(!super::fits(&limits, max + 1, 16));
        assert!(!super::fits(&limits, 16, max + 1));
        assert!(
            !super::fits(&limits, 0, 16),
            "an empty frame isn't a texture"
        );
    }
}
