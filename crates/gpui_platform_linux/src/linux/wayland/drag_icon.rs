use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, FromRawFd as _};

use anyhow::{Context as _, Result};
use gpui::DragImage;
use wayland_client::Proxy as _;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_shm,
    wl_surface::{REQ_DAMAGE_BUFFER_SINCE, REQ_OFFSET_SINCE, WlSurface},
};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;

use super::client::Globals;

/// The surface that goes along with the pointer in a drag.
pub(super) struct DragIcon {
    surface: WlSurface,
    viewport: Option<WpViewport>,
    buffer: Option<WlBuffer>,
    /// Where in it the pointer is, which the compositor is told in steps.
    grip: (i32, i32),
}

impl DragIcon {
    pub(super) fn new(globals: &Globals) -> Self {
        let surface = globals.compositor.create_surface(&globals.qh, ());
        let viewport = globals
            .viewporter
            .as_ref()
            .map(|viewporter| viewporter.get_viewport(&surface, &globals.qh, ()));
        Self {
            surface,
            viewport,
            buffer: None,
            grip: (0, 0),
        }
    }

    pub(super) fn surface(&self) -> &WlSurface {
        &self.surface
    }

    pub(super) fn show(&mut self, globals: &Globals, image: Option<&DragImage>) -> Result<()> {
        let Some(image) = image else {
            // One clear pixel: without a buffer the surface could lose its
            // place at the pointer.
            return self.put(globals, &[0; 4], (1, 1), (1, 1), self.grip);
        };
        let pixels = image.image.as_bytes(0).context("a drag's image is empty")?;
        let sides = image.image.size(0);
        let round = |side: gpui::Pixels| f32::from(side).round() as i32;
        self.put(
            globals,
            &premultiplied(pixels),
            (sides.width.0, sides.height.0),
            (
                round(image.size.width).max(1),
                round(image.size.height).max(1),
            ),
            (round(image.grip.x), round(image.grip.y)),
        )
    }

    fn put(
        &mut self,
        globals: &Globals,
        pixels: &[u8],
        (width, height): (i32, i32),
        shown: (i32, i32),
        grip: (i32, i32),
    ) -> Result<()> {
        let file = shared_memory(pixels).context("a drag's image")?;
        let length = i32::try_from(pixels.len())?;
        let pool = globals
            .shm
            .create_pool(file.as_fd(), length, &globals.qh, ());
        let format = wl_shm::Format::Argb8888;
        let buffer = pool.create_buffer(0, width, height, width * 4, format, &globals.qh, ());
        pool.destroy();

        // From version 5 on, `attach` takes no offset.
        let moved = (self.grip.0 - grip.0, self.grip.1 - grip.1);
        if self.surface.version() >= REQ_OFFSET_SINCE {
            self.surface.attach(Some(&buffer), 0, 0);
            self.surface.offset(moved.0, moved.1);
        } else {
            self.surface.attach(Some(&buffer), moved.0, moved.1);
        }
        self.grip = grip;
        if let Some(viewport) = &self.viewport {
            viewport.set_destination(shown.0, shown.1);
        }
        if self.surface.version() >= REQ_DAMAGE_BUFFER_SINCE {
            self.surface.damage_buffer(0, 0, width, height);
        } else {
            self.surface.damage(0, 0, i32::MAX, i32::MAX);
        }
        self.surface.commit();
        if let Some(old) = self.buffer.replace(buffer) {
            old.destroy();
        }
        Ok(())
    }
}

impl Drop for DragIcon {
    fn drop(&mut self) {
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.surface.destroy();
        if let Some(buffer) = &self.buffer {
            buffer.destroy();
        }
    }
}

/// Straight BGRA, as an image has it, as Wayland wants it.
fn premultiplied(pixels: &[u8]) -> Vec<u8> {
    let mut pixels = pixels.to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            *channel = ((u16::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    pixels
}

fn shared_memory(bytes: &[u8]) -> io::Result<File> {
    // SAFETY: the name is a valid C string, which the call copies.
    let fd = unsafe { libc::memfd_create(c"gpui-drag".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor is new, open and no one else's.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(bytes)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[test]
    fn colors_are_multiplied_with_their_alpha() {
        let pixels = [255, 128, 0, 255, 255, 128, 0, 128, 255, 255, 255, 0];
        let multiplied = [255, 128, 0, 255, 128, 64, 0, 128, 0, 0, 0, 0];
        assert_eq!(super::premultiplied(&pixels), multiplied);
    }
}
