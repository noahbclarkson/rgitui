//! Images: the picture itself in place of "binary file", and for a changed
//! image the version before beside the version after.
//!
//! Decoding happens on a background thread from bytes the git layer has
//! already size-checked. The decoded bitmap is bounded too — a 12,000 pixel
//! wide scan is scaled down before it is kept — and both it and the texture
//! gpui uploads for it are released when the viewer moves to another file.

use std::io::Cursor;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    canvas, checkerboard, div, img, point, px, size, AnyElement, App, AvailableSpace, Bounds,
    ClickEvent, Context, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, RenderImage, ScrollHandle, SharedString, SvgRenderer, Window,
    SMOOTH_SVG_SCALE_FACTOR,
};
use image::{DynamicImage, ImageDecoder as _, ImageReader};
use rgitui_git::{FileChangeKind, FileVersion, FileVersions};
use rgitui_i18n::t;
use rgitui_theme::{ActiveTheme, Color, StyledExt};
use rgitui_ui::{Button, ButtonSize, ButtonStyle, EmptyState, Label, LabelSize, Spinner};

use crate::content::{format_bytes, FileKind, ImageKind, MAX_IMAGE_BYTES};
use crate::views::ContentState;
use crate::{error_message, key_hint, DiffViewer};

/// The most pixels a decoded image keeps. A larger one is scaled down to fit;
/// at four bytes a pixel this is 64 MiB a side.
pub const MAX_DISPLAY_PIXELS: u64 = 16_000_000;

/// The longest edge a decoded image keeps, inside every backend's texture limit.
pub const MAX_DISPLAY_EDGE: u32 = 8192;

/// The most pixels an image may declare and still be decoded at all. Decoding
/// needs the whole bitmap in memory before it can be scaled down.
pub const MAX_DECODE_PIXELS: u64 = 64_000_000;

/// Space kept clear between an image and the edge of its pane.
const PANE_PADDING: f32 = 16.0;

/// The side of one square of the transparency ground, in pixels.
const CHECKER_SIZE: f32 = 8.0;

/// How an image is scaled into its pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageZoom {
    /// Scaled down to fit the pane; never scaled up.
    #[default]
    Fit,
    /// One image pixel to one logical pixel.
    Actual,
}

/// A decoded image, ready to draw.
#[derive(Clone)]
pub(crate) struct DecodedImage {
    pub render: Arc<RenderImage>,
    /// The image's own dimensions, in its pixels.
    pub width: u32,
    pub height: u32,
    /// The bitmap kept is smaller than the image.
    pub scaled_down: bool,
    /// The file holds an animation; its first frame is what is shown.
    pub animated: bool,
    pub kind: ImageKind,
    /// Size of the encoded file.
    pub bytes: u64,
}

/// One side of an image change.
#[derive(Clone, Default)]
pub(crate) enum ImageSide {
    /// There is no image on this side.
    #[default]
    Missing,
    TooLarge {
        size: u64,
    },
    /// The bytes are there but are not a picture the viewer can decode.
    Failed {
        reason: DecodeFailure,
        size: u64,
    },
    Ready(DecodedImage),
}

/// Why bytes could not be turned into a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DecodeFailure {
    /// The image declares more pixels than the viewer will decode.
    TooManyPixels { width: u32, height: u32 },
    /// The decoder's own message.
    Decoder(SharedString),
}

impl DecodeFailure {
    fn decoder(error: impl std::fmt::Display) -> Self {
        DecodeFailure::Decoder(error.to_string().into())
    }

    /// The sentence shown under "couldn't decode".
    fn message(&self) -> SharedString {
        match self {
            DecodeFailure::TooManyPixels { width, height } => t!(
                "diff.image.too_many_pixels",
                width = *width,
                height = *height
            ),
            DecodeFailure::Decoder(message) => message.clone(),
        }
    }
}

/// Both sides of an image change.
#[derive(Clone, Default)]
pub(crate) struct ImagePair {
    pub old: ImageSide,
    pub new: ImageSide,
}

