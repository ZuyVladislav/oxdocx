//! Embedded pictures and painted DrawingML shapes.
use super::{
    A_NS, Box2, R_NS, attr_ns, bounds, child_ns, desc_ns, geometry, is_ns, paint, preset,
    resolve_zip_target, rotation, svg,
};
use crate::styles::Theme;
use crate::xml_util::{PIC_NS, WPC_NS, WPG_NS, WPS_NS};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ColorType, ImageDecoder, ImageEncoder, ImageFormat};
use roxmltree::{Document, Node};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::Write;
use std::io::{Cursor, Read};

mod tiles;
pub(crate) mod word_shape;

pub(super) struct Images<'a> {
    pub part: &'a str,
    pub rels: &'a HashMap<String, String>,
    pub parts: &'a HashMap<String, Vec<u8>>,
}

const MAX_BUFFERED_RASTER_BYTES: u64 = 128 * 1024 * 1024;

fn raster_limit((width, height): (u32, u32), side_pt: f64) -> Option<u32> {
    let side = width.max(height);
    let pixels = u64::from(width) * u64::from(height);
    let oversized = side > 4096 || pixels > 16_000_000;
    let large = side > 2048 || pixels > 4_000_000;
    let desired = (side_pt * 6.0).ceil().max(512.0);
    let limit = desired.min(2048.0) as u32;
    // Keep page-sized rasters already within the target density unless they
    // exceed the absolute source size budget.
    (width > 0 && height > 0 && side > limit && (oversized || (large && f64::from(side) > desired)))
        .then_some(limit)
}

fn bitmap_source(bytes: &[u8], side_pt: Option<f64>) -> Option<(&'static str, Cow<'_, [u8]>)> {
    let format = match image::guess_format(bytes) {
        Ok(format) => format,
        Err(_) => {
            // Pictures inside the backdrop or a shape fill use this SVG
            // renderer, so they bypass the standalone picture extraction.
            let vector = match bytes.get(..4) {
                Some([1, 0, 0, 0]) if bytes.get(40..44) == Some(b" EMF") => {
                    crate::wmf::emf_to_svg(bytes)
                }
                Some([0xd7, 0xcd, 0xc6, 0x9a] | [1 | 2, 0, 9, 0]) => crate::wmf::wmf_to_svg(bytes),
                _ => return None,
            };
            return vector
                .map(|svg| ("svg", Cow::Owned(svg)))
                .or_else(|| crate::wmf::wmf_emf_to_png(bytes).map(|png| ("png", Cow::Owned(png))));
        }
    };
    if let Some(side_pt) = side_pt {
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(MAX_BUFFERED_RASTER_BYTES);
        let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
        reader.limits(limits.clone());
        if let Ok(decoder) = reader.into_decoder()
            && let Some(max_side) = raster_limit(decoder.dimensions(), side_pt)
        {
            let (kind, resized) = resize_bitmap(bytes, format, decoder, limits, max_side)?;
            return Some((kind, Cow::Owned(resized)));
        }
    }

    match format {
        ImageFormat::Png => Some(("png", Cow::Borrowed(bytes))),
        ImageFormat::Jpeg => Some(("jpeg", Cow::Borrowed(bytes))),
        ImageFormat::Gif => Some(("gif", Cow::Borrowed(bytes))),
        _ => {
            let mut png = Cursor::new(Vec::new());
            image::load_from_memory_with_format(bytes, format)
                .ok()?
                .write_to(&mut png, ImageFormat::Png)
                .ok()?;
            Some(("png", Cow::Owned(png.into_inner())))
        }
    }
}

fn resize_bitmap(
    bytes: &[u8],
    format: ImageFormat,
    mut decoder: impl ImageDecoder,
    mut limits: image::Limits,
    max_side: u32,
) -> Option<(&'static str, Vec<u8>)> {
    let source = decoder.dimensions();
    let longest = u64::from(source.0.max(source.1));
    let scale =
        |side| ((u64::from(side) * u64::from(max_side) + longest / 2) / longest).max(1) as u32;
    let target = (scale(source.0), scale(source.1));
    let color = decoder.color_type();
    let profile = decoder.icc_profile().ok().flatten();
    if format == ImageFormat::Png
        && let Some(pixels) = downscale_png(bytes, source, target, color)
    {
        return encode_png(&pixels, target, color, profile).map(|png| ("png", png));
    }

    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    let bitmap = image::DynamicImage::from_decoder(decoder)
        .ok()?
        .thumbnail_exact(target.0, target.1);
    if format == ImageFormat::Jpeg {
        let mut jpeg = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95);
        if let Some(profile) = profile {
            encoder.set_icc_profile(profile).ok()?;
        }
        encoder.encode_image(&bitmap).ok()?;
        return Some(("jpeg", jpeg));
    }

    encode_png(bitmap.as_bytes(), target, bitmap.color(), profile).map(|png| ("png", png))
}

