//! Hands the pixels of a decoded image preview to GPUI.

use std::sync::Arc;

use crate::app::files::preview::DecodedImagePixels;

/// The step from decoded pixels to an image the window can draw.
pub trait IntoRenderImage {
    /// Wraps these BGRA pixels into a GPU-uploadable [`gpui::RenderImage`].
    #[must_use]
    fn into_render_image(self) -> Arc<gpui::RenderImage>;
}

impl IntoRenderImage for DecodedImagePixels {
    fn into_render_image(self) -> Arc<gpui::RenderImage> {
        Arc::new(gpui::RenderImage::from_bgra(
            gpui::size(
                gpui::DevicePixels(i32::try_from(self.width).unwrap_or(i32::MAX)),
                gpui::DevicePixels(i32::try_from(self.height).unwrap_or(i32::MAX)),
            ),
            self.bgra,
        ))
    }
}