impl ImagePair {
    /// The textures held, for releasing them.
    fn renders(&self) -> impl Iterator<Item = Arc<RenderImage>> + '_ {
        [&self.old, &self.new]
            .into_iter()
            .filter_map(|side| match side {
                ImageSide::Ready(image) => Some(Arc::clone(&image.render)),
                _ => None,
            })
    }

    /// Bytes of decoded pixels held.
    #[cfg(feature = "perf")]
    pub fn decoded_bytes(&self) -> usize {
        self.renders()
            .map(|render| render.as_bytes(0).map_or(0, <[u8]>::len))
            .sum()
    }

    /// How many decoded images are held.
    #[cfg(feature = "perf")]
    pub fn decoded_count(&self) -> usize {
        self.renders().count()
    }

    fn is_empty(&self) -> bool {
        matches!(
            (&self.old, &self.new),
            (ImageSide::Missing, ImageSide::Missing)
        )
    }
}

/// The dimensions to keep for an image of `width` by `height`: its own, or
/// the largest of the same shape within [`MAX_DISPLAY_PIXELS`] and
/// [`MAX_DISPLAY_EDGE`].
pub(crate) fn display_dimensions(width: u32, height: u32) -> (u32, u32) {
    let pixels = u64::from(width) * u64::from(height);
    let mut scale = 1.0f64;
    if pixels > MAX_DISPLAY_PIXELS {
        scale = (MAX_DISPLAY_PIXELS as f64 / pixels as f64).sqrt();
    }
    let longest = width.max(height);
    if f64::from(longest) * scale > f64::from(MAX_DISPLAY_EDGE) {
        scale = f64::from(MAX_DISPLAY_EDGE) / f64::from(longest);
    }
    if scale >= 1.0 {
        return (width, height);
    }
    let scaled = |edge: u32| ((f64::from(edge) * scale).floor() as u32).max(1);
    (scaled(width), scaled(height))
}

/// The scale at which an image of `image` logical pixels fits in `pane`,
/// never above 1: small images are shown at their own size, not blown up.
pub(crate) fn fit_scale(image: (f32, f32), pane: (f32, f32)) -> f32 {
    if image.0 <= 0.0 || image.1 <= 0.0 {
        return 1.0;
    }
    (pane.0 / image.0)
        .min(pane.1 / image.1)
        .clamp(f32::MIN_POSITIVE, 1.0)
}

/// Decode `bytes` as an image. `kind` is what the file's name says; the bytes
/// themselves decide the raster format, so a PNG named `.jpg` still shows.
pub(crate) fn decode_image(
    bytes: &[u8],
    kind: ImageKind,
    svg_renderer: &SvgRenderer,
) -> Result<DecodedImage, DecodeFailure> {
    let encoded = bytes.len() as u64;
    if kind == ImageKind::Svg {
        let render = svg_renderer
            .render_single_frame(bytes, 1.0)
            .map_err(DecodeFailure::decoder)?;
        let device = render.size(0);
        // The renderer rasterises at twice the document's size for sharpness.
        let logical = |edge: i32| ((edge as f32 / SMOOTH_SVG_SCALE_FACTOR).round() as u32).max(1);
        return Ok(DecodedImage {
            width: logical(device.width.0),
            height: logical(device.height.0),
            render,
            scaled_down: false,
            animated: false,
            kind,
            bytes: encoded,
        });
    }

    let reader = || {
        ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(DecodeFailure::decoder)
    };
    let format = reader()?.format();
    let (width, height) = reader()?
        .into_dimensions()
        .map_err(DecodeFailure::decoder)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_DECODE_PIXELS {
        return Err(DecodeFailure::TooManyPixels { width, height });
    }
    let animated = match format {
        Some(image::ImageFormat::Gif) => image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
            .map(|decoder| {
                use image::AnimationDecoder as _;
                decoder.into_frames().take(2).count() > 1
            })
            .unwrap_or(false),
        Some(image::ImageFormat::WebP) => image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))
            .map(|decoder| decoder.has_animation())
            .unwrap_or(false),
        _ => false,
    };

    let mut decoder = reader()?.into_decoder().map_err(DecodeFailure::decoder)?;
    let orientation = decoder.orientation().map_err(DecodeFailure::decoder)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(DecodeFailure::decoder)?;
    image.apply_orientation(orientation);
    // Orientation can swap the edges; the oriented image is what is shown.
    let (width, height) = (image.width(), image.height());
    let (keep_width, keep_height) = display_dimensions(width, height);
    let scaled_down = (keep_width, keep_height) != (width, height);
    if scaled_down {
        image = image.resize_exact(
            keep_width,
            keep_height,
            image::imageops::FilterType::Triangle,
        );
    }
    let mut pixels = image.into_rgba8();
    // gpui's atlas takes BGRA.
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let kind = match format {
        Some(image::ImageFormat::Png) => ImageKind::Png,
        Some(image::ImageFormat::Jpeg) => ImageKind::Jpeg,
        Some(image::ImageFormat::Gif) => ImageKind::Gif,
        Some(image::ImageFormat::WebP) => ImageKind::Webp,
        Some(image::ImageFormat::Bmp) => ImageKind::Bmp,
        Some(image::ImageFormat::Ico) => ImageKind::Ico,
        _ => kind,
    };
    Ok(DecodedImage {
        render: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
        width,
        height,
        scaled_down,
        animated,
        kind,
        bytes: encoded,
    })
}