fn encode_png(
    pixels: &[u8],
    (width, height): (u32, u32),
    color: ColorType,
    profile: Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    let mut png = Vec::new();
    let mut encoder = image::codecs::png::PngEncoder::new(&mut png);
    if let Some(profile) = profile {
        encoder.set_icc_profile(profile).ok()?;
    }
    encoder
        .write_image(pixels, width, height, color.into())
        .ok()?;
    Some(png)
}

fn downscale_png(
    bytes: &[u8],
    source: (u32, u32),
    target: (u32, u32),
    color: ColorType,
) -> Option<Vec<u8>> {
    // The decoded color type differs from the IHDR layout when tRNS adds alpha.
    // The buffered decoder handles that expansion, palettes, and interlacing.
    match (bytes.get(24..29)?, color) {
        ([8, 0, 0, 0, 0], ColorType::L8) => downscale_png_rows::<1>(bytes, source, target),
        ([8, 4, 0, 0, 0], ColorType::La8) => downscale_png_rows::<2>(bytes, source, target),
        ([8, 2, 0, 0, 0], ColorType::Rgb8) => downscale_png_rows::<3>(bytes, source, target),
        ([8, 6, 0, 0, 0], ColorType::Rgba8) => downscale_png_rows::<4>(bytes, source, target),
        _ => None,
    }
}

fn png_chunk<'a>(input: &mut &'a [u8]) -> Option<(&'a [u8; 4], &'a [u8])> {
    let len = u32::from_be_bytes(input.get(..4)?.try_into().ok()?) as usize;
    let (chunk, remaining) = input.split_at_checked(len.checked_add(12)?)?;
    *input = remaining;
    Some((chunk[4..8].try_into().ok()?, &chunk[8..8 + len]))
}

struct PngIdat<'a> {
    chunks: &'a [u8],
    payload: &'a [u8],
}

impl Read for PngIdat<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.payload.is_empty() && !buf.is_empty() {
            let Some((b"IDAT", payload)) = png_chunk(&mut self.chunks) else {
                self.chunks = &[];
                return Ok(0);
            };
            self.payload = payload;
        }
        self.payload.read(buf)
    }
}

fn unfilter_png_row<const CHANNELS: usize>(filter: u8, row: &mut [u8], prev: &[u8]) -> Option<()> {
    match filter {
        0 => {}
        1 => {
            for i in CHANNELS..row.len() {
                row[i] = row[i].wrapping_add(row[i - CHANNELS]);
            }
        }
        2 => {
            for (byte, up) in row.iter_mut().zip(prev) {
                *byte = byte.wrapping_add(*up);
            }
        }
        3 | 4 => {
            let mut left = [0; CHANNELS];
            let mut upper_left = [0; CHANNELS];
            for (pixel, up) in row
                .as_chunks_mut::<CHANNELS>()
                .0
                .iter_mut()
                .zip(prev.as_chunks::<CHANNELS>().0)
            {
                for i in 0..CHANNELS {
                    let (a, b, c) = (
                        i32::from(left[i]),
                        i32::from(up[i]),
                        i32::from(upper_left[i]),
                    );
                    let predictor = if filter == 3 {
                        (a + b) / 2
                    } else {
                        let (da, db, dc) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
                        if da <= db && da <= dc {
                            a
                        } else if db <= dc {
                            b
                        } else {
                            c
                        }
                    };
                    pixel[i] = pixel[i].wrapping_add(predictor as u8);
                }
                left = *pixel;
                upper_left = *up;
            }
        }
        _ => return None,
    }
    Some(())
}

