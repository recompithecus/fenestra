//! Textures an application renders itself on GPUI's wgpu device and shows in
//! the scene with `Window::paint_external_texture`.
//!
//! The application gets the device and queue from [`shared_device`], renders
//! into a texture with `TEXTURE_BINDING` usage, and registers it under an id
//! with [`set_external_texture`] before the frame that paints it. Work the
//! application submits to the shared queue before GPUI's frame is ordered
//! before that frame, so no extra synchronisation is needed.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

struct Entry {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// Changes when the entry holds another texture, so bind groups are rebuilt.
    generation: u64,
}

static REGISTRY: Mutex<Option<HashMap<u32, Entry>>> = Mutex::new(None);
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
/// Changes whenever any external texture may show other pixels, so a frame
/// snapshot that contains one is never reused.
static CONTENT_GENERATION: AtomicU64 = AtomicU64::new(0);
static SHARED_DEVICE: Mutex<Option<(wgpu::Device, wgpu::Queue)>> = Mutex::new(None);

/// The device and queue GPUI renders with, once a window has created them.
pub fn shared_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    SHARED_DEVICE.lock().clone()
}

pub(crate) fn set_shared_device(device: &wgpu::Device, queue: &wgpu::Queue) {
    *SHARED_DEVICE.lock() = Some((device.clone(), queue.clone()));
}

/// Shows `texture` wherever the scene paints external texture `id`. Call it
/// each time the texture's pixels change, even when it is the same texture.
///
/// The texture must come from [`shared_device`] and have `TEXTURE_BINDING`
/// usage and a filterable float format; ids must be below `1 << 31`.
pub fn set_external_texture(id: u32, texture: &wgpu::Texture) {
    assert!(id < gpui::AtlasTextureId::EXTERNAL, "external texture id out of range");
    let mut registry = REGISTRY.lock();
    let registry = registry.get_or_insert_with(HashMap::default);
    let same = registry.get(&id).is_some_and(|entry| entry.texture == *texture);
    if !same {
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
        registry.insert(id, Entry { texture: texture.clone(), view, generation });
    }
    CONTENT_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Stops showing external texture `id` and releases GPUI's reference to it.
pub fn remove_external_texture(id: u32) {
    if let Some(registry) = REGISTRY.lock().as_mut() {
        registry.remove(&id);
    }
    CONTENT_GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// The view and generation of external texture `id`, if one is registered.
pub(crate) fn lookup(id: u32) -> Option<(wgpu::TextureView, u64)> {
    REGISTRY
        .lock()
        .as_ref()?
        .get(&id)
        .map(|entry| (entry.view.clone(), entry.generation))
}

pub(crate) fn content_generation() -> u64 {
    CONTENT_GENERATION.load(Ordering::Relaxed)
}