/// One side of an image change from the bytes read for it.
fn decode_side(version: &FileVersion, kind: ImageKind, svg_renderer: &SvgRenderer) -> ImageSide {
    match version {
        FileVersion::Missing | FileVersion::NotAFile => ImageSide::Missing,
        FileVersion::TooLarge { size } => ImageSide::TooLarge { size: *size },
        FileVersion::Loaded { bytes, .. } => match decode_image(bytes, kind, svg_renderer) {
            Ok(image) => ImageSide::Ready(image),
            Err(reason) => ImageSide::Failed {
                reason,
                size: bytes.len() as u64,
            },
        },
    }
}

/// The line under an image: its dimensions, format, file size and the scale
/// it is drawn at.
fn caption(image: &DecodedImage, scale: f32) -> SharedString {
    let percent = (scale * 100.0).round().max(1.0) as u32;
    let details = t!(
        "diff.image.caption",
        width = image.width,
        height = image.height,
        format = image.kind.label(),
        size = format_bytes(image.bytes),
        percent = percent
    );
    if image.animated {
        t!("diff.image.caption.first_frame", caption = details)
    } else if image.scaled_down {
        t!("diff.image.caption.reduced", caption = details)
    } else {
        details
    }
}

/// Colours the image panes draw with, read once per render.
#[derive(Clone, Copy)]
struct PaneColors {
    ground: gpui::Hsla,
    checker: gpui::Hsla,
    border: gpui::Hsla,
}

/// An image on its transparency ground, `scale` times its own size.
fn image_on_ground(
    image: &DecodedImage,
    scale: f32,
    colors: PaneColors,
    id: &'static str,
) -> gpui::Div {
    // The outline is a frame around the picture, not a border over its edge
    // pixels: a one-pixel line of a screenshot is part of what is compared.
    div()
        .flex_shrink_0()
        .border_1()
        .border_color(colors.border)
        .child(
            div()
                .relative()
                .w(px(image.width as f32 * scale))
                .h(px(image.height as f32 * scale))
                .bg(colors.ground)
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(checkerboard(colors.checker, CHECKER_SIZE)),
                )
                .child(img(Arc::clone(&image.render)).id(id).size_full()),
        )
}

fn caption_label(text: SharedString) -> gpui::Div {
    div().flex_shrink_0().max_w_full().child(
        Label::new(text)
            .size(LabelSize::XSmall)
            .color(Color::Muted)
            .truncate(),
    )
}

impl DiffViewer {
    /// Switch images between fitting the pane and their actual size.
    pub fn toggle_image_zoom(&mut self, cx: &mut Context<Self>) {
        if self.presentation() != crate::views::Presentation::Image {
            return;
        }
        self.set_image_zoom(
            match self.image_zoom {
                ImageZoom::Fit => ImageZoom::Actual,
                ImageZoom::Actual => ImageZoom::Fit,
            },
            cx,
        );
    }

    fn set_image_zoom(&mut self, zoom: ImageZoom, cx: &mut Context<Self>) {
        if self.image_zoom == zoom {
            return;
        }
        self.image_zoom = zoom;
        self.reset_image_scroll();
        self.image_pan = None;
        cx.notify();
    }

    /// Put both panes back at the top-left corner.
    fn reset_image_scroll(&mut self) {
        for handle in &self.image_scroll {
            handle.set_offset(point(px(0.), px(0.)));
        }
        self.image_scroll_seen = Default::default();
    }