fn downscale_png_rows<const CHANNELS: usize>(
    bytes: &[u8],
    (width, height): (u32, u32),
    (out_w, out_h): (u32, u32),
) -> Option<Vec<u8>> {
    let row_bytes = (width as usize).checked_mul(CHANNELS)?;
    if row_bytes > 1024 * 1024 || u64::from(width) * u64::from(height) > 512_000_000 {
        return None;
    }

    let mut chunks = bytes.get(8..)?;
    let idat = loop {
        let start = chunks;
        if png_chunk(&mut chunks)?.0 == b"IDAT" {
            break start;
        }
    };
    let mut chunks = idat;
    let mut size = 0usize;
    let mut trailer = [0; 4];
    while let Some((b"IDAT", payload)) = png_chunk(&mut chunks) {
        size = size.checked_add(payload.len())?;
        let tail = &payload[payload.len().saturating_sub(4)..];
        trailer.rotate_left(tail.len());
        trailer[4 - tail.len()..].copy_from_slice(tail);
    }
    let compressed = u32::try_from(size.checked_sub(6)?).ok()?;
    let expected = u32::try_from((row_bytes as u64 + 1) * u64::from(height)).ok()?;
    let mut data = PngIdat {
        chunks: idat,
        payload: &[],
    };
    let mut zlib = [0; 2];
    data.read_exact(&mut zlib).ok()?;
    if zlib[0] & 0x8f != 8 || zlib[1] & 0x20 != 0 || u16::from_be_bytes(zlib) % 31 != 0 {
        return None;
    }

    // The existing ZIP reader can inflate the raw DEFLATE stream in IDAT.
    // Expose it as a local entry and check the zlib checksum over the scanlines.
    let mut header = [0; 31];
    header[..4].copy_from_slice(b"PK\x03\x04");
    header[4] = 20;
    header[8] = 8;
    header[18..22].copy_from_slice(&compressed.to_le_bytes());
    header[22..26].copy_from_slice(&expected.to_le_bytes());
    header[26] = 1;
    header[30] = b'i';
    let mut stream = header.as_slice().chain(data);
    let options = zip::ZipReadOptions::default().ignore_crc32(true);
    let mut inflate =
        zip::read::read_zipfile_from_stream_with_options(&mut stream, options).ok()??;

    let out_width = out_w as usize;
    let edges: Vec<_> = (0..=out_width)
        .map(|x| x * width as usize / out_width)
        .collect();
    let mut row = vec![0; row_bytes + 1];
    let mut prev = vec![0; row_bytes + 1];
    let mut sums = vec![[0u64; CHANNELS]; out_width];
    let mut pixels = vec![0; out_width * out_h as usize * CHANNELS];
    let (mut a, mut b) = (1u32, 0u32);
    let mut top = 0;
    let has_alpha = matches!(CHANNELS, 2 | 4);

    for (y, dest) in pixels.chunks_exact_mut(out_width * CHANNELS).enumerate() {
        let bottom = (y as u64 + 1) * u64::from(height) / u64::from(out_h);
        sums.fill([0; CHANNELS]);
        for _ in top..bottom {
            inflate.read_exact(&mut row).ok()?;
            for chunk in row.chunks(5552) {
                for &sample in chunk {
                    a += u32::from(sample);
                    b += a;
                }
                a %= 65521;
                b %= 65521;
            }
            unfilter_png_row::<CHANNELS>(row[0], &mut row[1..], &prev[1..])?;
            for (edge, sum) in edges.windows(2).zip(&mut sums) {
                let samples = &row[1 + edge[0] * CHANNELS..1 + edge[1] * CHANNELS];
                for pixel in samples.as_chunks::<CHANNELS>().0 {
                    if has_alpha {
                        let alpha = u64::from(pixel[CHANNELS - 1]);
                        sum[CHANNELS - 1] += alpha;
                        for i in 0..CHANNELS - 1 {
                            sum[i] += u64::from(pixel[i]) * alpha;
                        }
                    } else {
                        for (total, sample) in sum.iter_mut().zip(pixel) {
                            *total += u64::from(*sample);
                        }
                    }
                }
            }
            std::mem::swap(&mut row, &mut prev);
        }
        for ((edge, sum), pixel) in edges
            .windows(2)
            .zip(&sums)
            .zip(dest.as_chunks_mut::<CHANNELS>().0)
        {
            let count = (edge[1] - edge[0]) as u64 * (bottom - top);
            if has_alpha {
                // Weight colors by coverage so fully transparent colors cannot bleed.
                let alpha = sum[CHANNELS - 1];
                pixel[CHANNELS - 1] = ((alpha + count / 2) / count) as u8;
                if alpha > 0 {
                    for i in 0..CHANNELS - 1 {
                        pixel[i] = ((sum[i] + alpha / 2) / alpha) as u8;
                    }
                }
            } else {
                for (sample, total) in pixel.iter_mut().zip(sum) {
                    *sample = ((total + count / 2) / count) as u8;
                }
            }
        }
        top = bottom;
    }
    if inflate.read(&mut [0]).ok()? != 0 || (b << 16 | a) != u32::from_be_bytes(trailer) {
        return None;
    }
    Some(pixels)
}

