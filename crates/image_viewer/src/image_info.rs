use gpui::{AnyElement, App, IntoElement, ParentElement, SharedString, Styled, div};
use project::image_store::{ImageFormat, ImageMetadata, RasterImageFormat};
use settings::Settings;
use ui::{Tooltip, prelude::*};
use util::size::format_file_size;

use crate::{ImageFileSizeUnit, ImageViewerSettings};

fn format_name(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Svg => "SVG",
        ImageFormat::Raster(format) => match format {
            RasterImageFormat::Png => "PNG",
            RasterImageFormat::Jpeg => "JPEG",
            RasterImageFormat::Gif => "GIF",
            RasterImageFormat::WebP => "WebP",
            RasterImageFormat::Tiff => "TIFF",
            RasterImageFormat::Bmp => "BMP",
            RasterImageFormat::Ico => "ICO",
            RasterImageFormat::Avif => "Avif",
            _ => "Unknown",
        },
    }
}

struct ImageDetails {
    dimensions: SharedString,
    file_size: SharedString,
    format: SharedString,
    colors: Option<SharedString>,
}

impl ImageDetails {
    fn new(metadata: &ImageMetadata, unit: ImageFileSizeUnit) -> Self {
        let use_decimal = matches!(unit, ImageFileSizeUnit::Decimal);
        Self {
            dimensions: format!("{} × {}", metadata.width, metadata.height).into(),
            file_size: format_file_size(metadata.file_size, use_decimal).into(),
            format: format_name(metadata.format).into(),
            colors: metadata.colors.map(|colors| {
                format!(
                    "{} channels, {} bits per pixel",
                    colors.channels,
                    colors.bits_per_pixel()
                )
                .into()
            }),
        }
    }

    fn summary(&self) -> String {
        format!("{} · {}", self.dimensions, self.file_size)
    }

    fn rows(&self) -> Vec<(&'static str, SharedString)> {
        [
            ("Dimensions", Some(self.dimensions.clone())),
            ("File size", Some(self.file_size.clone())),
            ("Format", Some(self.format.clone())),
            ("Colors", self.colors.clone()),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some((name, value?)))
        .collect()
    }
}

/// The dimensions and the size of the file. Pointing at them shows everything else.
pub(crate) fn render_image_details(metadata: &ImageMetadata, cx: &App) -> AnyElement {
    let details = ImageDetails::new(metadata, ImageViewerSettings::get_global(cx).unit);
    let hover_background = cx.theme().colors().element_hover;
    div()
        .id("image-details")
        .debug_selector(|| "image-details".into())
        .min_w_0()
        .px_1p5()
        .rounded_sm()
        .hover(move |style| style.bg(hover_background))
        .child(
            Label::new(details.summary())
                .size(LabelSize::Small)
                .color(Color::Muted)
                .truncate(),
        )
        .tooltip(Tooltip::element(move |_, _| {
            h_flex()
                .gap_4()
                .child(
                    v_flex().gap_1().children(
                        details
                            .rows()
                            .into_iter()
                            .map(|(name, _)| Label::new(name).color(Color::Muted)),
                    ),
                )
                .child(
                    v_flex().gap_1().children(
                        details
                            .rows()
                            .into_iter()
                            .map(|(_, value)| Label::new(value)),
                    ),
                )
                .into_any_element()
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use project::image_store::ImageColorInfo;

    #[test]
    fn test_details() {
        let mut metadata = ImageMetadata {
            width: 998,
            height: 268,
            file_size: 30_822,
            colors: Some(ImageColorInfo {
                channels: 4,
                bits_per_channel: 8,
            }),
            format: ImageFormat::Raster(RasterImageFormat::Png),
        };
        let details = ImageDetails::new(&metadata, ImageFileSizeUnit::Binary);
        assert_eq!(details.summary(), "998 × 268 · 30.1KiB");
        assert_eq!(
            details.rows(),
            [
                ("Dimensions", "998 × 268".into()),
                ("File size", "30.1KiB".into()),
                ("Format", "PNG".into()),
                ("Colors", "4 channels, 32 bits per pixel".into()),
            ]
        );

        metadata.colors = None;
        let details = ImageDetails::new(&metadata, ImageFileSizeUnit::Decimal);
        assert_eq!(details.summary(), "998 × 268 · 30.8KB");
        assert_eq!(details.rows().len(), 3);
    }
}