    /// Decode the loaded content's images, unless that is already done.
    pub(crate) fn prepare_images(&mut self, cx: &mut Context<Self>) {
        let ContentState::Loaded(versions) = &self.content else {
            return;
        };
        if self.images_built_from == Some(self.content_version) {
            return;
        }
        let Some(FileKind::Image(kind)) = self.file_kind() else {
            return;
        };
        let versions: Arc<FileVersions> = Arc::clone(versions);
        let built_from = self.content_version;
        self.image_generation = self.image_generation.wrapping_add(1);
        let generation = self.image_generation;
        self.content_preparing = true;
        self.begin_content_work(cx);
        let svg_renderer = cx.svg_renderer();
        let decode = cx.background_executor().spawn(async move {
            ImagePair {
                old: decode_side(&versions.old, kind, &svg_renderer),
                new: decode_side(&versions.new, kind, &svg_renderer),
            }
        });
        cx.spawn(async move |this, cx: &mut gpui::AsyncApp| {
            let pair = decode.await;
            this.update(cx, |this, cx| {
                if this.image_generation != generation {
                    // Nobody will draw these; nothing was uploaded for them.
                    return;
                }
                this.release_images(cx);
                this.images = pair;
                this.images_built_from = Some(built_from);
                this.content_preparing = false;
                this.end_content_work_if_idle();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Drop the decoded images and the textures uploaded for them.
    pub(crate) fn release_images(&mut self, cx: &mut Context<Self>) {
        self.image_generation = self.image_generation.wrapping_add(1);
        self.images_built_from = None;
        self.image_pan = None;
        // The next picture starts at its own corner, not where this one was
        // left.
        self.reset_image_scroll();
        let images = std::mem::take(&mut self.images);
        release_textures(images, cx);
    }

    /// The header's Fit / 100% choice.
    pub(crate) fn render_zoom_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.image_zoom;
        let option = |id: &'static str,
                      label: SharedString,
                      tooltip: SharedString,
                      zoom: ImageZoom,
                      cx: &mut Context<Self>| {
            let selected = current == zoom;
            Button::new(id, label)
                .size(ButtonSize::Compact)
                .style(if selected {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Subtle
                })
                .selected(selected)
                .color(Color::Muted)
                .tooltip_fn(rgitui_ui::Tooltip::with_shortcut(tooltip, key_hint("z")))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.set_image_zoom(zoom, cx);
                }))
        };
        div()
            .h_flex()
            .gap_0p5()
            .child(option(
                "image-zoom-fit",
                t!("diff.image.fit"),
                t!("diff.image.fit.tooltip"),
                ImageZoom::Fit,
                cx,
            ))
            .child(option(
                "image-zoom-actual",
                t!("diff.image.actual"),
                t!("diff.image.actual.tooltip"),
                ImageZoom::Actual,
                cx,
            ))
            .into_any_element()
    }

    /// The image view: the header, then one pane or two.
    pub(crate) fn render_image_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let status = self.image_status();
        let mut container = self.render_container(cx);
        if let Some(header) = self.render_file_header(status.is_none(), cx) {
            container = container.child(header);
        }
        let body = match status {
            Some(status) => status,
            None => self.render_image_panes(cx),
        };
        container.child(body).into_any_element()
    }

    /// What the image view shows before it has an image, or `None` when it
    /// has one.
    fn image_status(&self) -> Option<AnyElement> {
        let content: AnyElement = match &self.content {
            ContentState::Failed(message) => {
                error_message(t!("diff.image.error_title"), message.clone()).into_any_element()
            }
            ContentState::Unavailable => EmptyState::new(t!("diff.file_view.unavailable.title"))
                .description(t!("diff.file_view.unavailable.description"))
                .into_any_element(),
            _ if self.images_built_from.is_some() && self.images.is_empty() => {
                EmptyState::new(t!("diff.file_view.missing.title"))
                    .description(t!("diff.file_view.missing.description"))
                    .into_any_element()
            }
            _ if self.images_built_from.is_some() || !self.images.is_empty() => return None,
            _ if self.content_indicator_visible => Spinner::new()
                .label(t!("diff.image.loading"))
                .into_any_element(),
            _ => div().into_any_element(),
        };
        Some(self.render_centered_status(content))
    }