fn fraction(value: &str) -> Option<f64> {
    let (raw, denominator) = value
        .strip_suffix('%')
        .map_or((value, 100_000.0), |v| (v, 100.0));
    let number = raw.parse::<f64>().ok()? / denominator;
    number.is_finite().then_some(number)
}

fn inset(b: Box2, node: Option<Node>) -> Box2 {
    let [l, t, r, bottom] = ["l", "t", "r", "b"].map(|edge| {
        node.and_then(|n| n.attribute(edge))
            .and_then(fraction)
            .unwrap_or(0.0)
    });
    Box2 {
        x: b.x + b.w * l,
        y: b.y + b.h * t,
        w: b.w * (1.0 - l - r),
        h: b.h * (1.0 - t - bottom),
    }
}

pub(super) fn bitmap(out: &mut String, fill: Node, b: Box2, images: &Images<'_>) -> Option<()> {
    let blip = child_ns(fill, A_NS, "blip")?;
    let source_bytes = ["embed", "link"].into_iter().find_map(|attribute| {
        let target = images.rels.get(attr_ns(blip, R_NS, attribute)?)?;
        images.parts.get(&resolve_zip_target(images.part, target))
    })?;
    let unit = Box2 {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    let source = inset(unit, child_ns(fill, A_NS, "srcRect"));
    let stretch = child_ns(fill, A_NS, "stretch");
    let dst = inset(b, stretch.and_then(|n| child_ns(n, A_NS, "fillRect")));
    if source.w <= 0.0 || source.h <= 0.0 || dst.w <= 0.0 || dst.h <= 0.0 {
        return None;
    }
    let width = dst.w / source.w;
    let height = dst.h / source.h;
    let tile = child_ns(fill, A_NS, "tile");
    // Use the full image extent so cropping does not lower visible detail.
    let side_pt = tile.is_none().then_some(width.max(height));
    let (kind, bytes) = bitmap_source(source_bytes, side_pt)?;
    let mime = if kind == "svg" { "svg+xml" } else { kind };
    let opacity = child_ns(blip, A_NS, "alphaModFix")
        .and_then(|n| n.attribute("amt"))
        .and_then(fraction)
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    let href = format!("data:image/{mime};base64,{}", STANDARD.encode(&bytes));
    if let Some(tile) = tile
        && let Some(svg) = tiles::paint(
            tile,
            fill.attribute("dpi").and_then(|v| v.parse().ok()),
            &bytes,
            &href,
            source,
            dst,
            opacity,
        )
    {
        out.push_str(&svg);
        return Some(());
    }
    let _ = write!(
        out,
        r#"<svg x="{:.4}" y="{:.4}" width="{:.4}" height="{:.4}" overflow="hidden"><image x="{:.4}" y="{:.4}" width="{width:.4}" height="{height:.4}" opacity="{opacity:.5}" preserveAspectRatio="none" href="{href}"/></svg>"#,
        dst.x,
        dst.y,
        dst.w,
        dst.h,
        -source.x * width,
        -source.y * height
    );
    Some(())
}

pub(super) fn outline_geometry(
    out: &mut String,
    shape: Node,
    b: Box2,
    fill: &paint::Fill,
    line: &paint::Outline,
) {
    let drawn =
        child_ns(shape, A_NS, "custGeom").is_some_and(|g| geometry::custom(out, g, b, fill, line));
    if !drawn {
        let attributes = format!("{} {}", fill.attr("fill"), line.svg());
        preset(
            out,
            b,
            child_ns(shape, A_NS, "prstGeom"),
            &attributes,
            line,
            child_ns(shape, A_NS, "ln"),
        );
    }
}

pub(super) fn picture_geometry(
    styles: &mut paint::Styles<'_, '_>,
    shape: Node,
    fill: Node,
    b: Box2,
    outline: &paint::Outline,
    images: &Images<'_>,
) -> Option<String> {
    let mut picture = String::new();
    bitmap(&mut picture, fill, b, images)?;
    let no_stroke = paint::Outline {
        fill: paint::Fill::None,
        width: 0.0,
        extra: String::new(),
    };
    let mask = paint::Fill::Solid(paint::Color::BLACK);
    let mut contour = String::new();
    outline_geometry(&mut contour, shape, b, &mask, &no_stroke);
    let id = styles.id();
    let _ = write!(
        styles.defs,
        r#"<clipPath id="picture{id}">{contour}</clipPath>"#
    );
    let mut svg = format!(r#"<g clip-path="url(#picture{id})">{picture}</g>"#);
    if !matches!(outline.fill, paint::Fill::None) {
        outline_geometry(&mut svg, shape, b, &paint::Fill::None, outline);
    }
    Some(svg)
}

fn supported_shape(node: Node) -> bool {
    is_ns(node, WPS_NS, "wsp") || is_ns(node, PIC_NS, "pic")
}

pub(crate) fn is_group(node: Node) -> bool {
    is_ns(node, WPG_NS, "wgp") || is_ns(node, WPG_NS, "grpSp") || is_ns(node, WPC_NS, "wpc")
}

pub(crate) fn graphic<'a, 'input>(anchor: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let data = child_ns(child_ns(anchor, A_NS, "graphic")?, A_NS, "graphicData")?;
    data.children()
        .find(|n| supported_shape(*n) || is_group(*n))
}

fn properties<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    child_ns(node, node.tag_name().namespace()?, "spPr")
}

pub(crate) fn has_backdrop_shape(node: Node) -> bool {
    // Text boxes with content and outline-only frames keep their furniture
    // path. Word templates also use empty text boxes as painted panels.
    use crate::xml_util::{W_NS, iter_text};
    if node.descendants().any(|n| {
        is_ns(n, W_NS, "txbxContent")
            && (!iter_text(n).trim().is_empty() || desc_ns(n, W_NS, "drawing").is_some())
    }) {
        return false;
    }
    if supported_shape(node) {
        let Some(sp) = properties(node) else {
            return false;
        };
        return is_ns(node, PIC_NS, "pic")
            || ["solidFill", "gradFill", "blipFill", "pattFill"]
                .into_iter()
                .any(|key| child_ns(sp, A_NS, key).is_some())
            || (child_ns(sp, A_NS, "noFill").is_none()
                && child_ns(node, WPS_NS, "style").is_some());
    }
    is_group(node)
        && node
            .descendants()
            .any(|n| supported_shape(n) && has_backdrop_shape(n))
}

fn draw<'a, 'input>(
    out: &mut String,
    node: Node<'a, 'input>,
    viewport: Box2,
    root: bool,
    images: &Images<'_>,
    styles: &mut paint::Styles<'a, 'input>,
    depth: u16,
) {
    if depth >= 64 {
        return;
    }
    if is_group(node) {
        let xfrm = node
            .children()
            .find(|n| n.tag_name().name() == "grpSpPr")
            .and_then(|n| child_ns(n, A_NS, "xfrm"));
        let dst = if root {
            viewport
        } else {
            xfrm.and_then(|transform| bounds(transform, "off", "ext"))
                .unwrap_or(viewport)
        };
        let src = xfrm
            .and_then(|transform| bounds(transform, "chOff", "chExt"))
            .unwrap_or(dst);
        if src.w <= 0.0 || src.h <= 0.0 {
            return;
        }
        let rotate = xfrm.map_or_else(String::new, |n| rotation(n, dst));
        let _ = write!(
            out,
            r#"<g transform="{rotate} translate({:.4} {:.4}) scale({:.7} {:.7}) translate({:.4} {:.4})">"#,
            dst.x,
            dst.y,
            dst.w / src.w,
            dst.h / src.h,
            -src.x,
            -src.y
        );
        for child in node.children() {
            draw(out, child, src, false, images, styles, depth + 1);
        }
        out.push_str("</g>");
    } else if supported_shape(node)
        && let Some(sp) = properties(node)
    {
        let transform = child_ns(sp, A_NS, "xfrm");
        if !root && transform.is_none() {
            return;
        }
        let xfrm = transform.unwrap_or(sp);
        let b = if root {
            viewport
        } else {
            bounds(xfrm, "off", "ext").unwrap_or(viewport)
        };
        let style = node
            .tag_name()
            .namespace()
            .and_then(|ns| child_ns(node, ns, "style"));
        let reference = |key| style.and_then(|n| child_ns(n, A_NS, key));
        let line = styles.outline(child_ns(sp, A_NS, "ln"), reference("lnRef"), b, xfrm);
        let picture = child_ns(sp, A_NS, "blipFill").or_else(|| child_ns(node, PIC_NS, "blipFill"));
        let mut path = picture
            .and_then(|image| picture_geometry(styles, sp, image, b, &line, images))
            .unwrap_or_default();
        if path.is_empty() {
            let fill = styles.fill(sp, reference("fillRef"), b, xfrm);
            outline_geometry(&mut path, sp, b, &fill, &line);
        }
        let transform = rotation(xfrm, b);
        if !transform.is_empty() {
            let _ = write!(out, r#"<g transform="{transform}">"#);
        }
        styles.effects(out, sp, reference("effectRef"), b, xfrm, line.width, &path);
        if !transform.is_empty() {
            out.push_str("</g>");
        }
    }
}

pub(crate) fn render_backdrop(
    graphic: Node,
    part: &str,
    rels: &HashMap<String, String>,
    parts: &HashMap<String, Vec<u8>>,
    theme: &Theme,
    width: f64,
    height: f64,
) -> Option<String> {
    let viewport = Box2 {
        x: 0.0,
        y: 0.0,
        w: width,
        h: height,
    };
    let format = crate::styles::theme_part(parts)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|s| Document::parse(s).ok());
    let format = format
        .as_ref()
        .and_then(|d| desc_ns(d.root_element(), A_NS, "fmtScheme"));
    let images = Images { part, rels, parts };
    let mut styles = paint::Styles::new(theme, format);
    let mut contents = String::new();
    draw(
        &mut contents,
        graphic,
        viewport,
        true,
        &images,
        &mut styles,
        0,
    );
    (!contents.is_empty()).then(|| {
        if !styles.defs.is_empty() {
            contents = format!("<defs>{}</defs>{contents}", styles.defs);
        }
        svg(width, height, viewport, contents)
    })
}


// Keep the line width in page points while mapping each custom path from
// its group's child coordinate system into the outer drawing frame.
pub(crate) fn render_grouped_rules(
    group: Node,
    theme: &Theme,
    width: f64,
    height: f64,
    parts: &HashMap<String, Vec<u8>>,
) -> Option<(String, f64)> {
    let frame = Box2 { x: 0.0, y: 0.0, w: width, h: height };
    let format = crate::styles::theme_part(parts)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|xml| Document::parse(xml).ok());
    let format = format.as_ref().and_then(|doc| desc_ns(doc.root_element(), A_NS, "fmtScheme"));
    let mut styles = paint::Styles::new(theme, format);
    let mut paths = String::new();
    let mut padding = 0.0;
    draw_grouped_rules(group, frame, &mut styles, &mut paths, &mut padding, 0)?;
    if paths.is_empty() {
        return None;
    }
    // A stroke on the boundary of the group's extent still paints on both sides.
    // Keep room for square caps and round up to the SVG writer's precision.
    let padding = (padding * 100.0).ceil() / 100.0;
    let view = Box2 { x: -padding, y: -padding, w: width + 2.0 * padding, h: height + 2.0 * padding };
    Some((svg(view.w, view.h, view, paths), padding))
}

fn draw_grouped_rules<'a, 'input>(
    group: Node<'a, 'input>,
    frame: Box2,
    styles: &mut paint::Styles<'a, 'input>,
    paths: &mut String,
    padding: &mut f64,
    depth: usize,
) -> Option<()> {
    if depth >= 64 {
        return None;
    }
    let transform = |props: Node<'a, 'input>| {
        child_ns(props, A_NS, "xfrm")
            .filter(|&node| super::rotation_values(node) == (0.0, 1, 1))
    };
    let group_transform = transform(child_ns(group, WPG_NS, "grpSpPr")?)?;
    let source = bounds(group_transform, "chOff", "chExt")?;
    if source.w <= 0.0 || source.h <= 0.0 {
        return None;
    }
    let (sx, sy) = (frame.w / source.w, frame.h / source.h);
    let map = |b: Box2| Box2 {
        x: frame.x + (b.x - source.x) * sx,
        y: frame.y + (b.y - source.y) * sy,
        w: b.w * sx,
        h: b.h * sy,
    };
    for child in group.children().filter(Node::is_element) {
        if is_ns(child, WPG_NS, "grpSp") || is_ns(child, WPG_NS, "wgp") {
            let xf = transform(child_ns(child, WPG_NS, "grpSpPr")?)?;
            let frame = map(bounds(xf, "off", "ext")?);
            draw_grouped_rules(child, frame, styles, paths, padding, depth + 1)?;
            continue;
        }
        if matches!(child.tag_name().name(), "cNvPr" | "cNvGrpSpPr" | "grpSpPr" | "extLst")
            && child.tag_name().namespace() == Some(WPG_NS)
        {
            continue;
        }
        let props = child_ns(child, WPS_NS, "spPr")?;
        let xf = transform(props)?;
        let frame = map(bounds(xf, "off", "ext")?);
        let custom = child_ns(props, A_NS, "custGeom")?;
        let path_list = child_ns(custom, A_NS, "pathLst")?;
        let path = child_ns(path_list, A_NS, "path")?;
        let mut commands = path.children().filter(Node::is_element);
        if path.next_sibling_element().is_some()
            || matches!(path.attribute("stroke"), Some("0" | "false"))
            || !is_ns(commands.next()?, A_NS, "moveTo")
            || !is_ns(commands.next()?, A_NS, "lnTo")
            || commands.next().is_some()
        {
            return None;
        }
        let line = child_ns(props, A_NS, "ln")?;
        if ["headEnd", "tailEnd"].into_iter().any(|name| {
            child_ns(line, A_NS, name).is_some_and(|end| !matches!(end.attribute("type"), None | Some("none")))
        }) {
            return None;
        }
        let style = child_ns(child, WPS_NS, "style");
        let line_ref = style.and_then(|node| child_ns(node, A_NS, "lnRef"));
        let outline = styles.outline(Some(line), line_ref, frame, xf);
        if !matches!(outline.fill, paint::Fill::Solid(_))
            || !geometry::custom(paths, custom, frame, &paint::Fill::None, &outline)
        {
            return None;
        }
        *padding = padding.max(outline.width);
    }
    Some(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};


    #[test]
    fn grouped_rules_keep_stroke_width_in_points_at_nested_scale() {
        let xml = format!(
            r#"<wpg:wgp xmlns:wpg="{WPG_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
              <wpg:grpSpPr><a:xfrm><a:chOff x="10" y="20"/>
                <a:chExt cx="2000" cy="100"/></a:xfrm></wpg:grpSpPr>
              <wpg:grpSp><wpg:grpSpPr><a:xfrm><a:off x="510" y="70"/>
                <a:ext cx="1000" cy="2"/><a:chOff x="80" y="9"/>
                <a:chExt cx="500" cy="5"/></a:xfrm></wpg:grpSpPr>
                <wps:wsp><wps:spPr>
                  <a:xfrm><a:off x="80" y="9"/><a:ext cx="500" cy="5"/></a:xfrm>
                  <a:custGeom><a:pathLst><a:path w="500">
                    <a:moveTo><a:pt x="0" y="0"/></a:moveTo>
                    <a:lnTo><a:pt x="500" y="0"/></a:lnTo>
                  </a:path></a:pathLst></a:custGeom>
                  <a:noFill/><a:ln w="50800"><a:solidFill><a:srgbClr val="123456"/>
                    </a:solidFill><a:headEnd/><a:tailEnd/></a:ln>
                </wps:spPr></wps:wsp>
              </wpg:grpSp>
            </wpg:wgp>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let theme = crate::styles::parse_theme(&HashMap::new());
        let (svg, padding) =
            render_grouped_rules(doc.root_element(), &theme, 100.0, 4.0, &HashMap::new()).unwrap();
        assert_eq!(padding, 4.0);
        assert!(svg.contains(r#"d="M 25.0000 2.0000 L 75.0000 2.0000""#));
        assert!(svg.contains(r#"stroke-width="4.0000""#));
    }
    #[test]
    fn grouped_picture_accepts_a_packaged_metafile_relationship() {
        // Standard WMF header, window origin and extent, line, text and EOF.
        let metafile: Vec<_> = [
            1_u16, 9, 0x0300, 39, 0, 0, 7, 0, 0,
            5, 0, 0x020b, 0, 0,
            5, 0, 0x020c, 100, 200,
            5, 0, 0x0214, 20, 40,
            5, 0, 0x0213, 80, 160,
            7, 0, 0x0521, 1, 0x0058, 20, 20,
            3, 0, 0,
        ].into_iter().flat_map(u16::to_le_bytes).collect();
        let xml = format!(r#"<wpg:wgp xmlns:wpg="{WPG_NS}" xmlns:pic="{PIC_NS}" xmlns:a="{A_NS}" xmlns:r="{R_NS}">
          <wpg:grpSpPr><a:xfrm><a:chOff x="0" y="0"/><a:chExt cx="200" cy="100"/></a:xfrm></wpg:grpSpPr>
          <pic:pic><pic:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="200" cy="100"/></a:xfrm>
            <a:prstGeom prst="rect"/>
          </pic:spPr><pic:blipFill><a:blip r:link="picture"/><a:stretch/></pic:blipFill></pic:pic>
        </wpg:wgp>"#);
        let doc = Document::parse(&xml).unwrap();
        let rels = HashMap::from([("picture".to_string(), "media/picture.wmf".to_string())]);
        let parts = HashMap::from([("word/media/picture.wmf".to_string(), metafile)]);
        let theme = crate::styles::parse_theme(&HashMap::new());
        let svg = render_backdrop(doc.root_element(), "word/document.xml", &rels, &parts, &theme, 200.0, 100.0)
            .unwrap();
        let (_, image) = svg.split_once("data:image/svg+xml;base64,").unwrap();
        let payload = STANDARD.decode(image.split('"').next().unwrap()).unwrap();
        assert!(String::from_utf8(payload).unwrap().contains("<line "));
        assert!(typst::visualize::SvgImage::new(typst::foundations::Bytes::new(svg.into_bytes())).is_ok());
    }

    #[test]
    fn large_stretched_png_is_reduced_with_alpha() {
        let raster = RgbaImage::from_fn(2560, 2304, |x, _| {
            if x % 5 == 0 {
                Rgba([255, 0, 255, 0])
            } else {
                Rgba([20, 90, 160, 128])
            }
        });
        let png = encode_png(raster.as_raw(), raster.dimensions(), ColorType::Rgba8, None).unwrap();
        let (kind, bytes) = bitmap_source(&png, Some(62.0)).unwrap();
        assert_eq!(kind, "png");
        assert!(matches!(&bytes, Cow::Owned(_)));
        let resized = image::load_from_memory_with_format(&bytes, ImageFormat::Png).unwrap();
        assert_eq!(resized.color(), ColorType::Rgba8);
        let resized = resized.into_rgba8();
        assert_eq!(resized.dimensions(), (512, 461));
        assert!(
            resized
                .pixels()
                .all(|pixel| *pixel == Rgba([20, 90, 160, 102]))
        );
    }

    #[test]
    fn wide_placement_keeps_rasters_within_target_density() {
        assert_eq!(raster_limit((3600, 2400), 840.0), None);
        assert_eq!(raster_limit((4800, 3600), 840.0), Some(2048));
    }

    #[test]
    fn small_stretched_png_keeps_its_original_bytes() {
        let png = encode_png(
            &[10, 20, 30, 40].repeat(256),
            (16, 16),
            ColorType::Rgba8,
            None,
        )
        .unwrap();
        let (kind, bytes) = bitmap_source(&png, Some(62.0)).unwrap();
        assert_eq!(kind, "png");
        assert!(matches!(bytes, Cow::Borrowed(data) if std::ptr::eq(data, png.as_slice())));
    }
}