    fn render_image_panes(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.colors();
        let pane_colors = PaneColors {
            ground: colors.surface_background,
            checker: gpui::Hsla {
                a: 0.08,
                ..colors.text
            },
            border: colors.border_variant,
        };
        let border_variant = colors.border_variant;
        let kind = self.diff.as_ref().map(|diff| diff.kind);
        let zoom = self.image_zoom;
        self.sync_image_scroll();

        // One pane for an image that exists on one side only; the label says
        // which. Two when it changed.
        let both = !matches!(self.images.old, ImageSide::Missing)
            && !matches!(self.images.new, ImageSide::Missing);
        let mut panes = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_hidden();
        if both {
            panes = panes
                .child(
                    self.render_image_pane(0, Some(t!("diff.image.before")), zoom, pane_colors, cx)
                        .border_r_1()
                        .border_color(border_variant),
                )
                .child(self.render_image_pane(
                    1,
                    Some(t!("diff.image.after")),
                    zoom,
                    pane_colors,
                    cx,
                ));
        } else {
            let (index, label) = if matches!(self.images.new, ImageSide::Missing) {
                (0, Some(t!("diff.image.deleted")))
            } else {
                let label = match kind {
                    Some(FileChangeKind::Added | FileChangeKind::Untracked) => {
                        Some(t!("diff.image.added"))
                    }
                    _ => None,
                };
                (1, label)
            };
            panes = panes.child(self.render_image_pane(index, label, zoom, pane_colors, cx));
        }
        panes.into_any_element()
    }

    /// One image with its label and caption. `index` is 0 for the old side
    /// and 1 for the new.
    fn render_image_pane(
        &self,
        index: usize,
        label: Option<SharedString>,
        zoom: ImageZoom,
        colors: PaneColors,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let side = if index == 0 {
            &self.images.old
        } else {
            &self.images.new
        };
        let (image_id, scroll_id) = if index == 0 {
            ("image-old", "image-scroll-old")
        } else {
            ("image-new", "image-scroll-new")
        };
        let mut pane = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        if let Some(label) = label {
            pane = pane.child(
                div().flex_shrink_0().px_2().pt_1p5().child(
                    Label::new(label)
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                ),
            );
        }
        let image = match side {
            ImageSide::Ready(image) => image.clone(),
            ImageSide::Missing => return pane,
            ImageSide::TooLarge { size } => {
                return pane.child(
                    self.render_centered_status(
                        EmptyState::new(t!("diff.image.too_large.title"))
                            .description(t!(
                                "diff.image.too_large.description",
                                size = format_bytes(*size),
                                limit = format_bytes(MAX_IMAGE_BYTES)
                            ))
                            .into_any_element(),
                    ),
                );
            }
            ImageSide::Failed { reason, size } => {
                return pane.child(
                    self.render_centered_status(
                        error_message(
                            t!("diff.image.undecodable.title", size = format_bytes(*size)),
                            reason.message(),
                        )
                        .into_any_element(),
                    ),
                );
            }
        };

        match zoom {
            ImageZoom::Fit => {
                // The scale depends on the pane's size, which is only known
                // once it has been laid out; the picture is built then.
                pane.child(
                    canvas(
                        move |bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App| {
                            let caption_height = 22.0;
                            let room = (
                                (f32::from(bounds.size.width) - 2.0 * PANE_PADDING).max(1.0),
                                (f32::from(bounds.size.height)
                                    - 2.0 * PANE_PADDING
                                    - caption_height)
                                    .max(1.0),
                            );
                            let scale = fit_scale((image.width as f32, image.height as f32), room);
                            let mut element = div()
                                .w(bounds.size.width)
                                .h(bounds.size.height)
                                .v_flex()
                                .items_center()
                                .justify_center()
                                .gap_1p5()
                                .p(px(PANE_PADDING))
                                .overflow_hidden()
                                .child(image_on_ground(&image, scale, colors, image_id))
                                .child(caption_label(caption(&image, scale)))
                                .into_any_element();
                            element.prepaint_as_root(
                                bounds.origin,
                                size(
                                    AvailableSpace::Definite(bounds.size.width),
                                    AvailableSpace::Definite(bounds.size.height),
                                ),
                                window,
                                cx,
                            );
                            element
                        },
                        |_, mut element: AnyElement, window: &mut Window, cx: &mut App| {
                            element.paint(window, cx);
                        },
                    )
                    .flex_1()
                    .min_h_0()
                    .w_full(),
                )
            }
            ImageZoom::Actual => {
                let handle = self.image_scroll[index].clone();
                let panning = self.image_pan.is_some();
                pane.child(
                    div()
                        .id(scroll_id)
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .flex()
                        .p(px(PANE_PADDING))
                        .overflow_scroll()
                        .track_scroll(&handle)
                        .cursor(if panning {
                            CursorStyle::ClosedHand
                        } else {
                            CursorStyle::OpenHand
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.image_pan =
                                    Some((event.position, this.image_scroll[index].offset()));
                                cx.notify();
                            }),
                        )
                        .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                            let Some((start, origin)) = this.image_pan else {
                                return;
                            };
                            if !event.dragging() {
                                this.image_pan = None;
                                cx.notify();
                                return;
                            }
                            this.image_scroll[index].set_offset(origin + (event.position - start));
                            cx.notify();
                        }))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseUpEvent, _, cx| {
                                this.image_pan = None;
                                cx.notify();
                            }),
                        )
                        // Auto margins centre a picture smaller than the pane
                        // and collapse for a larger one, which plain centring
                        // would push out of reach past the top-left corner.
                        .child(image_on_ground(&image, 1.0, colors, image_id).m_auto()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .h_flex()
                        .justify_center()
                        .px_2()
                        .pb_1p5()
                        .child(caption_label(caption(&image, 1.0))),
                )
            }
        }
    }

    /// Keep the before and after panes on the same part of the picture: when
    /// one has been scrolled since the last frame, the other follows as far
    /// as its own picture reaches.
    ///
    /// The two pictures may differ in size, so the panes do not always end on
    /// the same offset, and each is remembered separately. A pane counts as
    /// scrolled only when what it shows has moved: a handle can hold an offset
    /// past its range until the next layout pulls it back (a wheel notch or a
    /// drag at the end of the picture), and a resize can shrink the range
    /// under an offset that was inside it. Neither is the user scrolling that
    /// pane, and reading it as one would drag the other pane along.
    fn sync_image_scroll(&mut self) {
        let [old, new] = &self.image_scroll;
        let shown = [
            offset_within(old.offset(), old.max_offset()),
            offset_within(new.offset(), new.max_offset()),
        ];
        let seen = [
            offset_within(self.image_scroll_seen[0], old.max_offset()),
            offset_within(self.image_scroll_seen[1], new.max_offset()),
        ];
        if shown[0] != seen[0] {
            old.set_offset(shown[0]);
            new.set_offset(offset_within(shown[0], new.max_offset()));
        } else if shown[1] != seen[1] {
            new.set_offset(shown[1]);
            old.set_offset(offset_within(shown[1], old.max_offset()));
        }
        self.image_scroll_seen = [
            offset_within(old.offset(), old.max_offset()),
            offset_within(new.offset(), new.max_offset()),
        ];
    }
}

/// `offset` held to what a pane that can scroll `max` in each direction can
/// show. Scroll offsets run from zero down to minus the maximum.
fn offset_within(offset: Point<Pixels>, max: Point<Pixels>) -> Point<Pixels> {
    point(
        offset.x.clamp(-max.x.max(px(0.)), px(0.)),
        offset.y.clamp(-max.y.max(px(0.)), px(0.)),
    )
}

/// Remove the textures of `images` from every window's atlas.
///
/// Deferred because this can run inside a window update, during which that
/// window is out of the list `App::drop_image` walks.
pub(crate) fn release_textures(images: ImagePair, cx: &mut App) {
    release_renders(images.renders().collect(), cx);
}

/// Remove the textures of `renders` from every window's atlas, as
/// [`release_textures`] does for a pair.
pub(crate) fn release_renders(renders: Vec<Arc<RenderImage>>, cx: &mut App) {
    if renders.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for render in renders {
            cx.drop_image(render, None);
        }
    });
}

/// Two scroll handles, one per pane.
pub(crate) fn image_scroll_handles() -> [ScrollHandle; 2] {
    [ScrollHandle::new(), ScrollHandle::new()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_following_pane_stops_where_its_own_picture_ends() {
        let leader = point(px(-40.), px(-300.));
        assert_eq!(
            offset_within(leader, point(px(100.), px(500.))),
            leader,
            "within reach, the panes agree"
        );
        assert_eq!(
            offset_within(leader, point(px(0.), px(120.))),
            point(px(0.), px(-120.)),
            "a smaller picture scrolls as far as it goes"
        );
        assert_eq!(
            offset_within(point(px(10.), px(5.)), point(px(100.), px(100.))),
            point(px(0.), px(0.)),
            "never past the top-left corner"
        );
    }

    #[test]
    fn an_image_within_the_budget_keeps_its_dimensions() {
        assert_eq!(display_dimensions(1280, 800), (1280, 800));
        assert_eq!(display_dimensions(4000, 4000), (4000, 4000));
        assert_eq!(display_dimensions(1, 1), (1, 1));
    }

    #[test]
    fn an_image_over_the_pixel_budget_is_scaled_to_fit_it() {
        let (width, height) = display_dimensions(6000, 4200);
        assert!(u64::from(width) * u64::from(height) <= MAX_DISPLAY_PIXELS);
        // Same shape, to within a pixel of rounding.
        let ratio = f64::from(width) / f64::from(height);
        assert!((ratio - 6000.0 / 4200.0).abs() < 0.01);
        // And not smaller than it needs to be.
        assert!(u64::from(width) * u64::from(height) > MAX_DISPLAY_PIXELS * 9 / 10);
    }

    #[test]
    fn a_long_thin_image_is_held_to_the_edge_limit() {
        let (width, height) = display_dimensions(40_000, 100);
        assert_eq!(width, MAX_DISPLAY_EDGE);
        assert_eq!(height, 20);
        let (width, height) = display_dimensions(3, 30_000);
        assert_eq!(height, MAX_DISPLAY_EDGE);
        assert_eq!(width, 1, "an edge never rounds down to nothing");
    }

    #[test]
    fn fitting_scales_down_but_never_up() {
        assert_eq!(fit_scale((100.0, 50.0), (400.0, 400.0)), 1.0);
        assert_eq!(fit_scale((800.0, 400.0), (400.0, 400.0)), 0.5);
        assert_eq!(fit_scale((400.0, 800.0), (400.0, 400.0)), 0.5);
        assert!(fit_scale((400.0, 800.0), (0.0, 0.0)) > 0.0);
        assert_eq!(fit_scale((0.0, 0.0), (400.0, 400.0)), 1.0);
    }

    fn png(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(pixel));
        let mut bytes = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode");
        bytes
    }

    fn renderer() -> SvgRenderer {
        SvgRenderer::new(Arc::new(()))
    }

    #[test]
    fn a_png_decodes_to_bgra_at_its_own_size() {
        let bytes = png(3, 2, [10, 20, 30, 128]);
        let image = decode_image(&bytes, ImageKind::Png, &renderer()).expect("decode");
        assert_eq!((image.width, image.height), (3, 2));
        assert!(!image.scaled_down);
        assert!(!image.animated);
        assert_eq!(image.bytes, bytes.len() as u64);
        let pixels = image.render.as_bytes(0).expect("frame");
        assert_eq!(&pixels[..4], &[30, 20, 10, 128], "red and blue are swapped");
    }

    #[test]
    fn the_bytes_decide_the_format_not_the_name() {
        let bytes = png(1, 1, [0, 0, 0, 255]);
        let image = decode_image(&bytes, ImageKind::Jpeg, &renderer()).expect("decode");
        assert_eq!(image.kind, ImageKind::Png);
    }

    #[test]
    fn bytes_that_are_not_an_image_fail_with_a_message() {
        let error = decode_image(b"not an image at all", ImageKind::Png, &renderer())
            .err()
            .expect("should fail");
        assert!(matches!(error, DecodeFailure::Decoder(message) if !message.is_empty()));
        let side = decode_side(
            &FileVersion::Loaded {
                bytes: b"nope".to_vec(),
                binary: false,
            },
            ImageKind::Png,
            &renderer(),
        );
        assert!(matches!(side, ImageSide::Failed { size: 4, .. }));
    }

    #[test]
    fn an_svg_reports_its_document_size() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="30"><rect width="40" height="30" fill="red"/></svg>"#;
        let image = decode_image(svg, ImageKind::Svg, &renderer()).expect("decode");
        assert_eq!((image.width, image.height), (40, 30));
    }

    #[test]
    fn sides_follow_what_was_read() {
        assert!(matches!(
            decode_side(&FileVersion::Missing, ImageKind::Png, &renderer()),
            ImageSide::Missing
        ));
        assert!(matches!(
            decode_side(
                &FileVersion::TooLarge { size: 7 },
                ImageKind::Png,
                &renderer()
            ),
            ImageSide::TooLarge { size: 7 }
        ));
        let pair = ImagePair::default();
        assert!(pair.is_empty());
        assert_eq!(pair.renders().count(), 0);
    }
}
