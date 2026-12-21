//! Нативная конвертация WMF/EMF в PNG на Windows через системный GDI+ (0 внешних зависимостей).
/// Если входной буфер — стандартный WMF без 22-байтового Aldus Placeable Header (0x9AC6CDD7),
/// GDI+ не может определить его логические границы и рендерит гигантский пустой холст (7500x1700 px).
/// Синтезируем валидный заголовок Aldus Placeable Metafile из записей SetWindowOrg / SetWindowExt.
#[cfg(windows)]
fn ensure_aldus_wmf_header(data: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if data.len() < 18 || data.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        return std::borrow::Cow::Borrowed(data);
    }
    let mtype = u16::from_le_bytes([data[0], data[1]]);
    let hdr_words = u16::from_le_bytes([data[2], data[3]]);
    if !matches!(mtype, 1 | 2) || hdr_words != 9 {
        return std::borrow::Cow::Borrowed(data);
    }
    let mut pos = (hdr_words as usize) * 2;
    let mut origin = None;
    let mut extent = None;
    while pos + 6 <= data.len() {
        let rsz = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let rfn = u16::from_le_bytes([data[pos + 4], data[pos + 5]]);
        if rsz < 3 || pos + rsz * 2 > data.len() {
            break;
        }
        if matches!(rfn, 0x020B | 0x020C) && rsz >= 5 {
            let y = i16::from_le_bytes([data[pos + 6], data[pos + 7]]);
            let x = i16::from_le_bytes([data[pos + 8], data[pos + 9]]);
            if rfn == 0x020B {
                origin = Some((x, y));
            } else if extent.is_none() {
                extent = Some((x, y));
            }
        }
        if rfn == 0 || (origin.is_some() && extent.is_some()) {
            break;
        }
        pos += rsz * 2;
    }
    let Some((ext_x, ext_y)) = extent else {
        return std::borrow::Cow::Borrowed(data);
    };
    if ext_x == 0 || ext_y == 0 {
        return std::borrow::Cow::Borrowed(data);
    }
    let (org_x, org_y) = origin.unwrap_or_default();
    let x1 = org_x as i32;
    let x2 = x1 + ext_x as i32;
    let y1 = org_y as i32;
    let y2 = y1 + ext_y as i32;
    let left = x1.min(x2).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let right = x1.max(x2).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let top = y1.min(y2).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let bottom = y1.max(y2).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
    let inch: u16 = 1440;

    let mut hdr = [0u8; 22];
    hdr[0..4].copy_from_slice(&0x9AC6CDD7u32.to_le_bytes());
    // hmf = 0 (bytes 4..6)
    hdr[6..8].copy_from_slice(&left.to_le_bytes());
    hdr[8..10].copy_from_slice(&top.to_le_bytes());
    hdr[10..12].copy_from_slice(&right.to_le_bytes());
    hdr[12..14].copy_from_slice(&bottom.to_le_bytes());
    hdr[14..16].copy_from_slice(&inch.to_le_bytes());
    // reserved = 0 (bytes 16..20)
    let mut checksum: u16 = 0;
    for chunk in hdr[0..20].chunks_exact(2) {
        checksum ^= u16::from_le_bytes([chunk[0], chunk[1]]);
    }
    hdr[20..22].copy_from_slice(&checksum.to_le_bytes());

    let mut out = Vec::with_capacity(22 + data.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(data);
    std::borrow::Cow::Owned(out)
}

#[cfg(windows)]
pub fn wmf_emf_to_png(data: &[u8]) -> Option<Vec<u8>> {
    if crate::metrics::is_pure_rust() {
        return None;
    }
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::Once;

    #[repr(C)]
    struct GdiplusStartupInput {
        gdiplus_version: u32,
        debug_event_callback: *const c_void,
        suppress_background_thread: i32,
        suppress_external_codecs: i32,
    }

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct StatStg {
        pwcs_name: *mut u16,
        ty: u32,
        cb_size: u64,
        mtime: u64,
        ctime: u64,
        atime: u64,
        grf_mode: u32,
        grf_locks_supported: u32,
        clsid: Guid,
        grf_state_bits: u32,
        reserved: u32,
    }

    // PNG encoder CLSID: {557CF406-1A04-11D3-9A73-0000F81EF32E}
    const CLSID_PNG: Guid = Guid {
        data1: 0x557CF406,
        data2: 0x1A04,
        data3: 0x11D3,
        data4: [0x9A, 0x73, 0x00, 0x00, 0xF8, 0x1E, 0xF3, 0x2E],
    };

    #[link(name = "gdiplus")]
    unsafe extern "system" {
        fn GdiplusStartup(
            token: *mut usize,
            input: *const GdiplusStartupInput,
            output: *mut c_void,
        ) -> i32;
        fn GdipLoadImageFromStream(stream: *mut c_void, image: *mut *mut c_void) -> i32;
        fn GdipGetImageWidth(image: *mut c_void, width: *mut u32) -> i32;
        fn GdipGetImageHeight(image: *mut c_void, height: *mut u32) -> i32;
        fn GdipCreateBitmapFromScan0(
            width: i32,
            height: i32,
            stride: i32,
            format: i32,
            scan0: *mut u8,
            bitmap: *mut *mut c_void,
        ) -> i32;
        fn GdipGetImageGraphicsContext(image: *mut c_void, graphics: *mut *mut c_void) -> i32;
        fn GdipGraphicsClear(graphics: *mut c_void, color: u32) -> i32;
        fn GdipSetSmoothingMode(graphics: *mut c_void, mode: i32) -> i32;
        fn GdipDrawImageRectI(
            graphics: *mut c_void,
            image: *mut c_void,
            x: i32,
            y: i32,
            w: i32,
            h: i32,
        ) -> i32;
        fn GdipDeleteGraphics(graphics: *mut c_void) -> i32;
        fn GdipSaveImageToStream(
            image: *mut c_void,
            stream: *mut c_void,
            clsid_encoder: *const Guid,
            encoder_params: *const c_void,
        ) -> i32;
        fn GdipDisposeImage(image: *mut c_void) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CreateStreamOnHGlobal(
            hglobal: *mut c_void,
            delete_on_release: i32,
            ppstm: *mut *mut c_void,
        ) -> i32;
        fn GetHGlobalFromStream(pstm: *mut c_void, phglobal: *mut *mut c_void) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(u_flags: u32, dw_bytes: usize) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
        fn GlobalSize(hmem: *mut c_void) -> usize;
    }

    unsafe fn release_com(obj: *mut c_void) {
        if obj.is_null() {
            return;
        }
        unsafe {
            let vtbl = *(obj as *const *const *const c_void);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtbl.add(2));
            release(obj);
        }
    }

    unsafe fn stream_size(stm: *mut c_void) -> Option<usize> {
        unsafe {
            let vtbl = *(stm as *const *const *const c_void);
            let stat_fn: unsafe extern "system" fn(*mut c_void, *mut StatStg, u32) -> i32 =
                std::mem::transmute(*vtbl.add(12));
            let mut st: StatStg = std::mem::zeroed();
            if stat_fn(stm, &mut st, 1) == 0 {
                Some(st.cb_size as usize)
            } else {
                None
            }
        }
    }

    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let mut token: usize = 0;
        let inp = GdiplusStartupInput {
            gdiplus_version: 1,
            debug_event_callback: null(),
            suppress_background_thread: 0,
            suppress_external_codecs: 0,
        };
        unsafe {
            let _ = GdiplusStartup(&mut token, &inp, null_mut());
        }
    });

    if data.is_empty() {
        return None;
    }

    let buf = ensure_aldus_wmf_header(data);
    let data = buf.as_ref();

    unsafe {
        // 1. Загружаем входные байты WMF/EMF в HGLOBAL stream
        let h_in = GlobalAlloc(0x0002, data.len());
        if h_in.is_null() {
            return None;
        }
        let ptr_in = GlobalLock(h_in) as *mut u8;
        if ptr_in.is_null() {
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr_in, data.len());
        GlobalUnlock(h_in);

        let mut stm_in: *mut c_void = null_mut();
        if CreateStreamOnHGlobal(h_in, 1, &mut stm_in) != 0 || stm_in.is_null() {
            return None;
        }

        let mut img: *mut c_void = null_mut();
        let st = GdipLoadImageFromStream(stm_in, &mut img);
        release_com(stm_in);
        if st != 0 || img.is_null() {
            return None;
        }

        let mut w: u32 = 0;
        let mut h: u32 = 0;
        GdipGetImageWidth(img, &mut w);
        GdipGetImageHeight(img, &mut h);
        // Для четкости формул MathType масштабируем небольшие метафайлы, сохраняя пропорции
        let base_w = w.max(16) as f64;
        let base_h = h.max(12) as f64;
        let max_dim = base_w.max(base_h);
        let scale = if max_dim < 250.0 {
            3.0
        } else if max_dim < 600.0 {
            2.0
        } else if max_dim > 2400.0 {
            2400.0 / max_dim
        } else {
            1.0
        };
        let rw = ((base_w * scale).round() as i32).clamp(16, 2400);
        let rh = ((base_h * scale).round() as i32).clamp(12, 2400);

        // PixelFormat32bppARGB = 0x26200A
        let mut bmp: *mut c_void = null_mut();
        let mut res_bytes: Option<Vec<u8>> = None;
        if GdipCreateBitmapFromScan0(rw, rh, 0, 0x26200A, null_mut(), &mut bmp) == 0 && !bmp.is_null()
        {
            let mut gfx: *mut c_void = null_mut();
            if GdipGetImageGraphicsContext(bmp, &mut gfx) == 0 && !gfx.is_null() {
                GdipGraphicsClear(gfx, 0x00FFFFFF);
                GdipSetSmoothingMode(gfx, 4); // AntiAlias
                GdipDrawImageRectI(gfx, img, 0, 0, rw, rh);
                GdipDeleteGraphics(gfx);
            }
            let mut stm_out: *mut c_void = null_mut();
            if CreateStreamOnHGlobal(null_mut(), 1, &mut stm_out) == 0 && !stm_out.is_null() {
                if GdipSaveImageToStream(bmp, stm_out, &CLSID_PNG, null()) == 0 {
                    let exact_len = stream_size(stm_out);
                    let mut h_out: *mut c_void = null_mut();
                    if GetHGlobalFromStream(stm_out, &mut h_out) == 0 && !h_out.is_null() {
                        let gsz = GlobalSize(h_out);
                        let n = exact_len.unwrap_or(gsz).min(gsz);
                        let p_out = GlobalLock(h_out) as *const u8;
                        if !p_out.is_null() && n > 0 {
                            res_bytes = Some(std::slice::from_raw_parts(p_out, n).to_vec());
                            GlobalUnlock(h_out);
                        }
                    }
                }
                release_com(stm_out);
            }
            GdipDisposeImage(bmp);
        }
        GdipDisposeImage(img);
        res_bytes
    }
}

#[cfg(not(windows))]
pub fn wmf_emf_to_png(_data: &[u8]) -> Option<Vec<u8>> {
    None
}

/// Чистый кроссплатформенный декодер палитровых TIFF (`PhotometricInterpretation = 3`,
/// 1/4/8 бит на пиксель, без сжатия `1` или PackBits `32773`) с пропорциональным
/// уменьшением до `max_dim` и экспортом в PNG.
fn decode_palette_tiff_png(bytes: &[u8], max_dim: u32) -> Option<Vec<u8>> {
    use image::{ExtendedColorType, ImageEncoder, RgbImage, codecs::png::PngEncoder, imageops};
    use std::borrow::Cow;

    const MAX_PIXELS: u64 = 64_000_000;

    if bytes.len() < 8 {
        return None;
    }
    let little = match &bytes[..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let r16 = |off: usize| -> Option<u16> {
        let s: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    };
    let r32 = |off: usize| -> Option<u32> {
        let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    };
    if r16(2)? != 42 {
        return None;
    }
    let ifd_off = r32(4)? as usize;
    let num_entries = r16(ifd_off)? as usize;
    let entries_start = ifd_off.checked_add(2)?;
    let _entries_end = entries_start.checked_add(num_entries.checked_mul(12)?)?;
    if _entries_end > bytes.len() {
        return None;
    }

    let read_scalar = |typ: u16, cnt: usize, val_off: usize| -> Option<u32> {
        if cnt == 0 {
            return None;
        }
        match typ {
            3 => {
                if cnt <= 2 {
                    Some(u32::from(r16(val_off)?))
                } else {
                    Some(u32::from(r16(r32(val_off)? as usize)?))
                }
            }
            4 => {
                if cnt == 1 {
                    r32(val_off)
                } else {
                    r32(r32(val_off)? as usize)
                }
            }
            _ => None,
        }
    };

    let read_u32_vec = |typ: u16, cnt: usize, val_off: usize| -> Option<Vec<u32>> {
        if cnt == 0 || cnt > 1_000_000 {
            return None;
        }
        let mut out = Vec::with_capacity(cnt);
        match typ {
            3 => {
                let base = if cnt <= 2 { val_off } else { r32(val_off)? as usize };
                for i in 0..cnt {
                    out.push(u32::from(r16(base.checked_add(i.checked_mul(2)?)?)?));
                }
            }
            4 => {
                let base = if cnt == 1 { val_off } else { r32(val_off)? as usize };
                for i in 0..cnt {
                    out.push(r32(base.checked_add(i.checked_mul(4)?)?)?);
                }
            }
            _ => return None,
        }
        Some(out)
    };

    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    let mut bps: u32 = 8;
    let mut compression: u32 = 1;
    let mut photometric: Option<u32> = None;
    let mut samples_per_pixel: u32 = 1;
    let mut rows_per_strip: Option<u32> = None;
    let mut strip_offsets: Vec<u32> = Vec::new();
    let mut strip_byte_counts: Vec<u32> = Vec::new();
    let mut color_map: Vec<u16> = Vec::new();

    for i in 0..num_entries {
        let eo = entries_start + i * 12;
        let tag = r16(eo)?;
        let typ = r16(eo + 2)?;
        let cnt = r32(eo + 4)? as usize;
        let val_off = eo + 8;
        match tag {
            256 => width = read_scalar(typ, cnt, val_off),
            257 => height = read_scalar(typ, cnt, val_off),
            258 => bps = read_scalar(typ, cnt, val_off)?,
            259 => compression = read_scalar(typ, cnt, val_off)?,
            262 => photometric = read_scalar(typ, cnt, val_off),
            273 => strip_offsets = read_u32_vec(typ, cnt, val_off)?,
            277 => samples_per_pixel = read_scalar(typ, cnt, val_off)?,
            278 => rows_per_strip = read_scalar(typ, cnt, val_off),
            279 => strip_byte_counts = read_u32_vec(typ, cnt, val_off)?,
            320 if typ == 3 && (6..=65536).contains(&cnt) => {
                let base = if cnt <= 2 { val_off } else { r32(val_off)? as usize };
                color_map.clear();
                color_map.reserve(cnt);
                for k in 0..cnt {
                    color_map.push(r16(base.checked_add(k.checked_mul(2)?)?)?);
                }
            }
            _ => {}
        }
    }

    let w = width?;
    let h = height?;
    if photometric != Some(3)
        || samples_per_pixel != 1
        || !matches!(bps, 1 | 4 | 8)
        || !matches!(compression, 1 | 32773)
        || w == 0
        || h == 0
        || u64::from(w).saturating_mul(u64::from(h)) > MAX_PIXELS
        || strip_offsets.is_empty()
        || strip_offsets.len() != strip_byte_counts.len()
    {
        return None;
    }

    let pal_len = 1usize << bps;
    if color_map.len() < pal_len * 3 {
        return None;
    }
    let scale16 = color_map[..pal_len * 3].iter().any(|&v| v > 255);
    let mut pal = vec![[0u8; 3]; pal_len];
    for idx in 0..pal_len {
        let to_u8 = |v: u16| if scale16 { (v >> 8) as u8 } else { v as u8 };
        pal[idx] = [
            to_u8(color_map[idx]),
            to_u8(color_map[pal_len + idx]),
            to_u8(color_map[pal_len * 2 + idx]),
        ];
    }

    let rps = rows_per_strip.unwrap_or(h).max(1);
    let row_bytes = (w as usize).checked_mul(bps as usize)?.div_ceil(8);
    let mut rgb = Vec::with_capacity((w as usize).checked_mul(h as usize)?.checked_mul(3)?);
    let mut y_cur = 0u32;

    for (&off_u32, &cnt_u32) in strip_offsets.iter().zip(strip_byte_counts.iter()) {
        if y_cur >= h {
            break;
        }
        let rows_in_strip = rps.min(h - y_cur) as usize;
        let expected_bytes = row_bytes.checked_mul(rows_in_strip)?;
        let off = off_u32 as usize;
        let cnt = cnt_u32 as usize;
        let raw_strip = bytes.get(off..off.checked_add(cnt)?)?;

        let decoded: Cow<'_, [u8]> = if compression == 1 {
            if raw_strip.len() < expected_bytes {
                return None;
            }
            Cow::Borrowed(&raw_strip[..expected_bytes])
        } else {
            // PackBits (TIFF Compression = 32773)
            let mut out = Vec::with_capacity(expected_bytes);
            let mut p = 0usize;
            while p < raw_strip.len() && out.len() < expected_bytes {
                let header = raw_strip[p] as i8;
                p += 1;
                if header >= 0 {
                    let n = (header as usize) + 1;
                    let slice = raw_strip.get(p..p.checked_add(n)?)?;
                    let take = n.min(expected_bytes - out.len());
                    out.extend_from_slice(&slice[..take]);
                    p += n;
                } else if header != -128 {
                    let n = (1i32 - i32::from(header)) as usize;
                    let b = *raw_strip.get(p)?;
                    p += 1;
                    let take = n.min(expected_bytes - out.len());
                    out.resize(out.len() + take, b);
                }
            }
            if out.len() < expected_bytes {
                return None;
            }
            Cow::Owned(out)
        };

        for r in 0..rows_in_strip {
            let row = &decoded[r * row_bytes..(r + 1) * row_bytes];
            match bps {
                8 => {
                    for &idx in &row[..w as usize] {
                        rgb.extend_from_slice(&pal[usize::from(idx)]);
                    }
                }
                4 => {
                    for x in 0..w as usize {
                        let b = row[x >> 1];
                        let idx = if (x & 1) == 0 { (b >> 4) & 0x0F } else { b & 0x0F };
                        rgb.extend_from_slice(&pal[usize::from(idx)]);
                    }
                }
                1 => {
                    for x in 0..w as usize {
                        let idx = (row[x >> 3] >> (7 - (x & 7))) & 1;
                        rgb.extend_from_slice(&pal[usize::from(idx)]);
                    }
                }
                _ => return None,
            }
        }
        y_cur += rows_in_strip as u32;
    }

    if y_cur < h {
        return None;
    }

    let img = RgbImage::from_raw(w, h, rgb)?;
    let final_img = if max_dim > 0 && (w > max_dim || h > max_dim) {
        let (out_w, out_h) = if w >= h {
            let nh = ((u64::from(h) * u64::from(max_dim) + u64::from(w) / 2) / u64::from(w))
                .max(1) as u32;
            (max_dim, nh)
        } else {
            let nw = ((u64::from(w) * u64::from(max_dim) + u64::from(h) / 2) / u64::from(h))
                .max(1) as u32;
            (nw, max_dim)
        };
        imageops::resize(&img, out_w, out_h, imageops::FilterType::Triangle)
    } else {
        img
    };

    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            final_img.as_raw(),
            final_img.width(),
            final_img.height(),
            ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(png)
}

/// Декодирует растровое изображение (включая HD Photo / JPEG XR `.wdp` и сложные
/// CMYK / LZW / Deflate / Palette `.tif`) через системный Windows Imaging Component (WIC COM)
/// или чистый Rust декодер для палитровых TIFF, и возвращает PNG-буфер. Если любая сторона
/// превышает `max_dim` (при `max_dim > 0`), изображение пропорционально уменьшается.
#[cfg(windows)]
pub fn decode_raster_via_wic_png(bytes: &[u8], max_dim: u32) -> Option<Vec<u8>> {
    if bytes.is_empty() || bytes.len() > u32::MAX as usize {
        return None;
    }
    if crate::metrics::is_pure_rust() {
        return decode_palette_tiff_png(bytes, max_dim);
    }
    use std::ffi::c_void;
    use std::io::Cursor;
    use std::ptr::{null, null_mut};

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const COINIT_MULTITHREADED: u32 = 0x0;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
    const WIC_DECODE_METADATA_CACHE_ON_DEMAND: u32 = 0;
    const WIC_BITMAP_DITHER_TYPE_NONE: u32 = 0;
    const WIC_BITMAP_PALETTE_TYPE_MEDIAN_CUT: u32 = 1;
    const WIC_INTERP_LINEAR: u32 = 1;
    const WIC_INTERP_FANT: u32 = 3;
    const MAX_PIXELS: u64 = 64_000_000;

    // CLSID_WICImagingFactory: {CACAF262-9370-4615-A13B-9F5539DA4C0A}
    const CLSID_WIC_IMAGING_FACTORY: Guid = Guid {
        data1: 0xCACA_F262,
        data2: 0x9370,
        data3: 0x4615,
        data4: [0xA1, 0x3B, 0x9F, 0x55, 0x39, 0xDA, 0x4C, 0x0A],
    };
    // IID_IWICImagingFactory: {EC5EC8A9-C395-4314-9C77-54D7A935FF70}
    const IID_IWIC_IMAGING_FACTORY: Guid = Guid {
        data1: 0xEC5E_C8A9,
        data2: 0xC395,
        data3: 0x4314,
        data4: [0x9C, 0x77, 0x54, 0xD7, 0xA9, 0x35, 0xFF, 0x70],
    };
    // GUID_WICPixelFormat32bppRGBA: {F5C7AD2D-6A8D-43DD-A7A8-A29935261AE9}
    const GUID_WIC_PIXEL_FORMAT_32BPP_RGBA: Guid = Guid {
        data1: 0xF5C7_AD2D,
        data2: 0x6A8D,
        data3: 0x43DD,
        data4: [0xA7, 0xA8, 0xA2, 0x99, 0x35, 0x26, 0x1A, 0xE9],
    };
    // WIC 32-bit BGRA pixel format.
    const GUID_WIC_PIXEL_FORMAT_32BPP_BGRA: Guid = Guid {
        data1: 0x6FDD_C324,
        data2: 0x4E03,
        data3: 0x4BFE,
        data4: [0xB1, 0x85, 0x3D, 0x77, 0x76, 0x8D, 0xC9, 0x0F],
    };

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            outer: *mut c_void,
            cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    struct ComInitGuard {
        should_uninit: bool,
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    struct ComPtr(*mut c_void);

    impl ComPtr {
        fn is_null(&self) -> bool {
            self.0.is_null()
        }

        fn as_ptr(&self) -> *mut c_void {
            self.0
        }

        unsafe fn vtable_entry(&self, index: usize) -> *const c_void {
            unsafe {
                let vtbl = *(self.0 as *const *const *const c_void);
                *vtbl.add(index)
            }
        }
    }

    impl Drop for ComPtr {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let release: extern "system" fn(*mut c_void) -> u32 =
                        std::mem::transmute(self.vtable_entry(2));
                    release(self.0);
                }
            }
        }
    }

    unsafe {
        let hr_init = CoInitializeEx(null_mut(), COINIT_MULTITHREADED);
        let _com_guard = if hr_init == 0 || hr_init == 1 {
            ComInitGuard {
                should_uninit: true,
            }
        } else if hr_init == RPC_E_CHANGED_MODE {
            ComInitGuard {
                should_uninit: false,
            }
        } else {
            return None;
        };

        let mut factory_raw: *mut c_void = null_mut();
        if CoCreateInstance(
            &CLSID_WIC_IMAGING_FACTORY,
            null_mut(),
            CLSCTX_INPROC_SERVER,
            &IID_IWIC_IMAGING_FACTORY,
            &mut factory_raw,
        ) < 0
            || factory_raw.is_null()
        {
            return None;
        }
        let factory = ComPtr(factory_raw);

        // IWICImagingFactory::CreateStream (vtable[14])
        let create_stream: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
            std::mem::transmute(factory.vtable_entry(14));
        let mut stream_raw: *mut c_void = null_mut();
        if create_stream(factory.as_ptr(), &mut stream_raw) < 0 || stream_raw.is_null() {
            return None;
        }
        let stream = ComPtr(stream_raw);

        // IWICStream::InitializeFromMemory (vtable[16])
        let init_mem: extern "system" fn(*mut c_void, *const u8, u32) -> i32 =
            std::mem::transmute(stream.vtable_entry(16));
        if init_mem(stream.as_ptr(), bytes.as_ptr(), bytes.len() as u32) < 0 {
            return None;
        }

        // IWICImagingFactory::CreateDecoderFromStream (vtable[4])
        let create_decoder: extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const Guid,
            u32,
            *mut *mut c_void,
        ) -> i32 = std::mem::transmute(factory.vtable_entry(4));
        let mut decoder_raw: *mut c_void = null_mut();
        if create_decoder(
            factory.as_ptr(),
            stream.as_ptr(),
            null(),
            WIC_DECODE_METADATA_CACHE_ON_DEMAND,
            &mut decoder_raw,
        ) < 0
            || decoder_raw.is_null()
        {
            return None;
        }
        let decoder = ComPtr(decoder_raw);

        // IWICBitmapDecoder::GetFrame (vtable[13])
        let get_frame: extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
            std::mem::transmute(decoder.vtable_entry(13));
        let mut frame_raw: *mut c_void = null_mut();
        if get_frame(decoder.as_ptr(), 0, &mut frame_raw) < 0 || frame_raw.is_null() {
            return None;
        }
        let frame = ComPtr(frame_raw);

        // IWICBitmapSource::GetSize (vtable[3])
        let get_size: extern "system" fn(*mut c_void, *mut u32, *mut u32) -> i32 =
            std::mem::transmute(frame.vtable_entry(3));
        let (mut width, mut height) = (0u32, 0u32);
        if get_size(frame.as_ptr(), &mut width, &mut height) < 0 || width == 0 || height == 0 {
            return None;
        }

        let (out_w, out_h) = if max_dim > 0 && (width > max_dim || height > max_dim) {
            let scale = f64::from(max_dim) / f64::from(width.max(height));
            (
                ((f64::from(width) * scale).round() as u32).clamp(1, max_dim),
                ((f64::from(height) * scale).round() as u32).clamp(1, max_dim),
            )
        } else {
            (width, height)
        };
        if u64::from(out_w) * u64::from(out_h) > MAX_PIXELS {
            return None;
        }

        // Convert to 32bpp RGBA (or fallback to 32bpp BGRA) BEFORE scaling so
        // CMYK TIFFs and 16-bit HD Photo frames are supported by IWICBitmapScaler.
        // IWICImagingFactory::CreateFormatConverter (vtable[10])
        let create_converter: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
            std::mem::transmute(factory.vtable_entry(10));
        let mut conv_raw: *mut c_void = null_mut();
        if create_converter(factory.as_ptr(), &mut conv_raw) < 0 || conv_raw.is_null() {
            return None;
        }
        let converter = ComPtr(conv_raw);

        // IWICFormatConverter::Initialize (vtable[8])
        let init_converter: extern "system" fn(
            *mut c_void,
            *mut c_void,
            *const Guid,
            u32,
            *mut c_void,
            f64,
            u32,
        ) -> i32 = std::mem::transmute(converter.vtable_entry(8));
        let mut is_bgra = false;
        if init_converter(
            converter.as_ptr(),
            frame.as_ptr(),
            &GUID_WIC_PIXEL_FORMAT_32BPP_RGBA,
            WIC_BITMAP_DITHER_TYPE_NONE,
            null_mut(),
            0.0,
            WIC_BITMAP_PALETTE_TYPE_MEDIAN_CUT,
        ) < 0
        {
            if init_converter(
                converter.as_ptr(),
                frame.as_ptr(),
                &GUID_WIC_PIXEL_FORMAT_32BPP_BGRA,
                WIC_BITMAP_DITHER_TYPE_NONE,
                null_mut(),
                0.0,
                WIC_BITMAP_PALETTE_TYPE_MEDIAN_CUT,
            ) < 0
            {
                return None;
            }
            is_bgra = true;
        }

        let _scaler_owner: Option<ComPtr>;
        let source_ptr: *mut c_void = if out_w != width || out_h != height {
            // IWICImagingFactory::CreateBitmapScaler (vtable[11])
            let create_scaler: extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
                std::mem::transmute(factory.vtable_entry(11));
            let mut scaler_raw: *mut c_void = null_mut();
            if create_scaler(factory.as_ptr(), &mut scaler_raw) < 0 || scaler_raw.is_null() {
                return None;
            }
            let scaler = ComPtr(scaler_raw);
            // IWICBitmapScaler::Initialize (vtable[8])
            let init_scaler: extern "system" fn(*mut c_void, *mut c_void, u32, u32, u32) -> i32 =
                std::mem::transmute(scaler.vtable_entry(8));
            if init_scaler(scaler.as_ptr(), converter.as_ptr(), out_w, out_h, WIC_INTERP_FANT) < 0
                && init_scaler(
                    scaler.as_ptr(),
                    converter.as_ptr(),
                    out_w,
                    out_h,
                    WIC_INTERP_LINEAR,
                ) < 0
            {
                return None;
            }
            let ptr = scaler.as_ptr();
            _scaler_owner = Some(scaler);
            ptr
        } else {
            _scaler_owner = None;
            converter.as_ptr()
        };

        let stride = out_w.checked_mul(4)?;
        let total_bytes = (stride as usize).checked_mul(out_h as usize)?;
        let total_bytes_u32 = u32::try_from(total_bytes).ok()?;
        let mut pixels = vec![0u8; total_bytes];

        // IWICBitmapSource::CopyPixels (vtable[7])
        let source_vtbl = *(source_ptr as *const *const *const c_void);
        let copy_pixels: extern "system" fn(*mut c_void, *const c_void, u32, u32, *mut u8) -> i32 =
            std::mem::transmute(*source_vtbl.add(7));
        if copy_pixels(
            source_ptr,
            null(),
            stride,
            total_bytes_u32,
            pixels.as_mut_ptr(),
        ) < 0
        {
            return None;
        }
        // Explicitly keep `_scaler_owner` live until after `CopyPixels`.
        if let Some(ref s) = _scaler_owner {
            if s.is_null() {
                return None;
            }
        }

        if is_bgra {
            for px in pixels.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
        }

        let img = image::RgbaImage::from_raw(out_w, out_h, pixels)?;
        let mut png = Cursor::new(Vec::new());
        img.write_to(&mut png, image::ImageFormat::Png).ok()?;
        Some(png.into_inner())
    }
}

#[cfg(not(windows))]
pub fn decode_raster_via_wic_png(bytes: &[u8], max_dim: u32) -> Option<Vec<u8>> {
    if bytes.is_empty() {
        return None;
    }
    decode_palette_tiff_png(bytes, max_dim)
}

// ============================================================================
// Нативный кроссплатформенный конвертер векторно-текстовых WMF (Equation 3.0 /
// MathType / векторные формулы) в чистый SVG с выделяемым Unicode-текстом.
// Для сложных или растровых WMF (BitBlt/StretchDIB/экзотические записи)
// возвращает None, делегируя отрисовку в wmf_emf_to_png.
// ============================================================================

#[derive(Clone)]
struct WmfFont {
    height: i16,
    width: i16,
    weight: i16,
    italic: bool,
    charset: u8,
    escapement: i16,
    face: String,
}

#[derive(Clone)]
struct WmfPen {
    style: u16,
    width: i16,
    color: String,
}

#[derive(Clone)]
struct WmfBrush {
    style: u16,
    color: String,
}

#[derive(Clone)]
enum WmfObj {
    Font(WmfFont),
    Pen(WmfPen),
    Brush(WmfBrush),
}

fn wmf_color_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn format_svg_font_token(name: &str) -> String {
    let clean = name.trim().trim_matches(|c| c == '"' || c == '\'');
    if clean.is_empty() {
        return String::new();
    }
    let low = clean.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy"
    ) {
        return low;
    }
    // `svgtypes::parse_font_families` accepts unquoted space-separated ASCII idents.
    let unquoted_ok = clean.split_whitespace().all(|word| {
        let mut chars = word.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        let first_ok = first.is_ascii_alphabetic() || first == '_';
        first_ok && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    });
    if unquoted_ok {
        clean.to_string()
    } else {
        let mut inner = String::with_capacity(clean.len());
        for c in clean.chars() {
            match c {
                '\'' | '"' => {}
                '&' => inner.push_str("&amp;"),
                '<' => inner.push_str("&lt;"),
                '>' => inner.push_str("&gt;"),
                _ => inner.push(c),
            }
        }
        format!("'{inner}'")
    }
}

fn svg_open_fallbacks_for(low: &str) -> (&'static [&'static str], &'static str) {
    match low {
        "arial" | "arial cyr" | "arial mt" => (
            &["Liberation Sans", "Arimo", "DejaVu Sans"],
            "sans-serif",
        ),
        "helvetica" | "helvetica neue" => (
            &["Arial", "Liberation Sans", "Arimo", "DejaVu Sans"],
            "sans-serif",
        ),
        "arial narrow" => (
            &[
                "Liberation Sans Narrow",
                "Liberation Sans",
                "Carlito",
                "DejaVu Sans",
            ],
            "sans-serif",
        ),
        "times new roman" | "times new roman cyr" | "timesnewroman" | "timesnewromanpsmt" => (
            &["Liberation Serif", "Tinos", "DejaVu Serif"],
            "serif",
        ),
        "times" | "nimbus roman" | "arial unicode ms" | "system" => (
            &["Times New Roman", "Liberation Serif", "Tinos", "DejaVu Serif"],
            "serif",
        ),
        "calibri" | "calibri light" => (
            &["Carlito", "Liberation Sans", "DejaVu Sans"],
            "sans-serif",
        ),
        "cambria" => (
            &["Caladea", "Liberation Serif", "DejaVu Serif"],
            "serif",
        ),
        "cambria math" => (
            &[
                "STIX Two Math",
                "Libertinus Math",
                "DejaVu Math TeX Gyre",
                "Liberation Serif",
            ],
            "serif",
        ),
        "aptos" | "aptos body" => (
            &["Intos", "Carlito", "Liberation Sans", "DejaVu Sans"],
            "sans-serif",
        ),
        "aptos display" | "aptosdisplay" => (
            &[
                "Intos Display",
                "Intos",
                "Carlito",
                "Liberation Sans",
                "DejaVu Sans",
            ],
            "sans-serif",
        ),
        "aptos narrow" | "aptosnarrow" => (
            &[
                "Intos Narrow",
                "Liberation Sans Narrow",
                "Carlito",
                "Liberation Sans",
            ],
            "sans-serif",
        ),
        "aptos serif" | "aptosserif" => (
            &["Caladea", "Liberation Serif", "DejaVu Serif"],
            "serif",
        ),
        "courier new" | "courier new cyr" | "consolas" | "lucida console" | "cascadia code"
        | "cascadia mono" => (
            &["Liberation Mono", "Cousine", "DejaVu Sans Mono"],
            "monospace",
        ),
        "courier" => (
            &["Courier New", "Liberation Mono", "Cousine", "DejaVu Sans Mono"],
            "monospace",
        ),
        "georgia" | "palatino linotype" | "palatino" | "book antiqua" | "constantia" => (
            &["Caladea", "Liberation Serif", "DejaVu Serif"],
            "serif",
        ),
        "garamond" => (
            &["Linux Libertine G", "Liberation Serif", "DejaVu Serif"],
            "serif",
        ),
        "century" | "century schoolbook" | "bookman old style" => (
            &["Liberation Serif", "DejaVu Serif", "Caladea"],
            "serif",
        ),
        "tahoma" => (
            &["Liberation Sans", "Carlito", "DejaVu Sans"],
            "sans-serif",
        ),
        "verdana" | "segoe ui" | "segoe ui light" | "segoe ui semilight"
        | "segoe ui semibold" | "segoe ui variable" | "trebuchet ms" | "century gothic"
        | "gill sans mt" | "franklin gothic book" | "franklin gothic demi"
        | "franklin gothic medium" | "gadugi" | "corbel" | "candara"
        | "lucida sans unicode" | "britannic bold" | "nirmala ui" | "source sans pro"
        | "lato" | "open sans" | "roboto" | "ms sans serif" | "ms shell dlg"
        | "ms shell dlg 2" => (
            &["Carlito", "Liberation Sans", "DejaVu Sans"],
            "sans-serif",
        ),
        "segoe ui symbol" | "symbol" => (&["DejaVu Sans", "Liberation Serif"], "serif"),
        "simsun" | "nsimsun" | "宋体" | "新宋体" | "fangsong" | "仿宋" | "kaiti" | "楷体"
        | "microsoft yahei" | "微软雅黑" | "dengxian" | "等线" | "simhei" | "黑体" => (
            &["Noto Sans SC", "DejaVu Sans"],
            "sans-serif",
        ),
        "ms gothic" | "ms pgothic" | "ｍｓ ゴシック" | "ｍｓ ｐゴシック" | "ms mincho"
        | "ms pmincho" | "meiryo" | "yu gothic" | "yu mincho" => (
            &["Noto Sans JP", "DejaVu Sans"],
            "sans-serif",
        ),
        "malgun gothic" | "gulim" | "batang" | "dotum" | "gungsuh" => (
            &["Noto Sans KR", "DejaVu Sans"],
            "sans-serif",
        ),
        "simplified arabic" | "traditional arabic" | "arabic typesetting" | "sakkal majalla" => (
            &["Noto Sans Arabic", "DejaVu Sans"],
            "sans-serif",
        ),
        "david" | "aharoni" | "frankruehl" | "miriam" | "narkisim" => (
            &["Noto Sans Hebrew", "Liberation Serif", "DejaVu Sans"],
            "serif",
        ),
        _ => (&[], ""),
    }
}

/// Builds a CSS `font-family` fallback stack for SVG text (`usvg` / Typst `FontBook`).
///
/// Preserves the authored MS/requested family first so Windows resolves the native face
/// unchanged, while appending metric-compatible Open equivalents (`Liberation*`, `Carlito`,
/// `Caladea`, `Intos*`, `Linux Libertine G`, `Noto*`, `DejaVu*`) so Open profiles never drop
/// into an unrelated surrounding body font.
pub(crate) fn svg_font_family_stack(raw_family: &str) -> String {
    svg_font_family_stack_with_defaults(raw_family, &[])
}

pub(crate) fn svg_font_family_stack_with_defaults(raw_family: &str, defaults: &[&str]) -> String {
    let mut names: Vec<String> = Vec::with_capacity(8);
    let mut generic: Option<&'static str> = None;
    let mut push_unique = |cand: &str| {
        let clean = cand.trim().trim_matches(|c| c == '"' || c == '\'');
        if clean.is_empty() {
            return;
        }
        let low = clean.to_ascii_lowercase();
        match low.as_str() {
            "serif" => {
                generic.get_or_insert("serif");
                return;
            }
            "sans-serif" => {
                generic.get_or_insert("sans-serif");
                return;
            }
            "monospace" => {
                generic.get_or_insert("monospace");
                return;
            }
            "cursive" | "fantasy" => return,
            _ => {}
        }
        if !names.iter().any(|existing| existing.eq_ignore_ascii_case(clean)) {
            names.push(clean.to_string());
        }
    };

    let primary_list: Vec<&str> = raw_family
        .split(',')
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|s| !s.is_empty())
        .collect();

    let mut matched_known = false;
    let pure_rust = crate::metrics::is_pure_rust();

    for &fam in &primary_list {
        push_unique(fam);
        let low = fam.to_ascii_lowercase();
        if matches!(low.as_str(), "serif" | "sans-serif" | "monospace" | "cursive" | "fantasy") {
            continue;
        }
        let (fbs, generic_kind) = svg_open_fallbacks_for(&low);
        if !fbs.is_empty() {
            matched_known = true;
            if !generic_kind.is_empty() {
                push_unique(generic_kind);
            }
            if pure_rust {
                let resolved = crate::metrics::normalize_font_name(Some(fam));
                if !resolved.eq_ignore_ascii_case(fam) {
                    push_unique(&resolved);
                }
            }
            // For Aptos on Windows without CloudFonts installed, prefer `Intos` (only present
            // in Open World 73) and let MS `defaults` (`Calibri`, `Arial`) come before `Carlito`
            // so Windows does not accidentally pick a preinstalled Carlito over Calibri.
            if low.starts_with("aptos") && !defaults.is_empty() {
                for &fb in fbs {
                    if fb.starts_with("Intos") {
                        push_unique(fb);
                    }
                }
                for &def in defaults {
                    push_unique(def);
                }
                for &fb in fbs {
                    push_unique(fb);
                }
            } else {
                for &fb in fbs {
                    push_unique(fb);
                }
            }
        } else if pure_rust {
            let resolved = crate::metrics::normalize_font_name(Some(fam));
            if !resolved.eq_ignore_ascii_case(fam) {
                push_unique(&resolved);
            }
        }
    }

    // Append default families (e.g. `Calibri`, `Arial` for charts) followed by their Open analogs.
    for &def in defaults {
        push_unique(def);
    }
    for &def in defaults {
        let low = def.to_ascii_lowercase();
        let (fbs, generic_kind) = svg_open_fallbacks_for(&low);
        if !generic_kind.is_empty() {
            push_unique(generic_kind);
        }
        for &fb in fbs {
            push_unique(fb);
        }
    }

    if !matched_known && defaults.is_empty() {
        let first_low = primary_list
            .first()
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if ["mono", "courier", "consola", "code"]
            .iter()
            .any(|k| first_low.contains(k))
        {
            for fb in ["Courier New", "Liberation Mono", "DejaVu Sans Mono", "monospace"] {
                push_unique(fb);
            }
        } else if [
            "sans", "arial", "helv", "gothic", "calibri", "aptos", "roboto", "inter", "segoe",
            "tahoma", "verdana", "lato", "montserrat", "nunito", "ubuntu", "fira", "trebuchet",
        ]
        .iter()
        .any(|k| first_low.contains(k))
        {
            for fb in ["Arial", "Liberation Sans", "Carlito", "DejaVu Sans", "sans-serif"] {
                push_unique(fb);
            }
        } else {
            for fb in ["Times New Roman", "Liberation Serif", "DejaVu Serif", "serif"] {
                push_unique(fb);
            }
        }
    }

    drop(push_unique);
    let mut tokens: Vec<String> = names
        .iter()
        .map(|n| format_svg_font_token(n))
        .filter(|t| !t.is_empty())
        .collect();
    if let Some(generic_kind) = generic {
        tokens.push(generic_kind.to_string());
    }
    tokens.join(", ")
}

fn decode_cp1251_byte(b: u8) -> char {
    match b {
        0x00..=0x7F => b as char,
        0x80 => '\u{0402}',
        0x81 => '\u{0403}',
        0x82 => '\u{201A}',
        0x83 => '\u{0453}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{20AC}',
        0x89 => '\u{2030}',
        0x8A => '\u{0409}',
        0x8B => '\u{2039}',
        0x8C => '\u{040A}',
        0x8D => '\u{040C}',
        0x8E => '\u{040B}',
        0x8F => '\u{040F}',
        0x90 => '\u{0452}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x99 => '\u{2122}',
        0x9A => '\u{0459}',
        0x9B => '\u{203A}',
        0x9C => '\u{045A}',
        0x9D => '\u{045C}',
        0x9E => '\u{045B}',
        0x9F => '\u{045F}',
        0xA0 => '\u{00A0}',
        0xA8 => '\u{0401}',
        0xAB => '\u{00AB}',
        0xB0 => '\u{00B0}',
        0xB1 => '\u{00B1}',
        0xB5 => '\u{00B5}',
        0xB7 => '\u{00B7}',
        0xB8 => '\u{0451}',
        0xB9 => '\u{2116}',
        0xBB => '\u{00BB}',
        0xC0..=0xDF => char::from_u32(0x0410 + (b as u32 - 0xC0)).unwrap_or('?'),
        0xE0..=0xFF => char::from_u32(0x0430 + (b as u32 - 0xE0)).unwrap_or('?'),
        _ => b as char,
    }
}

fn decode_cp1252_byte(b: u8) -> char {
    match b {
        0x00..=0x7F | 0xA0..=0xFF => b as char,
        0x80 => '\u{20AC}', // €
        0x82 => '\u{201A}', // ‚
        0x83 => '\u{0192}', // ƒ
        0x84 => '\u{201E}', // „
        0x85 => '\u{2026}', // …
        0x86 => '\u{2020}', // †
        0x87 => '\u{2021}', // ‡
        0x88 => '\u{02C6}', // ˆ
        0x89 => '\u{2030}', // ‰
        0x8A => '\u{0160}', // Š
        0x8B => '\u{2039}', // ‹
        0x8C => '\u{0152}', // Œ
        0x8E => '\u{017D}', // Ž
        0x91 => '\u{2018}', // ‘
        0x92 => '\u{2019}', // ’
        0x93 => '\u{201C}', // “
        0x94 => '\u{201D}', // ”
        0x95 => '\u{2022}', // •
        0x96 => '\u{2013}', // –
        0x97 => '\u{2014}', // —
        0x98 => '\u{02DC}', // ˜
        0x99 => '\u{2122}', // ™
        0x9A => '\u{0161}', // š
        0x9B => '\u{203A}', // ›
        0x9C => '\u{0153}', // œ
        0x9E => '\u{017E}', // ž
        0x9F => '\u{0178}', // Ÿ
        _ => b as char,
    }
}

/// Декодирует проверенные глифы шрифта Design Science `MT Extra` в Unicode.
/// Для неизвестных байтов возвращает `None`, сохраняя безопасный fallback.
fn decode_mt_extra_byte(b: u8) -> Option<char> {
    let ch = match b {
        0x20 => ' ',
        0x25 => '\u{02DC}', // ˜ (small tilde accent)
        0x68 => '\u{210F}', // ℏ
        0x6C => '\u{2113}', // ℓ
        0x6D => '\u{22EF}', // ⋯
        0x6F => '\u{22EE}', // ⋮
        0x70 => '\u{22F1}', // ⋱
        0x71 => '\u{22F0}', // ⋰
        0x72 => '\u{00AF}', // ¯
        _ => return None,
    };
    Some(ch)
}

/// Декодирует каллиграфические заглавные буквы шрифта `Euclid Math One`
/// в стандартный блок Unicode Mathematical Script Capital (`𝒜..𝒵`).
fn decode_euclid_math_one_byte(b: u8) -> Option<char> {
    let ch = match b {
        0x20 => ' ',
        b'B' => '\u{212C}', // ℬ
        b'E' => '\u{2130}', // ℰ
        b'F' => '\u{2131}', // ℱ
        b'H' => '\u{210B}', // ℋ
        b'I' => '\u{2110}', // ℐ
        b'L' => '\u{2112}', // ℒ
        b'M' => '\u{2133}', // ℳ
        b'R' => '\u{211B}', // ℛ
        b'A'..=b'Z' => char::from_u32(0x1D49C + u32::from(b - b'A'))?,
        _ => return None,
    };
    Some(ch)
}

fn decode_symbol_byte(b: u8) -> Option<char> {
    let ch = match b {
        0x20 => ' ',
        0x21 => '!',
        0x22 => '\u{2200}', // ∀
        0x23 => '#',
        0x24 => '\u{2203}', // ∃
        0x25 => '%',
        0x26 => '&',
        0x28 => '(',
        0x29 => ')',
        0x2A => '\u{2217}', // ∗
        0x2B => '+',
        0x2C => ',',
        0x2D => '\u{2212}', // −
        0x2E => '.',
        0x2F => '/',
        0x30..=0x39 => b as char,
        0x3A => ':',
        0x3B => ';',
        0x3C => '<',
        0x3D => '=',
        0x3E => '>',
        0x3F => '?',
        0x40 => '\u{2245}', // ≅
        0x41 => '\u{0391}', // Α
        0x42 => '\u{0392}', // Β
        0x43 => '\u{03A7}', // Χ
        0x44 => '\u{0394}', // Δ
        0x45 => '\u{0395}', // Ε
        0x46 => '\u{03A6}', // Φ
        0x47 => '\u{0393}', // Γ
        0x48 => '\u{0397}', // Η
        0x49 => '\u{0399}', // Ι
        0x4B => '\u{039A}', // Κ
        0x4C => '\u{039B}', // Λ
        0x4D => '\u{039C}', // Μ
        0x4E => '\u{039D}', // Ν
        0x4F => '\u{039F}', // Ο
        0x50 => '\u{03A0}', // Π
        0x51 => '\u{0398}', // Θ
        0x52 => '\u{03A1}', // Ρ
        0x53 => '\u{03A3}', // Σ
        0x54 => '\u{03A4}', // Τ
        0x55 => '\u{03A5}', // Υ
        0x57 => '\u{03A9}', // Ω
        0x58 => '\u{039E}', // Ξ
        0x59 => '\u{03A8}', // Ψ
        0x5A => '\u{0396}', // Ζ
        0x5B => '[',
        0x5D => ']',
        0x5E => '\u{22A5}', // ⊥
        0x5F => '_',
        0x61 => '\u{03B1}', // α
        0x62 => '\u{03B2}', // β
        0x63 => '\u{03C7}', // χ
        0x64 => '\u{03B4}', // δ
        0x65 => '\u{03B5}', // ε
        0x66 => '\u{03C6}', // φ
        0x67 => '\u{03B3}', // γ
        0x68 => '\u{03B7}', // η
        0x69 => '\u{03B9}', // ι
        0x6A => '\u{03D5}', // ϕ
        0x6B => '\u{03BA}', // κ
        0x6C => '\u{03BB}', // λ
        0x6D => '\u{03BC}', // μ
        0x6E => '\u{03BD}', // ν
        0x6F => '\u{03BF}', // ο
        0x70 => '\u{03C0}', // π
        0x71 => '\u{03B8}', // θ
        0x72 => '\u{03C1}', // ρ
        0x73 => '\u{03C3}', // σ
        0x74 => '\u{03C4}', // τ
        0x75 => '\u{03C5}', // υ
        0x76 => '\u{03D6}', // ϖ
        0x77 => '\u{03C9}', // ω
        0x78 => '\u{03BE}', // ξ
        0x79 => '\u{03C8}', // ψ
        0x7A => '\u{03B6}', // ζ
        0x7B => '{',
        0x7C => '|',
        0x7D => '}',
        0x7E => '~',
        0xA2 => '\u{2032}', // ′
        0xA3 => '\u{2264}', // ≤
        0xA4 => '\u{2044}', // ⁄
        0xA5 => '\u{221E}', // ∞
        0xAB => '\u{2194}', // ↔
        0xAC => '\u{2190}', // ←
        0xAD => '\u{2191}', // ↑
        0xAE => '\u{2192}', // →
        0xAF => '\u{2193}', // ↓
        0xB0 => '\u{00B0}', // °
        0xB1 => '\u{00B1}', // ±
        0xB2 => '\u{2033}', // ″
        0xB3 => '\u{2265}', // ≥
        0xB4 => '\u{00D7}', // ×
        0xB5 => '\u{221D}', // ∝
        0xB6 => '\u{2202}', // ∂
        0xB7 => '\u{2022}', // •
        0xB8 => '\u{00F7}', // ÷
        0xB9 => '\u{2260}', // ≠
        0xBA => '\u{2261}', // ≡
        0xBB => '\u{2248}', // ≈
        0xBC => '\u{2026}', // …
        0xC6 => '\u{2205}', // ∅
        0xC7 => '\u{2229}', // ∩
        0xC8 => '\u{222A}', // ∪
        0xCE => '\u{2208}', // ∈
        0xCF => '\u{2209}', // ∉
        0xD0 => '\u{2220}', // ∠
        0xD1 => '\u{2207}', // ∇
        0xD5 => '\u{220F}', // ∏
        0xD6 => '\u{221A}', // √
        0xD7 => '\u{22C5}', // ⋅
        0xDB => '\u{21D4}', // ⇔
        0xDC => '\u{21D0}', // ⇐
        0xDE => '\u{21D2}', // ⇒
        0xE5 => '\u{2211}', // ∑
        0xE6 => '\u{239B}', // ⎛ LEFT PARENTHESIS UPPER HOOK
        0xE7 => '\u{239C}', // ⎜ LEFT PARENTHESIS EXTENSION
        0xE8 => '\u{239D}', // ⎝ LEFT PARENTHESIS LOWER HOOK
        0xE9 => '\u{23A1}', // ⎡ LEFT SQUARE BRACKET UPPER CORNER
        0xEA => '\u{23A2}', // ⎢ LEFT SQUARE BRACKET EXTENSION
        0xEB => '\u{23A3}', // ⎣ LEFT SQUARE BRACKET LOWER CORNER
        0xEC => '\u{23A7}', // ⎧ LEFT CURLY BRACKET UPPER HOOK
        0xED => '\u{23A8}', // ⎨ LEFT CURLY BRACKET MIDDLE PIECE
        0xEE => '\u{23A9}', // ⎩ LEFT CURLY BRACKET LOWER HOOK
        0xEF => '\u{23AA}', // ⎪ CURLY BRACKET EXTENSION
        0xF2 => '\u{222B}', // ∫
        0xF3 => '\u{2320}', // ⌠ TOP HALF INTEGRAL
        0xF4 => '\u{23AE}', // ⎮ INTEGRAL EXTENSION
        0xF5 => '\u{2321}', // ⌡ BOTTOM HALF INTEGRAL
        0xF6 => '\u{239E}', // ⎞ RIGHT PARENTHESIS UPPER HOOK
        0xF7 => '\u{239F}', // ⎟ RIGHT PARENTHESIS EXTENSION
        0xF8 => '\u{23A0}', // ⎠ RIGHT PARENTHESIS LOWER HOOK
        0xF9 => '\u{23A4}', // ⎤ RIGHT SQUARE BRACKET UPPER CORNER
        0xFA => '\u{23A5}', // ⎥ RIGHT SQUARE BRACKET EXTENSION
        0xFB => '\u{23A6}', // ⎦ RIGHT SQUARE BRACKET LOWER CORNER
        0xFC => '\u{23AB}', // ⎫ RIGHT CURLY BRACKET UPPER HOOK
        0xFD => '\u{23AC}', // ⎬ RIGHT CURLY BRACKET MIDDLE PIECE
        0xFE => '\u{23AD}', // ⎭ RIGHT CURLY BRACKET LOWER HOOK
        _ => return None,
    };
    Some(ch)
}

pub fn wmf_to_svg(data: &[u8]) -> Option<Vec<u8>> {
    wmf_to_svg_inner(data, crate::metrics::is_pure_rust() || !cfg!(windows))
}

fn wmf_to_svg_inner(data: &[u8], pure_rust_mode: bool) -> Option<Vec<u8>> {
    if data.len() < 24 {
        return None;
    }
    let mut pos = 0usize;
    let mut aldus_box: Option<(i32, i32, i32, i32)> = None;
    if data.starts_with(&[0xD7, 0xCD, 0xC6, 0x9A]) {
        if data.len() < 40 {
            return None;
        }
        let l = i16::from_le_bytes([data[6], data[7]]) as i32;
        let t = i16::from_le_bytes([data[8], data[9]]) as i32;
        let r = i16::from_le_bytes([data[10], data[11]]) as i32;
        let b = i16::from_le_bytes([data[12], data[13]]) as i32;
        aldus_box = Some((l, t, r, b));
        pos = 22;
    }
    let mtype = u16::from_le_bytes([data[pos], data[pos + 1]]);
    let hdr_words = u16::from_le_bytes([data[pos + 2], data[pos + 3]]);
    if !matches!(mtype, 1 | 2) || hdr_words != 9 {
        return None;
    }
    pos += (hdr_words as usize) * 2;

    let mut win_org: Option<(i32, i32)> = None;
    let mut win_ext: Option<(i32, i32)> = None;
    let mut objects: Vec<Option<WmfObj>> = Vec::new();
    let mut cur_font = WmfFont {
        height: -16,
        width: 0,
        weight: 400,
        italic: false,
        charset: 0,
        escapement: 0,
        face: "Times New Roman".to_string(),
    };
    let mut cur_pen = WmfPen {
        style: 0,
        width: 1,
        color: "#000000".to_string(),
    };
    let mut cur_brush = WmfBrush {
        style: 1, // BS_NULL
        color: "#000000".to_string(),
    };
    let mut text_color = "#000000".to_string();
    let mut bk_color = "#ffffff".to_string();
    let mut bk_mode: u16 = 1; // TRANSPARENT
    let mut poly_fill_mode: u16 = 1; // ALTERNATE
    let mut text_align: u16 = 0;
    let mut cur_x: i32 = 0;
    let mut cur_y: i32 = 0;
    let mut cur_clip: Option<usize> = None;
    let mut defs: Vec<String> = Vec::new();
    let mut saved_states: Vec<(
        WmfFont,
        WmfPen,
        WmfBrush,
        String,
        String,
        u16,
        u16,
        u16,
        i32,
        i32,
        Option<usize>,
    )> = Vec::new();
    let mut elems: Vec<String> = Vec::new();
    let mut has_text = false;
    let mut used_extended = false;
    let mut polygon_fills_only = true;

    let push_elem = |elems: &mut Vec<String>, elem: String, clip: Option<usize>| {
        if let Some(cid) = clip {
            elems.push(format!("<g clip-path=\"url(#wc{cid})\">{elem}</g>"));
        } else {
            elems.push(elem);
        }
    };

    let add_rect_clip = |defs: &mut Vec<String>, clip: Option<usize>, (x, y, w, h)| {
        let id = defs.len();
        let parent = clip
            .map(|id| format!(" clip-path=\"url(#wc{id})\""))
            .unwrap_or_default();
        defs.push(format!(
            "<clipPath id=\"wc{id}\"{parent}><rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\"/></clipPath>"
        ));
        id
    };

    let insert_obj = |objs: &mut Vec<Option<WmfObj>>, obj: WmfObj| {
        if let Some(slot) = objs.iter_mut().find(|s| s.is_none()) {
            *slot = Some(obj);
        } else {
            objs.push(Some(obj));
        }
    };

    while pos + 6 <= data.len() {
        let rsz = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let rfn = u16::from_le_bytes([data[pos + 4], data[pos + 5]]);
        if rsz < 3 || pos + rsz * 2 > data.len() {
            return None;
        }
        let body = &data[pos + 6..pos + rsz * 2];
        pos += rsz * 2;

        // Filled polygons can stay vector with a fixed mapping and simple brushes.
        polygon_fills_only &= matches!(
            rfn,
            0x0000 | 0x0106 | 0x012D | 0x01F0 | 0x020B | 0x020C | 0x02FA | 0x02FC | 0x0324
        );
        match rfn {
            0x0000 => break, // META_EOF
            0x0626 | 0x0103 | 0x0104 | 0x0105 | 0x0108 | 0x0107 => {
                // META_ESCAPE, SETMAPMODE, SETROP2, SETRELABS (reserved no-op), SETTEXTCHAREXTRA, SETSTRETCHBLTMODE
            }
            0x0102 => {
                // META_SETBKMODE
                if body.len() >= 2 {
                    bk_mode = u16::from_le_bytes([body[0], body[1]]);
                }
            }
            0x0201 => {
                // META_SETBKCOLOR
                if body.len() >= 3 {
                    bk_color = wmf_color_hex(body[0], body[1], body[2]);
                }
            }
            0x0106 => {
                // META_SETPOLYFILLMODE
                if body.len() >= 2 {
                    poly_fill_mode = u16::from_le_bytes([body[0], body[1]]);
                }
            }
            0x012C => {
                // META_SELECTCLIPREGION
                used_extended = true;
                if body.len() >= 2 && u16::from_le_bytes([body[0], body[1]]) == 0 {
                    cur_clip = None;
                }
            }
            0x0416 => {
                // META_INTERSECTCLIPRECT (bottom, right, top, left)
                used_extended = true;
                if body.len() >= 8 {
                    let b = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let r = i16::from_le_bytes([body[2], body[3]]) as i32;
                    let t = i16::from_le_bytes([body[4], body[5]]) as i32;
                    let l = i16::from_le_bytes([body[6], body[7]]) as i32;
                    let x = l.min(r);
                    let y = t.min(b);
                    let w = (r - l).abs();
                    let h = (b - t).abs();
                    cur_clip = Some(add_rect_clip(&mut defs, cur_clip, (x, y, w, h)));
                }
            }
            0x0940 if body.len() == 18 => {
                // META_DIBBITBLT (without bitmap, e.g. PATCOPY/BLACKNESS/WHITENESS)
                used_extended = true;
                let rop = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                let h = i16::from_le_bytes([body[10], body[11]]) as i32;
                let w = i16::from_le_bytes([body[12], body[13]]) as i32;
                let y = i16::from_le_bytes([body[14], body[15]]) as i32;
                let x = i16::from_le_bytes([body[16], body[17]]) as i32;
                if w != 0 && h != 0 {
                    let rx = x.min(x + w);
                    let ry = y.min(y + h);
                    let rw = w.abs();
                    let rh = h.abs();
                    let fill = match rop {
                        0x00F0_0021 if cur_brush.style != 1 => Some(cur_brush.color.as_str()),
                        0x0000_0042 => Some("#000000"),
                        0x00FF_0062 => Some("#ffffff"),
                        _ => None,
                    };
                    if let Some(fill) = fill {
                        push_elem(
                            &mut elems,
                            format!("<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"{fill}\" stroke=\"none\"/>"),
                            cur_clip,
                        );
                    }
                }
            }
            0x0940 | 0x0B41 | 0x0F43 => {
                let image = read_packed_wmf_dib(rfn, body)?;
                used_extended = true;
                push_elem(&mut elems, image.svg()?, cur_clip);
            }
            0x061D => {
                // META_PATBLT: rop(4), h(2), w(2), y(2), x(2)
                if body.len() >= 12 {
                    used_extended = true;
                    let rop = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
                    let h = i16::from_le_bytes([body[4], body[5]]) as i32;
                    let w = i16::from_le_bytes([body[6], body[7]]) as i32;
                    let y = i16::from_le_bytes([body[8], body[9]]) as i32;
                    let x = i16::from_le_bytes([body[10], body[11]]) as i32;
                    if w != 0 && h != 0 {
                        let rx = x.min(x + w);
                        let ry = y.min(y + h);
                        let rw = w.abs();
                        let rh = h.abs();
                        let fill = match rop {
                            0x00F0_0021 if cur_brush.style != 1 => Some(cur_brush.color.as_str()),
                            0x0000_0042 => Some("#000000"),
                            0x00FF_0062 => Some("#ffffff"),
                            _ => None,
                        };
                        if let Some(fill) = fill {
                            push_elem(
                                &mut elems,
                                format!("<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"{fill}\" stroke=\"none\"/>"),
                                cur_clip,
                            );
                        }
                    }
                }
            }
            0x020D | 0x020E | 0x0412 => {
                // META_SETVIEWPORTORG / META_SETVIEWPORTEXT / META_SCALEVIEWPORTEXT
                used_extended = true;
            }
            0x0211 => {
                // META_OFFSETWINDOWORG (dy, dx)
                if body.len() >= 4 {
                    used_extended = true;
                    let dy = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let dx = i16::from_le_bytes([body[2], body[3]]) as i32;
                    let (ox, oy) = win_org.unwrap_or((0, 0));
                    win_org = Some((ox.saturating_add(dx), oy.saturating_add(dy)));
                }
            }
            0x0410 => {
                // META_SCALEWINDOWEXT (yDenom, yNum, xDenom, xNum)
                if body.len() >= 8 {
                    used_extended = true;
                    let y_den = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let y_num = i16::from_le_bytes([body[2], body[3]]) as i32;
                    let x_den = i16::from_le_bytes([body[4], body[5]]) as i32;
                    let x_num = i16::from_le_bytes([body[6], body[7]]) as i32;
                    if let Some((ex, ey)) = win_ext {
                        let nex = if x_den != 0 { ex.saturating_mul(x_num) / x_den } else { ex };
                        let ney = if y_den != 0 { ey.saturating_mul(y_num) / y_den } else { ey };
                        if nex != 0 && ney != 0 {
                            win_ext = Some((nex, ney));
                        }
                    }
                }
            }
            0x020B => {
                // META_SETWINDOWORG (y, x)
                if body.len() >= 4 {
                    let y = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let x = i16::from_le_bytes([body[2], body[3]]) as i32;
                    polygon_fills_only &= elems.is_empty();
                    win_org = Some((x, y));
                }
            }
            0x020C => {
                // META_SETWINDOWEXT (y, x)
                if body.len() >= 4 {
                    let y = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let x = i16::from_le_bytes([body[2], body[3]]) as i32;
                    polygon_fills_only &= elems.is_empty() && x > 0 && y > 0;
                    win_ext = Some((x, y));
                }
            }
            0x0209 => {
                // META_SETTEXTCOLOR
                if body.len() >= 3 {
                    text_color = wmf_color_hex(body[0], body[1], body[2]);
                }
            }
            0x012E => {
                // META_SETTEXTALIGN
                if body.len() >= 2 {
                    text_align = u16::from_le_bytes([body[0], body[1]]);
                }
            }
            0x001E => {
                // META_SAVEDC
                saved_states.push((
                    cur_font.clone(),
                    cur_pen.clone(),
                    cur_brush.clone(),
                    text_color.clone(),
                    bk_color.clone(),
                    bk_mode,
                    poly_fill_mode,
                    text_align,
                    cur_x,
                    cur_y,
                    cur_clip,
                ));
            }
            0x0127 => {
                // META_RESTOREDC (MS-WMF §2.3.5.10: nSavedDC < 0 relative, > 0 1-based)
                let idx = if body.len() >= 2 {
                    i16::from_le_bytes([body[0], body[1]]) as i32
                } else {
                    -1
                };
                let target = if idx < 0 {
                    Some(saved_states.len().saturating_sub(idx.unsigned_abs() as usize))
                } else if idx > 0 {
                    Some(idx as usize - 1)
                } else {
                    None
                };
                if let Some(target) = target {
                    if let Some((f, p, b, tc, bc, bm, pfm, ta, x, y, cl)) =
                        saved_states.get(target).cloned()
                    {
                        cur_font = f;
                        cur_pen = p;
                        cur_brush = b;
                        text_color = tc;
                        bk_color = bc;
                        bk_mode = bm;
                        poly_fill_mode = pfm;
                        text_align = ta;
                        cur_x = x;
                        cur_y = y;
                        cur_clip = cl;
                        saved_states.truncate(target);
                    }
                }
            }
            0x02FB => {
                // META_CREATEFONTINDIRECT
                if body.len() < 18 {
                    return None;
                }
                let height = i16::from_le_bytes([body[0], body[1]]);
                let width = i16::from_le_bytes([body[2], body[3]]);
                let escapement = i16::from_le_bytes([body[4], body[5]]);
                let weight = i16::from_le_bytes([body[8], body[9]]);
                let italic = body[10] != 0;
                let charset = body[13];
                let face_bytes = &body[18..];
                let nul = face_bytes.iter().position(|&b| b == 0).unwrap_or(face_bytes.len());
                let face: String = face_bytes[..nul].iter().map(|&b| decode_cp1251_byte(b)).collect();
                insert_obj(
                    &mut objects,
                    WmfObj::Font(WmfFont {
                        height,
                        width,
                        weight,
                        italic,
                        charset,
                        escapement,
                        face,
                    }),
                );
            }
            0x02FA => {
                // META_CREATEPENINDIRECT
                if body.len() < 10 {
                    return None;
                }
                let style = u16::from_le_bytes([body[0], body[1]]);
                let width = i16::from_le_bytes([body[2], body[3]]);
                let color = wmf_color_hex(body[6], body[7], body[8]);
                insert_obj(&mut objects, WmfObj::Pen(WmfPen { style, width, color }));
            }
            0x02FC => {
                // META_CREATEBRUSHINDIRECT
                if body.len() < 8 {
                    return None;
                }
                let style = u16::from_le_bytes([body[0], body[1]]);
                let color = wmf_color_hex(body[2], body[3], body[4]);
                insert_obj(&mut objects, WmfObj::Brush(WmfBrush { style, color }));
            }
            0x012D => {
                // META_SELECTOBJECT
                if body.len() >= 2 {
                    let idx = u16::from_le_bytes([body[0], body[1]]) as usize;
                    if let Some(Some(obj)) = objects.get(idx) {
                        match obj {
                            WmfObj::Font(f) => cur_font = f.clone(),
                            WmfObj::Pen(p) => cur_pen = p.clone(),
                            WmfObj::Brush(b) => cur_brush = b.clone(),
                        }
                    } else {
                        polygon_fills_only = false;
                    }
                }
            }
            0x01F0 => {
                // META_DELETEOBJECT
                if body.len() >= 2 {
                    let idx = u16::from_le_bytes([body[0], body[1]]) as usize;
                    if let Some(slot) = objects.get_mut(idx) {
                        *slot = None;
                    }
                }
            }
            0x0214 => {
                // META_MOVETO (y, x)
                if body.len() >= 4 {
                    cur_y = i16::from_le_bytes([body[0], body[1]]) as i32;
                    cur_x = i16::from_le_bytes([body[2], body[3]]) as i32;
                }
            }
            0x0213 => {
                // META_LINETO (y, x)
                if body.len() >= 4 {
                    let ny = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let nx = i16::from_le_bytes([body[2], body[3]]) as i32;
                    if cur_pen.style != 5 {
                        let sw = cur_pen.width.abs().max(1);
                        push_elem(
                            &mut elems,
                            format!(
                                "<line x1=\"{cur_x}\" y1=\"{cur_y}\" x2=\"{nx}\" y2=\"{ny}\" stroke=\"{}\" stroke-width=\"{sw}\" stroke-linecap=\"round\"/>",
                                cur_pen.color
                            ),
                            cur_clip,
                        );
                    }
                    cur_x = nx;
                    cur_y = ny;
                }
            }
            0x0325 | 0x0324 => {
                // META_POLYLINE / META_POLYGON
                polygon_fills_only &= win_org.is_some()
                    && win_ext.is_some()
                    && cur_pen.style == 5
                    && matches!(cur_brush.style, 0 | 1);
                if body.len() < 2 {
                    return None;
                }
                let n = u16::from_le_bytes([body[0], body[1]]) as usize;
                if body.len() < 2 + n * 4 {
                    return None;
                }
                let mut pts = Vec::with_capacity(n);
                for i in 0..n {
                    let x = i16::from_le_bytes([body[2 + i * 4], body[3 + i * 4]]);
                    let y = i16::from_le_bytes([body[4 + i * 4], body[5 + i * 4]]);
                    pts.push(format!("{x},{y}"));
                }
                let stroke = if cur_pen.style == 5 {
                    "none".to_string()
                } else {
                    cur_pen.color.clone()
                };
                let sw = cur_pen.width.abs().max(1);
                if rfn == 0x0325 {
                    push_elem(
                        &mut elems,
                        format!(
                            "<polyline points=\"{}\" fill=\"none\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                            pts.join(" ")
                        ),
                        cur_clip,
                    );
                } else {
                    let fill = if cur_brush.style == 1 {
                        "none".to_string()
                    } else {
                        cur_brush.color.clone()
                    };
                    let fill_rule = if poly_fill_mode == 2 { "nonzero" } else { "evenodd" };
                    push_elem(
                        &mut elems,
                        format!(
                            "<polygon points=\"{}\" fill=\"{fill}\" fill-rule=\"{fill_rule}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                            pts.join(" ")
                        ),
                        cur_clip,
                    );
                }
            }
            0x0538 => {
                // META_POLYPOLYGON
                if body.len() < 2 {
                    return None;
                }
                used_extended = true;
                let npolys = u16::from_le_bytes([body[0], body[1]]) as usize;
                let counts_end = 2 + npolys * 2;
                if body.len() < counts_end {
                    return None;
                }
                let mut counts = Vec::with_capacity(npolys);
                let mut total_pts = 0usize;
                for i in 0..npolys {
                    let c = u16::from_le_bytes([body[2 + i * 2], body[3 + i * 2]]) as usize;
                    counts.push(c);
                    total_pts += c;
                }
                if body.len() < counts_end + total_pts * 4 {
                    return None;
                }
                let mut d = String::new();
                let mut p_off = counts_end;
                for c in counts {
                    for i in 0..c {
                        let x = i16::from_le_bytes([body[p_off], body[p_off + 1]]);
                        let y = i16::from_le_bytes([body[p_off + 2], body[p_off + 3]]);
                        p_off += 4;
                        if i == 0 {
                            d.push_str(&format!("M{x} {y}"));
                        } else {
                            d.push_str(&format!(" L{x} {y}"));
                        }
                    }
                    if c > 0 {
                        d.push_str(" Z ");
                    }
                }
                if !d.is_empty() {
                    let stroke = if cur_pen.style == 5 { "none" } else { &cur_pen.color };
                    let fill = if cur_brush.style == 1 { "none" } else { &cur_brush.color };
                    let sw = cur_pen.width.abs().max(1);
                    let fill_rule = if poly_fill_mode == 2 { "nonzero" } else { "evenodd" };
                    push_elem(
                        &mut elems,
                        format!(
                            "<path d=\"{}\" fill=\"{fill}\" fill-rule=\"{fill_rule}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                            d.trim_end()
                        ),
                        cur_clip,
                    );
                }
            }
            0x0817 | 0x0830 | 0x081A => {
                // META_ARC / META_CHORD / META_PIE: (yEnd, xEnd, yStart, xStart, bottom, right, top, left)
                if body.len() >= 16 {
                    used_extended = true;
                    let ey_r = i16::from_le_bytes([body[0], body[1]]) as f64;
                    let ex_r = i16::from_le_bytes([body[2], body[3]]) as f64;
                    let sy_r = i16::from_le_bytes([body[4], body[5]]) as f64;
                    let sx_r = i16::from_le_bytes([body[6], body[7]]) as f64;
                    let b = i16::from_le_bytes([body[8], body[9]]) as f64;
                    let r = i16::from_le_bytes([body[10], body[11]]) as f64;
                    let t = i16::from_le_bytes([body[12], body[13]]) as f64;
                    let l = i16::from_le_bytes([body[14], body[15]]) as f64;
                    let cx = (l + r) * 0.5;
                    let cy = (t + b) * 0.5;
                    let rx = (r - l).abs() * 0.5;
                    let ry = (b - t).abs() * 0.5;
                    if rx > 0.0 && ry > 0.0 {
                        let a1 = ((sy_r - cy) / ry).atan2((sx_r - cx) / rx);
                        let a2 = ((ey_r - cy) / ry).atan2((ex_r - cx) / rx);
                        let x1 = cx + rx * a1.cos();
                        let y1 = cy + ry * a1.sin();
                        let x2 = cx + rx * a2.cos();
                        let y2 = cy + ry * a2.sin();
                        let mut sweep = a1 - a2;
                        if sweep <= 0.0 {
                            sweep += std::f64::consts::TAU;
                        }
                        let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
                        let d = match rfn {
                            0x081A => format!(
                                "M{cx:.2} {cy:.2} L{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} 0 {x2:.2} {y2:.2} Z"
                            ),
                            0x0830 => format!(
                                "M{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} 0 {x2:.2} {y2:.2} Z"
                            ),
                            _ => format!(
                                "M{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} 0 {x2:.2} {y2:.2}"
                            ),
                        };
                        let stroke = if cur_pen.style == 5 { "none" } else { &cur_pen.color };
                        let fill = if rfn == 0x0817 || cur_brush.style == 1 {
                            "none"
                        } else {
                            &cur_brush.color
                        };
                        let sw = cur_pen.width.abs().max(1);
                        push_elem(
                            &mut elems,
                            format!(
                                "<path d=\"{d}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>"
                            ),
                            cur_clip,
                        );
                    }
                }
            }
            0x041B | 0x0418 | 0x061C => {
                // META_RECTANGLE / META_ELLIPSE / META_ROUNDRECT
                let min_len = if rfn == 0x061C { 12 } else { 8 };
                if body.len() >= min_len {
                    let (eh, ew, off) = if rfn == 0x061C {
                        used_extended = true;
                        (
                            i16::from_le_bytes([body[0], body[1]]).abs() as f64 / 2.0,
                            i16::from_le_bytes([body[2], body[3]]).abs() as f64 / 2.0,
                            4,
                        )
                    } else {
                        if rfn == 0x0418 {
                            used_extended = true;
                        }
                        (0.0, 0.0, 0)
                    };
                    let b = i16::from_le_bytes([body[off], body[off + 1]]) as i32;
                    let r = i16::from_le_bytes([body[off + 2], body[off + 3]]) as i32;
                    let t = i16::from_le_bytes([body[off + 4], body[off + 5]]) as i32;
                    let l = i16::from_le_bytes([body[off + 6], body[off + 7]]) as i32;
                    let x = l.min(r);
                    let y = t.min(b);
                    let w = (r - l).abs();
                    let h = (b - t).abs();
                    let stroke = if cur_pen.style == 5 { "none" } else { &cur_pen.color };
                    let fill = if cur_brush.style == 1 { "none" } else { &cur_brush.color };
                    let sw = cur_pen.width.abs().max(1);
                    let elem = if rfn == 0x0418 {
                        let cx = x as f64 + w as f64 / 2.0;
                        let cy = y as f64 + h as f64 / 2.0;
                        format!(
                            "<ellipse cx=\"{cx:.1}\" cy=\"{cy:.1}\" rx=\"{:.1}\" ry=\"{:.1}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                            w as f64 / 2.0,
                            h as f64 / 2.0
                        )
                    } else if rfn == 0x061C {
                        format!(
                            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{ew:.1}\" ry=\"{eh:.1}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>"
                        )
                    } else {
                        format!(
                            "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{fill}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>"
                        )
                    };
                    push_elem(&mut elems, elem, cur_clip);
                }
            }
            0x0A32 | 0x0521 => {
                // META_EXTTEXTOUT / META_TEXTOUT
                if cur_font.escapement != 0 {
                    return None;
                }
                let mut text_clip = cur_clip;
                let (rec_x, rec_y, raw_bytes, dx_vals) = if rfn == 0x0A32 {
                    if body.len() < 8 {
                        return None;
                    }
                    let y = i16::from_le_bytes([body[0], body[1]]) as i32;
                    let x = i16::from_le_bytes([body[2], body[3]]) as i32;
                    let nch = u16::from_le_bytes([body[4], body[5]]) as usize;
                    let opts = u16::from_le_bytes([body[6], body[7]]);
                    let has_rect = (opts & 0x06) != 0;
                    let off = 8 + if has_rect { 8 } else { 0 };
                    if off + nch > body.len() {
                        return None;
                    }
                    if has_rect {
                        let left = i16::from_le_bytes([body[8], body[9]]) as i32;
                        let top = i16::from_le_bytes([body[10], body[11]]) as i32;
                        let right = i16::from_le_bytes([body[12], body[13]]) as i32;
                        let bottom = i16::from_le_bytes([body[14], body[15]]) as i32;
                        let x = left.min(right);
                        let y = top.min(bottom);
                        let w = (right - left).abs();
                        let h = (bottom - top).abs();
                        if (opts & 0x02) != 0 && bk_mode == 2 && w > 0 && h > 0 {
                            push_elem(
                                &mut elems,
                                format!("<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{bk_color}\" stroke=\"none\"/>"),
                                cur_clip,
                            );
                        }
                        // ETO_CLIPPED applies to this text record's glyphs only.
                        if (opts & 0x04) != 0 {
                            text_clip = Some(add_rect_clip(&mut defs, cur_clip, (x, y, w, h)));
                        }
                    }
                    // [MS-WMF] §2.3.3.5: опциональный массив Dx (по i16 на символ) следует за выровненным текстом
                    let dx_off = off + nch + (nch & 1);
                    let dx = if nch > 0 && dx_off + nch * 2 <= body.len() {
                        let mut v = Vec::with_capacity(nch);
                        for i in 0..nch {
                            let d = i16::from_le_bytes([
                                body[dx_off + i * 2],
                                body[dx_off + i * 2 + 1],
                            ]) as i32;
                            v.push(d);
                        }
                        Some(v)
                    } else {
                        None
                    };
                    (x, y, &body[off..off + nch], dx)
                } else {
                    if body.len() < 2 {
                        return None;
                    }
                    let nch = u16::from_le_bytes([body[0], body[1]]) as usize;
                    let pad = nch + (nch & 1);
                    if 2 + pad + 4 > body.len() {
                        return None;
                    }
                    let y = i16::from_le_bytes([body[2 + pad], body[3 + pad]]) as i32;
                    let x = i16::from_le_bytes([body[4 + pad], body[5 + pad]]) as i32;
                    (x, y, &body[2..2 + nch], None)
                };
                // [MS-WMF] §2.1.2.3 TA_UPDATECP (0x0001): при активном флаге используется
                // текущая позиция пера (cur_x, cur_y), а не координаты (x, y) из записи.
                let update_cp = (text_align & 0x0001) != 0;
                let (x, y) = if update_cp {
                    (cur_x, cur_y)
                } else {
                    (rec_x, rec_y)
                };

                let face_low = cur_font.face.to_ascii_lowercase();
                if face_low.contains("wingding") || face_low.contains("webding") {
                    return None;
                }
                let is_mt_extra = face_low.contains("mt extra");
                let is_euclid_math_one = face_low == "euclid math one";
                let is_symbol =
                    !is_mt_extra && !is_euclid_math_one && (face_low == "symbol" || cur_font.charset == 2);
                let use_cp1252 = cur_font.charset == 0
                    && !cur_font.face.is_empty()
                    && !raw_bytes.iter().any(|&b| b >= 0xC0);
                let mut decoded = String::with_capacity(raw_bytes.len() * 2);
                for &b in raw_bytes {
                    if is_mt_extra {
                        decoded.push(decode_mt_extra_byte(b)?);
                    } else if is_euclid_math_one {
                        decoded.push(decode_euclid_math_one_byte(b)?);
                    } else if is_symbol {
                        decoded.push(decode_symbol_byte(b)?);
                    } else if use_cp1252 {
                        decoded.push(decode_cp1252_byte(b));
                    } else {
                        decoded.push(decode_cp1251_byte(b));
                    }
                }
                if decoded.is_empty() {
                    continue;
                }
                has_text = true;

                let fsz = if cur_font.height < 0 {
                    -cur_font.height as f64
                } else if cur_font.height > 0 {
                    (cur_font.height as f64) * 0.85
                } else {
                    16.0
                };
                // В GDI TA_BASELINE = 0x18 (биты 3 и 4), TA_BOTTOM = 0x08, TA_TOP = 0x00
                let v_align = text_align & 0x18;
                let y_svg = if v_align == 0x18 {
                    y as f64
                } else if v_align == 0x08 {
                    (y as f64) - fsz * 0.20
                } else {
                    (y as f64) + fsz * 0.88
                };
                let h_align = text_align & 0x06;
                let anchor = match h_align {
                    0x06 => "middle",
                    0x02 => "end",
                    _ => "start",
                };
                let has_math_piece = decoded
                    .chars()
                    .any(|c| ('\u{2320}'..='\u{23FF}').contains(&c));
                let svg_family_raw = if has_math_piece || is_euclid_math_one {
                    "Cambria Math, STIX Two Math, DejaVu Math TeX Gyre, Segoe UI Symbol, Liberation Serif, Times New Roman"
                } else if is_symbol || is_mt_extra || face_low == "system" || face_low.is_empty() {
                    "Times New Roman"
                } else {
                    cur_font.face.as_str()
                };
                let svg_family = svg_font_family_stack(svg_family_raw);
                let weight_attr = if cur_font.weight >= 600 { " font-weight=\"bold\"" } else { "" };
                let style_attr = if cur_font.italic { " font-style=\"italic\"" } else { "" };
                // LOGFONT width scales the glyph outlines. ExtTextOut advances
                // already give the distance between origins in logical units.
                let x_scale = if cur_font.width > 0 && fsz > 1.0 {
                    let sx = (cur_font.width as f64 / (fsz * 0.45)).clamp(0.28, 2.0);
                    (sx < 0.85 || sx > 1.18).then_some(sx)
                } else {
                    None
                };
                let draw_text = |elems: &mut Vec<String>, x: i32, text: &str| {
                    let scale_attr = x_scale.map_or_else(String::new, |sx| {
                        format!(" transform=\"translate({x} 0) scale({sx:.3} 1) translate({} 0)\"", -x)
                    });
                    push_elem(
                        elems,
                        format!(
                            "<text x=\"{x}\" y=\"{y_svg:.1}\" font-family=\"{svg_family}\" font-size=\"{fsz:.1}\"{weight_attr}{style_attr}{scale_attr} text-anchor=\"{anchor}\" fill=\"{text_color}\" xml:space=\"preserve\">{}</text>",
                            xml_escape(text),
                        ),
                        text_clip,
                    );
                };

                if let Some(dx) = dx_vals {
                    let mut cx = x;
                    for (ch, step) in decoded.chars().zip(dx) {
                        draw_text(&mut elems, cx, ch.encode_utf8(&mut [0; 4]));
                        cx += step;
                    }
                    if update_cp {
                        cur_x = cx;
                    }
                } else {
                    draw_text(&mut elems, x, &decoded);
                    if update_cp {
                        cur_x = x + ((decoded.chars().count() as f64) * fsz * 0.55 * x_scale.unwrap_or(1.0)).round() as i32;
                    }
                }
            }
            _ => {
                // Неподдерживаемая запись (растр, дуги, сложный клиппинг и т.д.) -> fallback на GDI+ PNG
                return None;
            }
        }
    }

    let native_svg_supported = polygon_fills_only || (has_text && !used_extended);
    if elems.is_empty() || (!pure_rust_mode && !native_svg_supported) {
        return None;
    }

    let (vx, vy, vw, vh) = if let (Some((ox, oy)), Some((ex, ey))) = (win_org, win_ext) {
        if ex == 0 || ey == 0 {
            return None;
        }
        (ox.min(ox + ex), oy.min(oy + ey), ex.abs(), ey.abs())
    } else if let Some((l, t, r, b)) = aldus_box {
        let w = (r - l).abs();
        let h = (b - t).abs();
        if w == 0 || h == 0 {
            return None;
        }
        (l.min(r), t.min(b), w, h)
    } else {
        return None;
    };

    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"{vx} {vy} {vw} {vh}\" width=\"{vw}\" height=\"{vh}\" preserveAspectRatio=\"none\">\n"
    );
    if !defs.is_empty() {
        svg.push_str("<defs>\n");
        for d in defs {
            svg.push_str(&d);
            svg.push('\n');
        }
        svg.push_str("</defs>\n");
    }
    for e in elems {
        svg.push_str(&e);
        svg.push('\n');
    }
    svg.push_str("</svg>\n");
    Some(svg.into_bytes())
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= input.len() {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8) | (input[i + 2] as u32);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = input.len() - i;
    if rem == 1 {
        let n = (input[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((input[i] as u32) << 16) | ((input[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

const DIB_LIMIT: usize = 64 * 1024 * 1024;
const SRCCOPY: u32 = 0x00CC_0020;
const SRCPAINT: u32 = 0x00EE_0086;
const SRCAND: u32 = 0x0088_00C6;

fn emf_dword(record: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        record.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

const DEFAULT_EMF_PALETTE: [[u8; 3]; 20] = [
    [0, 0, 0],
    [128, 0, 0],
    [0, 128, 0],
    [128, 128, 0],
    [0, 0, 128],
    [128, 0, 128],
    [0, 128, 128],
    [192, 192, 192],
    [192, 220, 192],
    [166, 202, 240],
    [255, 251, 240],
    [160, 160, 164],
    [128, 128, 128],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [0, 0, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

fn palette_entries(
    record: &[u8],
    offset: usize,
    count: usize,
) -> Option<impl Iterator<Item = [u8; 3]> + '_> {
    let end = offset.checked_add(count.checked_mul(4)?)?;
    Some(
        record
            .get(offset..end)?
            .chunks_exact(4)
            .map(|p| [p[0], p[1], p[2]]),
    )
}

fn decode_emf_dib(
    header: &[u8],
    pixels: &[u8],
    usage: u32,
    palette: &[[u8; 3]],
) -> Option<(image::DynamicImage, bool)> {
    use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, codecs::bmp::BmpDecoder};
    use std::io::Cursor;

    let info_size = emf_dword(header, 0)? as usize;
    let core = info_size == 12;
    if !(core || info_size >= 40) || info_size > header.len() || usage > 2 {
        return None;
    }
    let compression = if core { 0 } else { emf_dword(header, 16)? };
    let bottom_up = core || emf_dword(header, 8)? as i32 > 0;
    if matches!(compression, 4 | 5) {
        let format = if compression == 4 {
            ImageFormat::Jpeg
        } else {
            ImageFormat::Png
        };
        let mut reader = ImageReader::with_format(Cursor::new(pixels), format);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(DIB_LIMIT as u64);
        reader.limits(limits);
        let decoder = reader.into_decoder().ok()?;
        if decoder.total_bytes() > DIB_LIMIT as u64 {
            return None;
        }
        return Some((DynamicImage::from_decoder(decoder).ok()?, false));
    }

    let bpp_offset = if core { 10 } else { 14 };
    let bpp = u16::from_le_bytes(header.get(bpp_offset..bpp_offset + 2)?.try_into().ok()?);
    let masks = usize::from(info_size == 40 && compression == 3) * 12;
    let table_start = info_size.checked_add(masks)?;
    let info = header.get(..table_start)?;
    let stored_colors = if core {
        0
    } else {
        emf_dword(header, 32)? as usize
    };
    let colors = if matches!(bpp, 1 | 2 | 4 | 8) {
        if stored_colors == 0 {
            1usize << bpp
        } else {
            stored_colors
        }
    } else {
        0
    };
    if colors > 256 || (usage == 2 && colors == 0) {
        return None;
    }
    let entry_size = if core { 3 } else { 4 };
    let mut dib = vec![0; 14];
    dib.extend_from_slice(info);
    match usage {
        0 => dib.extend_from_slice(header.get(table_start..table_start + colors * entry_size)?),
        1 => {
            let indexes = header.get(table_start..table_start + colors * 2)?;
            for index in indexes.chunks_exact(2) {
                let index = u16::from_le_bytes(index.try_into().ok()?) as usize;
                let &[r, g, b] = palette.get(index)?;
                dib.extend_from_slice(&[b, g, r, 0][..entry_size]);
            }
        }
        2 => {
            for index in 0..colors {
                let [r, g, b] = palette.get(index).copied().unwrap_or_default();
                dib.extend_from_slice(&[b, g, r, 0][..entry_size]);
            }
        }
        _ => return None,
    }

    // BmiSrc and BitsSrc are independent ranges. Keep their boundary explicit
    // even when the record contains padding or ancillary bitmap metadata.
    let pixel_offset = dib.len() as u32;
    dib[0..2].copy_from_slice(b"BM");
    dib[2..6].copy_from_slice(&(pixel_offset + pixels.len() as u32).to_le_bytes());
    dib[10..14].copy_from_slice(&pixel_offset.to_le_bytes());
    dib.extend_from_slice(pixels);
    let decoder = BmpDecoder::new(Cursor::new(dib)).ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || decoder.total_bytes() > DIB_LIMIT as u64 {
        return None;
    }
    let bitmap = DynamicImage::from_decoder(decoder).ok()?;
    // StretchDIBits transfers RGB. Per-pixel alpha is used by AlphaBlend.
    let bitmap = if bitmap.color().has_alpha() {
        DynamicImage::ImageRgb8(bitmap.into_rgb8())
    } else {
        bitmap
    };
    Some((bitmap, bottom_up))
}

struct DibAxis {
    start: u32,
    len: u32,
    dest: f64,
    span: f64,
    mirror: bool,
}

fn dib_axis(source: [i32; 2], dest: [i32; 2], limit: u32, bottom_up: bool) -> Option<DibAxis> {
    let [src, src_len] = source.map(i64::from);
    let [dst, dst_len] = dest.map(i64::from);
    if src_len == 0 || dst_len == 0 {
        return None;
    }
    // A negative extent starts at the anchor pixel and counts backwards.
    let low = src + (src_len + 1).min(0);
    let count = src_len.abs();
    let limit = i64::from(limit);
    let low = if bottom_up { limit - low - count } else { low };
    let high = low + count;
    let start = low.max(0);
    let end = high.min(limit);
    if start >= end {
        return None;
    }
    let mirror = (src_len < 0) != (dst_len < 0);
    let clipped = if mirror { high - end } else { start - low };
    let scale = dst_len.abs() as f64 / count as f64;
    Some(DibAxis {
        start: start as u32,
        len: (end - start) as u32,
        dest: (dst + (dst_len + 1).min(0)) as f64 + clipped as f64 * scale,
        span: (end - start) as f64 * scale,
        mirror,
    })
}

struct DibImage {
    rect: [f64; 4],
    bitmap: image::DynamicImage,
}

impl DibImage {
    fn svg(&self) -> Option<String> {
        use std::io::Cursor;

        let [x, y, width, height] = self.rect;
        let mut png = Cursor::new(Vec::new());
        self.bitmap
            .write_to(&mut png, image::ImageFormat::Png)
            .ok()?;
        let encoded = base64_encode(&png.into_inner());
        Some(format!(
            r#"<image x="{x}" y="{y}" width="{width}" height="{height}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
        ))
    }
}

/// Packed RGB DIBs carried directly in a WMF record.
fn read_packed_wmf_dib(function: u16, record: &[u8]) -> Option<DibImage> {
    use image::{DynamicImage, ImageDecoder, codecs::bmp::BmpDecoder};
    use std::io::Cursor;

    fn coord(record: &[u8], offset: usize) -> Option<i32> {
        let value = i16::from_le_bytes(record.get(offset..offset + 2)?.try_into().ok()?);
        Some(i32::from(value))
    }

    if emf_dword(record, 0)? != SRCCOPY {
        return None;
    }
    let word = |offset| coord(record, offset);
    let (source, dest, dib) = match function {
        0x0940 => {
            let (width, height) = (word(10)?, word(8)?);
            (
                [word(6)?, word(4)?, width, height],
                [word(14)?, word(12)?, width, height],
                record.get(16..)?,
            )
        }
        0x0B41 | 0x0F43 => {
            let first = if function == 0x0F43 {
                // The palette-index forms require the current logical palette.
                if word(4)? != 0 {
                    return None;
                }
                6
            } else {
                4
            };
            (
                [word(first + 6)?, word(first + 4)?, word(first + 2)?, word(first)?],
                [word(first + 14)?, word(first + 12)?, word(first + 10)?, word(first + 8)?],
                record.get(first + 16..)?,
            )
        }
        _ => return None,
    };
    if dib.len() > DIB_LIMIT {
        return None;
    }
    let header_size = emf_dword(dib, 0)?;
    let bottom_up = function == 0x0F43
        && (header_size == 12 || emf_dword(dib, 8)? as i32 > 0);
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    if decoder.total_bytes() > DIB_LIMIT as u64 {
        return None;
    }
    let bitmap = DynamicImage::from_decoder(decoder).ok()?;
    layout_dib_bitmap(bitmap, source, dest, bottom_up)
}

/// MS-EMF 2.3.1.7, and the identity source transform form of EMR_STRETCHBLT.
fn read_stretch_dib(record: &[u8], palette: &[[u8; 3]]) -> Option<DibImage> {
    let field = |offset| emf_dword(record, offset);
    let coord = |offset| field(offset).map(|word| word as i32);
    let is_dib = field(0)? == 81;
    let (fixed, ranges, usage, src, dest_extent) = if is_dib {
        (80, 48, 64, [32, 36, 40, 44], [72, 76])
    } else if field(0)? == 77
        && [
            field(52)?,
            field(56)?,
            field(60)?,
            field(64)?,
            field(68)?,
            field(72)?,
        ] == [1.0f32.to_bits(), 0, 0, 1.0f32.to_bits(), 0, 0]
    {
        (108, 84, 80, [44, 48, 100, 104], [32, 36])
    } else {
        return None;
    };
    let range = |offset, limit| {
        let start = field(offset)? as usize;
        let len = field(offset + 4)? as usize;
        if start < fixed || len == 0 || len > limit {
            return None;
        }
        Some(start..start.checked_add(len)?)
    };
    let bmi = range(ranges, 128 * 1024)?;
    let bits = range(ranges + 8, DIB_LIMIT)?;
    if bmi.start < bits.end && bits.start < bmi.end {
        return None;
    }
    let (bitmap, bottom_up) =
        decode_emf_dib(record.get(bmi)?, record.get(bits)?, field(usage)?, palette)?;
    layout_dib_bitmap(
        bitmap,
        [coord(src[0])?, coord(src[1])?, coord(src[2])?, coord(src[3])?],
        [coord(24)?, coord(28)?, coord(dest_extent[0])?, coord(dest_extent[1])?],
        is_dib && bottom_up,
    )
}

fn layout_dib_bitmap(
    bitmap: image::DynamicImage,
    source: [i32; 4],
    dest: [i32; 4],
    bottom_up: bool,
) -> Option<DibImage> {
    let [sx, sy, sw, sh] = source;
    let [dx, dy, dw, dh] = dest;
    let x = dib_axis([sx, sw], [dx, dw], bitmap.width(), false)?;
    let y = dib_axis([sy, sh], [dy, dh], bitmap.height(), bottom_up)?;
    let mut bitmap = if x.len == bitmap.width() && y.len == bitmap.height() {
        bitmap
    } else {
        bitmap.crop_imm(x.start, y.start, x.len, y.len)
    };
    if x.mirror {
        bitmap = bitmap.fliph();
    }
    if y.mirror {
        bitmap = bitmap.flipv();
    }
    Some(DibImage {
        rect: [x.dest, y.dest, x.span, y.span],
        bitmap,
    })
}

/// OR-ing a binary mask followed by AND-ing the matching color image copies
/// the source on the white parts of the mask and preserves the other pixels.
fn masked_stretch_dib(mask: &[u8], source: &[u8], palette: &[[u8; 3]]) -> Option<DibImage> {
    if emf_dword(source, 0)? != 81 || emf_dword(source, 68)? != SRCAND {
        return None;
    }
    let mask = read_stretch_dib(mask, palette)?;
    let source = read_stretch_dib(source, palette)?;
    if mask.rect != source.rect
        || mask.bitmap.width() != source.bitmap.width()
        || mask.bitmap.height() != source.bitmap.height()
    {
        return None;
    }
    let mask = mask.bitmap.into_rgb8();
    let mut bitmap = source.bitmap.into_rgba8();
    for (pixel, mask) in bitmap.pixels_mut().zip(mask.pixels()) {
        match mask.0 {
            [255, 255, 255] => {}
            [0, 0, 0] if pixel.0 == [255, 255, 255, 255] => pixel.0 = [0; 4],
            _ => return None,
        }
    }
    Some(DibImage {
        rect: source.rect,
        bitmap: image::DynamicImage::ImageRgba8(bitmap),
    })
}

/// Decode an EMF+ bitmap object (uncompressed 24/32bpp BGR/BGRA or compressed PNG/JPEG/BMP).
fn emf_plus_bitmap(data: &[u8]) -> Option<image::RgbaImage> {
    let field = |offset: usize| Some(u32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?));
    if field(4)? != 1 {
        return None; // ImageDataTypeBitmap
    }
    let bitmap_type = field(24)?;
    if bitmap_type == 1 {
        // BitmapDataTypeCompressed: embedded PNG/JPEG/BMP/GIF/TIFF after 28-byte header
        let payload = data.get(28..)?;
        if payload.is_empty() || payload.len() > 64 * 1024 * 1024 {
            return None;
        }
        return image::load_from_memory(payload).ok().map(|img| img.to_rgba8());
    }
    if bitmap_type != 0 {
        return None; // BitmapDataTypePixel
    }
    let (width, height, stride) = (field(8)?, field(12)?, field(16)?);
    let format = field(20)?;
    let bpp: u32 = match format {
        0x0002_1808 => 3, // PixelFormat24bppRGB (BGR in memory)
        0x0002_2009 | 0x0026_200A | 0x000E_200B => 4,
        _ => return None,
    };
    let row_bytes = width.checked_mul(bpp)?;
    let size = stride.checked_mul(height)?;
    if width == 0 || height == 0 || stride < row_bytes || stride % 4 != 0 || size > 64 * 1024 * 1024 {
        return None;
    }
    let pixels = data.get(28..28 + size as usize)?;
    let mut rgba = Vec::with_capacity((width.checked_mul(4)?.checked_mul(height)?) as usize);
    for row in pixels.chunks_exact(stride as usize) {
        if bpp == 3 {
            for pixel in row[..row_bytes as usize].chunks_exact(3) {
                rgba.extend([pixel[2], pixel[1], pixel[0], 255]);
            }
        } else {
            for pixel in row[..row_bytes as usize].chunks_exact(4) {
                let alpha = if format == 0x0002_2009 { 255 } else { pixel[3] };
                let channel = |value| match (format, alpha) {
                    (0x000E_200B, 0) => 0,
                    (0x000E_200B, alpha) => {
                        let alpha = u32::from(alpha);
                        ((u32::from(value) * 255 + alpha / 2) / alpha).min(255) as u8
                    }
                    _ => value,
                };
                rgba.extend([channel(pixel[2]), channel(pixel[1]), channel(pixel[0]), alpha]);
            }
        }
    }
    image::RgbaImage::from_raw(width, height, rgba)
}

/// Recover a single bitmap painting operation in an EMF+ comment stream.
/// The ordinary EMF interpreter handles files with a classic drawing stream.
fn emf_plus_bitmap_element(comments: &[&[u8]]) -> Option<String> {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    let mut images: Vec<Option<Vec<u8>>> = vec![None; 64];
    let mut pending_len: [usize; 64] = [0; 64];
    let mut output = None;
    let mut page_scale = 1.0;
    for &comment in comments {
        let mut records = comment;
        while !records.is_empty() {
            let word = |offset: usize| Some(u32::from_le_bytes(records.get(offset..offset + 4)?.try_into().ok()?));
            let kind = word(0)? as u16;
            let flags = (word(0)? >> 16) as u16;
            let size = word(4)? as usize;
            let data_size = word(8)? as usize;
            let data = records.get(..size)?.get(12..12usize.checked_add(data_size)?)?;
            let field = |offset: usize| Some(u32::from_le_bytes(data.get(offset..offset + 4)?.try_into().ok()?));
            let float = |offset| field(offset).map(|bits| f64::from(f32::from_bits(bits))).filter(|v| v.is_finite());
            let object_id = usize::from(flags & 0xff);
            match kind {
                0x4001 | 0x4002 | 0x401E..=0x4024 => (), // Header, EOF, rendering quality
                0x4009 if output.is_none() && field(0)? >> 24 == 0 => (), // Transparent clear
                0x4030 if flags as u8 == 2 => page_scale = float(0)?, // UnitTypePixel
                0x4008 if (flags & 0x7f00) == 0x0500 => {
                    let slot = images.get_mut(object_id)?;
                    if (flags & 0x8000) != 0 {
                        // MS-EMFPLUS §2.2.1.1: EmfPlusContinuedObjectRecord
                        let total = field(0)? as usize;
                        if total > 64 * 1024 * 1024 {
                            return None;
                        }
                        let chunk = data.get(4..)?;
                        let buf = if pending_len[object_id] == total && slot.is_some() {
                            slot.as_mut().unwrap()
                        } else {
                            pending_len[object_id] = total;
                            *slot = Some(Vec::with_capacity(total.min(1024 * 1024)));
                            slot.as_mut().unwrap()
                        };
                        if buf.len().saturating_add(chunk.len()) > 64 * 1024 * 1024 {
                            return None;
                        }
                        buf.extend_from_slice(chunk);
                    } else if pending_len[object_id] > 0 && slot.is_some() {
                        let buf = slot.as_mut().unwrap();
                        buf.extend_from_slice(data);
                        pending_len[object_id] = 0;
                    } else {
                        pending_len[object_id] = 0;
                        *slot = Some(data.to_vec());
                    }
                }
                0x4008 if (flags & 0x7f00) == 0x0800 => {
                    // Image attributes control samples outside the source rectangle.
                    *images.get_mut(object_id)? = None;
                    pending_len[object_id] = 0;
                }
                0x401A if output.is_none() && field(4)? == 2 && page_scale > 0.0 => {
                    let bitmap = emf_plus_bitmap(images.get(object_id)?.as_deref()?)?;
                    let pixel = |offset| {
                        let v = float(offset)?;
                        (v >= 0.0 && v <= f64::from(u32::MAX) && v.fract() == 0.0).then_some(v as u32)
                    };
                    let (sx, sy, sw, sh) = (pixel(8)?, pixel(12)?, pixel(16)?, pixel(20)?);
                    if sw == 0 || sh == 0 || sx.checked_add(sw)? > bitmap.width() || sy.checked_add(sh)? > bitmap.height() {
                        return None;
                    }
                    let dest = |index: usize| {
                        let coordinate = if flags & 0x4000 != 0 {
                            let offset = 24 + 2 * index;
                            f64::from(i16::from_le_bytes(data.get(offset..offset + 2)?.try_into().ok()?))
                        } else {
                            float(24 + 4 * index)?
                        };
                        let v = coordinate * page_scale;
                        (v.abs() <= 500_000.0).then_some(v)
                    };
                    let (x, y, w, h) = (dest(0)?, dest(1)?, dest(2)?, dest(3)?);
                    if w <= 0.0 || h <= 0.0 {
                        return None;
                    }
                    let mut png = Vec::new();
                    let view = image::imageops::crop_imm(&bitmap, sx, sy, sw, sh);
                    PngEncoder::new(&mut png).write_image(view.to_image().as_raw(), sw, sh, ExtendedColorType::Rgba8).ok()?;
                    let encoded = base64_encode(&png);
                    output = Some(format!(r#"<image x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#));
                }
                _ => return None,
            }
            records = &records[size..];
        }
    }
    output
}

#[derive(Clone, Copy)]
struct EmfViewport {
    anisotropic: bool,
    window_origin: [f64; 2],
    viewport_origin: [f64; 2],
    window_extent: [f64; 2],
    viewport_extent: [f64; 2],
}

impl Default for EmfViewport {
    fn default() -> Self {
        Self {
            anisotropic: false,
            window_origin: [0.0; 2],
            viewport_origin: [0.0; 2],
            window_extent: [1.0; 2],
            viewport_extent: [1.0; 2],
        }
    }
}

impl EmfViewport {
    fn device_transform(self) -> [f64; 6] {
        // MS-EMF: SetWindowOrgEx / SetViewportOrgEx apply in all mapping modes
        // including default MM_TEXT; only anisotropic/isotropic modes scale extents.
        let (sx, sy) = if self.anisotropic {
            (
                self.viewport_extent[0] / self.window_extent[0],
                self.viewport_extent[1] / self.window_extent[1],
            )
        } else {
            (1.0, 1.0)
        };
        let dx = self.viewport_origin[0] - self.window_origin[0] * sx;
        let dy = self.viewport_origin[1] - self.window_origin[1] * sy;
        [sx, 0.0, 0.0, sy, dx, dy]
    }
}

#[derive(Clone)]
struct EmfFont {
    height: i32,
    escapement: i32,
    weight: i32,
    italic: bool,
    charset: u8,
    face: String,
}

impl Default for EmfFont {
    fn default() -> Self {
        Self {
            height: -16,
            escapement: 0,
            weight: 400,
            italic: false,
            charset: 0,
            face: "Times New Roman".to_string(),
        }
    }
}

#[derive(Clone)]
struct EmfPen {
    style: u32,
    width: f64,
    color: String,
    geometric: bool,
    dash: Option<String>,
}

impl Default for EmfPen {
    fn default() -> Self {
        Self {
            style: 0,
            width: 1.0,
            color: "#000000".to_string(),
            geometric: false,
            dash: None,
        }
    }
}

impl EmfPen {
    fn is_null(&self) -> bool {
        (self.style & 0x0F) == 5
    }

    fn stroke_attrs(&self, device_scale: f64, in_device_space: bool) -> String {
        if self.is_null() {
            return "stroke=\"none\"".to_string();
        }
        let scale = device_scale.max(0.01);
        let sw = if in_device_space {
            if self.geometric && self.width > 0.0 {
                (self.width * scale).max(0.5)
            } else {
                self.width.max(1.0)
            }
        } else if self.width <= 0.0 {
            (1.0 / scale).max(0.1)
        } else if self.geometric {
            self.width
        } else {
            (self.width / scale).max(0.1)
        };
        let cap = match self.style & 0x0F00 {
            0x0100 => "square",
            0x0200 => "butt",
            _ => "round",
        };
        let join = match self.style & 0xF000 {
            0x1000 => "bevel",
            0x2000 => "miter",
            _ => "round",
        };
        let mut out = format!(
            "stroke=\"{}\" stroke-width=\"{sw:.2}\" stroke-linecap=\"{cap}\" stroke-linejoin=\"{join}\"",
            self.color
        );
        if let Some(ref custom) = self.dash {
            out.push_str(&format!(" stroke-dasharray=\"{custom}\""));
        } else {
            let dash = match self.style & 0x0F {
                1 => Some(format!("{:.2} {:.2}", sw * 4.5, sw * 2.5)),
                2 => Some(format!("{:.2} {:.2}", sw * 1.5, sw * 2.0)),
                3 => Some(format!(
                    "{:.2} {:.2} {:.2} {:.2}",
                    sw * 4.5,
                    sw * 2.0,
                    sw * 1.5,
                    sw * 2.0
                )),
                4 => Some(format!(
                    "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                    sw * 4.5,
                    sw * 2.0,
                    sw * 1.5,
                    sw * 2.0,
                    sw * 1.5,
                    sw * 2.0
                )),
                _ => None,
            };
            if let Some(d) = dash {
                out.push_str(&format!(" stroke-dasharray=\"{d}\""));
            }
        }
        out
    }
}

#[derive(Clone)]
struct EmfBrush {
    style: u32,
    color: String,
}

impl Default for EmfBrush {
    fn default() -> Self {
        Self {
            style: 1, // BS_NULL
            color: "#ffffff".to_string(),
        }
    }
}

impl EmfBrush {
    fn is_null(&self) -> bool {
        self.style == 1
    }

    fn fill_attr(&self) -> &str {
        if self.is_null() {
            "none"
        } else {
            &self.color
        }
    }
}

#[derive(Clone)]
enum EmfObj {
    Font(EmfFont),
    Pen(EmfPen),
    Brush(EmfBrush),
}

#[derive(Clone)]
struct EmfDcState {
    xf: [f64; 6],
    viewport: EmfViewport,
    font: EmfFont,
    pen: EmfPen,
    brush: EmfBrush,
    text_color: String,
    bk_color: String,
    bk_mode: u32,
    poly_fill_mode: u32,
    text_align: u32,
    cur_x: i32,
    cur_y: i32,
    clip: Option<usize>,
    palette: Option<u32>,
    arc_dir_cw: bool,
}

/// Appends an elliptical arc to an SVG path using affine-invariant cubic Bezier segments
/// (each spanning <= pi/2), allowing exact rendering under arbitrary `device_xf` matrices.
#[allow(clippy::too_many_arguments)]
fn append_ellipse_arc_bezier(
    path_buf: &mut String,
    device_xf: [f64; 6],
    cx: f64,
    cy: f64,
    rx: f64,
    ry: f64,
    start_angle: f64,
    signed_sweep: f64,
    move_to_start: bool,
) {
    let apply = |x: f64, y: f64| -> (f64, f64) {
        (
            device_xf[0] * x + device_xf[2] * y + device_xf[4],
            device_xf[1] * x + device_xf[3] * y + device_xf[5],
        )
    };
    let steps = ((signed_sweep.abs() / std::f64::consts::FRAC_PI_2).ceil() as usize).clamp(1, 8);
    let dt = signed_sweep / (steps as f64);
    let k = (4.0 / 3.0) * (dt * 0.25).tan();
    let (sx, sy) = apply(cx + rx * start_angle.cos(), cy + ry * start_angle.sin());
    if move_to_start {
        path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
    } else {
        path_buf.push_str(&format!(" L{sx:.2} {sy:.2}"));
    }
    for i in 0..steps {
        let t0 = start_angle + dt * (i as f64);
        let t1 = t0 + dt;
        let (c0, s0) = (t0.cos(), t0.sin());
        let (c1, s1) = (t1.cos(), t1.sin());
        let p1x = cx + rx * (c0 - k * s0);
        let p1y = cy + ry * (s0 + k * c0);
        let p2x = cx + rx * (c1 + k * s1);
        let p2y = cy + ry * (s1 - k * c1);
        let p3x = cx + rx * c1;
        let p3y = cy + ry * s1;
        let (d1x, d1y) = apply(p1x, p1y);
        let (d2x, d2y) = apply(p2x, p2y);
        let (d3x, d3y) = apply(p3x, p3y);
        path_buf.push_str(&format!(" C{d1x:.2} {d1y:.2} {d2x:.2} {d2y:.2} {d3x:.2} {d3y:.2}"));
    }
}

fn bitblt_dib_image(rec: &[u8]) -> Option<String> {
    use image::{DynamicImage, ImageDecoder, ImageFormat, codecs::bmp::BmpDecoder};
    use std::io::Cursor;
    if rec.len() < 100 {
        return None;
    }
    let u32_at = |offset: usize| Some(u32::from_le_bytes(rec.get(offset..offset + 4)?.try_into().ok()?));
    let coord = |offset| u32_at(offset).map(|v| v as i32);
    if u32_at(40)? != 0x00CC_0020 || u32_at(80)? != 0 {
        return None;
    }
    let segment = |off, size| {
        let start = usize::try_from(u32_at(off)?).ok()?;
        let len = usize::try_from(u32_at(size)?).ok()?;
        if start < 100 || len == 0 {
            return None;
        }
        rec.get(start..start.checked_add(len)?)
    };
    let header = segment(84, 88)?;
    let bits = segment(92, 96)?;
    if header.len() > 128 * 1024 || bits.len() > 64 * 1024 * 1024 {
        return None;
    }
    let (x, y, dw, dh) = (coord(24)?, coord(28)?, coord(32)?, coord(36)?);
    let (sx, sy) = (u32::try_from(coord(44)?).ok()?, u32::try_from(coord(48)?).ok()?);
    if dw <= 0 || dh <= 0 {
        return None;
    }
    let mut dib = Vec::with_capacity(header.len() + bits.len());
    dib.extend_from_slice(header);
    dib.extend_from_slice(bits);
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    let (width, height) = decoder.dimensions();
    if decoder.total_bytes() > 64 * 1024 * 1024 || width <= sx || height <= sy {
        return None;
    }
    let cw = (dw as u32).min(width - sx);
    let ch = (dh as u32).min(height - sy);
    let bitmap = DynamicImage::from_decoder(decoder).ok()?.crop_imm(sx, sy, cw, ch);
    let mut png = Cursor::new(Vec::new());
    bitmap.write_to(&mut png, ImageFormat::Png).ok()?;
    let encoded = base64_encode(&png.into_inner());
    Some(format!(
        r#"<image x="{x}" y="{y}" width="{dw}" height="{dh}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
    ))
}

/// Decode an EMR_STRETCHBLT (type 77, MS-EMF §2.3.1.6) SRCCOPY DIB into an inline SVG `<image>`.
fn stretchblt_dib_image(rec: &[u8]) -> Option<String> {
    use image::{
        DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat,
        codecs::{bmp::BmpDecoder, png::PngEncoder},
    };
    use std::io::Cursor;

    if rec.len() < 108 {
        return None;
    }
    let u32_at = |offset: usize| Some(u32::from_le_bytes(rec.get(offset..offset + 4)?.try_into().ok()?));
    let coord = |offset| u32_at(offset).map(|v| v as i32);

    if u32_at(40)? != 0x00CC_0020 || u32_at(80)? != 0 {
        return None;
    }
    let (x, y, dw, dh) = (coord(24)?, coord(28)?, coord(32)?, coord(36)?);
    let (sx_raw, sy_raw) = (coord(44)?, coord(48)?);
    let (sw, sh) = (coord(100)?, coord(104)?);
    if dw == 0 || dh == 0 || sw <= 0 || sh <= 0 {
        return None;
    }
    let sx = u32::try_from(sx_raw).ok()?;
    let sy = u32::try_from(sy_raw).ok()?;
    let segment = |off, size| {
        let start = usize::try_from(u32_at(off)?).ok()?;
        let len = usize::try_from(u32_at(size)?).ok()?;
        if start < 108 || len == 0 {
            return None;
        }
        rec.get(start..start.checked_add(len)?)
    };
    let header = segment(84, 88)?;
    let bits = segment(92, 96)?;
    if header.len() < 40 || header.len() > 128 * 1024 || bits.len() > 64 * 1024 * 1024 {
        return None;
    }

    let rx = x.min(x.saturating_add(dw));
    let ry = y.min(y.saturating_add(dh));
    let rw_abs = dw.unsigned_abs();
    let rh_abs = dh.unsigned_abs();

    let h_u32 = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
    let h_i32 = |o: usize| i32::from_le_bytes(header[o..o + 4].try_into().unwrap());
    let bi_size = h_u32(0) as usize;
    let bi_width = h_i32(4);
    let bi_height = h_i32(8);
    let bi_bit_count = u16::from_le_bytes([header[14], header[15]]);
    let bi_compression = h_u32(16);

    // Direct opaque 32bpp BI_RGB / BI_BITFIELDS path (SRCCOPY ignores source alpha).
    if bi_size >= 40 && bi_bit_count == 32 && matches!(bi_compression, 0 | 3) && bi_width > 0 && bi_height != 0 {
        let width = bi_width as u32;
        let height = bi_height.unsigned_abs();
        let bottom_up = bi_height > 0;
        if width <= sx || height <= sy {
            return None;
        }
        let row_bytes = (width as usize).checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(height as usize)?;
        if total_bytes > 64 * 1024 * 1024 || bits.len() < total_bytes {
            return None;
        }
        let (r_mask, g_mask, b_mask) = if bi_compression == 3 && header.len() >= bi_size + 12 {
            let m = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
            (m(bi_size), m(bi_size + 4), m(bi_size + 8))
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
        };
        let extract = |px: u32, mask: u32| -> u8 {
            if mask == 0 {
                return 0;
            }
            let shift = mask.trailing_zeros();
            let bits_w = (mask >> shift).count_ones();
            let v = (px & mask) >> shift;
            if bits_w == 8 {
                v as u8
            } else if bits_w > 0 && bits_w < 8 {
                ((v * 255) / ((1u32 << bits_w) - 1)) as u8
            } else {
                (v & 0xFF) as u8
            }
        };
        let cw = (sw as u32).min(width - sx);
        let ch = (sh as u32).min(height - sy);
        let mut rgb = Vec::with_capacity((cw as usize).checked_mul(ch as usize)?.checked_mul(3)?);
        for dy in 0..ch {
            let img_y = sy + dy;
            let src_row = if bottom_up { height - 1 - img_y } else { img_y } as usize;
            let row = &bits[src_row * row_bytes..(src_row + 1) * row_bytes];
            for dx in 0..cw {
                let off = ((sx + dx) as usize) * 4;
                let px = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                rgb.extend_from_slice(&[extract(px, r_mask), extract(px, g_mask), extract(px, b_mask)]);
            }
        }
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&rgb, cw, ch, ExtendedColorType::Rgb8)
            .ok()?;
        let w = f64::from(rw_abs) * f64::from(cw) / f64::from(sw);
        let h = f64::from(rh_abs) * f64::from(ch) / f64::from(sh);
        let encoded = base64_encode(&png);
        return Some(format!(
            r#"<image x="{rx}" y="{ry}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
        ));
    }

    let mut dib = Vec::with_capacity(header.len() + bits.len());
    dib.extend_from_slice(header);
    dib.extend_from_slice(bits);
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    let (width, height) = decoder.dimensions();
    if decoder.total_bytes() > 64 * 1024 * 1024 || width <= sx || height <= sy {
        return None;
    }
    let cw = (sw as u32).min(width - sx);
    let ch = (sh as u32).min(height - sy);
    let bitmap = DynamicImage::from_decoder(decoder).ok()?.crop_imm(sx, sy, cw, ch);
    let mut png = Cursor::new(Vec::new());
    bitmap.write_to(&mut png, ImageFormat::Png).ok()?;
    let w = f64::from(rw_abs) * f64::from(cw) / f64::from(sw);
    let h = f64::from(rh_abs) * f64::from(ch) / f64::from(sh);
    let encoded = base64_encode(&png.into_inner());
    Some(format!(
        r#"<image x="{rx}" y="{ry}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
    ))
}

/// Decode an EMR_ALPHABLEND (type 114, MS-EMF §2.3.1.1) DIB with optional premultiplied alpha.
fn alphablend_dib_image(rec: &[u8]) -> Option<String> {
    use image::{
        DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat,
        codecs::{bmp::BmpDecoder, png::PngEncoder},
    };
    use std::io::Cursor;

    if rec.len() < 108 {
        return None;
    }
    let u32_at = |offset: usize| Some(u32::from_le_bytes(rec.get(offset..offset + 4)?.try_into().ok()?));
    let coord = |offset| u32_at(offset).map(|v| v as i32);

    let (x, y, dw, dh) = (coord(24)?, coord(28)?, coord(32)?, coord(36)?);
    let blend = u32_at(40)?;
    let blend_op = blend & 0xFF;
    let src_const_alpha = ((blend >> 16) & 0xFF) as u8;
    let alpha_format = ((blend >> 24) & 0xFF) as u8;
    if blend_op != 0 || src_const_alpha == 0 || dw <= 0 || dh <= 0 {
        return None;
    }
    let (sx_raw, sy_raw) = (coord(44)?, coord(48)?);
    let usage = u32_at(80)?;
    if usage != 0 {
        return None;
    }
    let (sw, sh) = (coord(100)?, coord(104)?);
    if sw <= 0 || sh <= 0 {
        return None;
    }
    let sx = u32::try_from(sx_raw).ok()?;
    let sy = u32::try_from(sy_raw).ok()?;
    let segment = |off, size| {
        let start = usize::try_from(u32_at(off)?).ok()?;
        let len = usize::try_from(u32_at(size)?).ok()?;
        if start < 108 || len == 0 {
            return None;
        }
        rec.get(start..start.checked_add(len)?)
    };
    let header = segment(84, 88)?;
    let bits = segment(92, 96)?;
    if header.len() < 40 || header.len() > 128 * 1024 || bits.len() > 64 * 1024 * 1024 {
        return None;
    }

    let h_u32 = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
    let h_i32 = |o: usize| i32::from_le_bytes(header[o..o + 4].try_into().unwrap());
    let bi_size = h_u32(0) as usize;
    let bi_width = h_i32(4);
    let bi_height = h_i32(8);
    let bi_bit_count = u16::from_le_bytes([header[14], header[15]]);
    let bi_compression = h_u32(16);

    // Direct 32bpp BI_RGB / BI_BITFIELDS path (correctly handles Windows premultiplied AC_SRC_ALPHA).
    if bi_size >= 40 && bi_bit_count == 32 && matches!(bi_compression, 0 | 3) && bi_width > 0 && bi_height != 0 {
        let width = bi_width as u32;
        let height = bi_height.unsigned_abs();
        let bottom_up = bi_height > 0;
        if width <= sx || height <= sy {
            return None;
        }
        let row_bytes = (width as usize).checked_mul(4)?;
        let total_bytes = row_bytes.checked_mul(height as usize)?;
        if total_bytes > 64 * 1024 * 1024 || bits.len() < total_bytes {
            return None;
        }
        let (r_mask, g_mask, b_mask) = if bi_compression == 3 && header.len() >= bi_size + 12 {
            let m = |o: usize| u32::from_le_bytes(header[o..o + 4].try_into().unwrap());
            (m(bi_size), m(bi_size + 4), m(bi_size + 8))
        } else {
            (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
        };
        let a_mask = {
            let rem = !(r_mask | g_mask | b_mask);
            if rem != 0 { rem } else { 0xFF00_0000 }
        };
        let extract = |px: u32, mask: u32| -> u8 {
            if mask == 0 {
                return 0;
            }
            let shift = mask.trailing_zeros();
            let bits_w = (mask >> shift).count_ones();
            let v = (px & mask) >> shift;
            if bits_w == 8 {
                v as u8
            } else if bits_w > 0 && bits_w < 8 {
                ((v * 255) / ((1u32 << bits_w) - 1)) as u8
            } else {
                (v & 0xFF) as u8
            }
        };
        let cw = (sw as u32).min(width - sx);
        let ch = (sh as u32).min(height - sy);
        let has_src_alpha = (alpha_format & 1) != 0;
        let mut rgba = Vec::with_capacity((cw as usize).checked_mul(ch as usize)?.checked_mul(4)?);
        for dy in 0..ch {
            let img_y = sy + dy;
            let src_row = if bottom_up { height - 1 - img_y } else { img_y } as usize;
            let row = &bits[src_row * row_bytes..(src_row + 1) * row_bytes];
            for dx in 0..cw {
                let off = ((sx + dx) as usize) * 4;
                let px = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
                let mut r = extract(px, r_mask);
                let mut g = extract(px, g_mask);
                let mut b = extract(px, b_mask);
                let out_a = if has_src_alpha {
                    let a = extract(px, a_mask);
                    if a == 0 {
                        r = 0;
                        g = 0;
                        b = 0;
                    } else if a < 255 {
                        let a32 = u32::from(a);
                        r = ((u32::from(r) * 255 + a32 / 2) / a32).min(255) as u8;
                        g = ((u32::from(g) * 255 + a32 / 2) / a32).min(255) as u8;
                        b = ((u32::from(b) * 255 + a32 / 2) / a32).min(255) as u8;
                    }
                    ((u32::from(a) * u32::from(src_const_alpha) + 127) / 255) as u8
                } else {
                    src_const_alpha
                };
                rgba.extend_from_slice(&[r, g, b, out_a]);
            }
        }
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&rgba, cw, ch, ExtendedColorType::Rgba8)
            .ok()?;
        let w = f64::from(dw) * f64::from(cw) / f64::from(sw);
        let h = f64::from(dh) * f64::from(ch) / f64::from(sh);
        let encoded = base64_encode(&png);
        return Some(format!(
            r#"<image x="{x}" y="{y}" width="{w}" height="{h}" preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
        ));
    }

    // Fallback for non-32bpp DIBs via BmpDecoder.
    let mut dib = Vec::with_capacity(header.len() + bits.len());
    dib.extend_from_slice(header);
    dib.extend_from_slice(bits);
    let decoder = BmpDecoder::new_without_file_header(Cursor::new(dib)).ok()?;
    let (width, height) = decoder.dimensions();
    if decoder.total_bytes() > 64 * 1024 * 1024 || width <= sx || height <= sy {
        return None;
    }
    let cw = (sw as u32).min(width - sx);
    let ch = (sh as u32).min(height - sy);
    let bitmap = DynamicImage::from_decoder(decoder).ok()?.crop_imm(sx, sy, cw, ch);
    let mut png = Cursor::new(Vec::new());
    bitmap.write_to(&mut png, ImageFormat::Png).ok()?;
    let w = f64::from(dw) * f64::from(cw) / f64::from(sw);
    let h = f64::from(dh) * f64::from(ch) / f64::from(sh);
    let opacity_attr = if src_const_alpha < 255 {
        format!(" opacity=\"{:.3}\"", f64::from(src_const_alpha) / 255.0)
    } else {
        String::new()
    };
    let encoded = base64_encode(&png.into_inner());
    Some(format!(
        r#"<image x="{x}" y="{y}" width="{w}" height="{h}"{opacity_attr} preserveAspectRatio="none" xlink:href="data:image/png;base64,{encoded}"/>"#
    ))
}

fn is_simple_ltr_dx_char(c: char) -> bool {
    c.is_ascii()
        || matches!(
            c,
            '\u{00A0}'..='\u{024F}'
                | '\u{0370}'..='\u{052F}'
                | '\u{2000}'..='\u{22FF}'
        )
}

fn clean_emf_font_face(raw: &str, weight: i32, italic: bool) -> (String, i32, bool) {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if let Some(stem) = trimmed.strip_suffix(" Bold Italic") {
        return (stem.trim().to_string(), weight.max(700), true);
    }
    if low.ends_with(" bold italic") && trimmed.len() > 12 {
        return (trimmed[..trimmed.len() - 12].trim().to_string(), weight.max(700), true);
    }
    if low.ends_with(" bold")
        && trimmed.len() > 5
        && !low.starts_with("britannic")
        && !low.starts_with("arial rounded")
    {
        return (trimmed[..trimmed.len() - 5].trim().to_string(), weight.max(700), italic);
    }
    if low.ends_with(" italic") && trimmed.len() > 7 {
        return (trimmed[..trimmed.len() - 7].trim().to_string(), weight, true);
    }
    (trimmed.to_string(), weight, italic)
}

fn decode_emf_symbol_u16s(u16s: &[u16]) -> String {
    let mut out = String::with_capacity(u16s.len() * 2);
    for &u in u16s {
        let b = if (0xF020..=0xF0FF).contains(&u) {
            (u - 0xF000) as u8
        } else if u <= 0xFF {
            u as u8
        } else {
            if let Some(c) = char::from_u32(u32::from(u)) {
                out.push(c);
            }
            continue;
        };
        if let Some(ch) = decode_symbol_byte(b) {
            out.push(ch);
        } else if let Some(c) = char::from_u32(u32::from(b)) {
            out.push(c);
        }
    }
    out
}

/// Кроссплатформенный конвертер Enhanced Metafile (EMF, `[MS-EMF]`) в SVG.
///
/// Извлекает реальный Unicode-текст (`EMR_EXTTEXTOUTW` / `EMR_EXTTEXTOUTA`) и полную векторную геометрию:
/// - На Windows при наличии GDI+ PNG совмещает пиксель-точный PNG-рендер диаграммы с прозрачным
/// поисковым текстовым слоем SVG (Ctrl+F + точное извлечение текста в PDF, как MS Word).
/// - В pure-Rust / Linux режиме (без GDI+) формирует самостоятельный векторный SVG с перьями,
/// кистями, кривыми Безье, путями, клиппингом, градиентами и Open-font fallback стеком.
pub fn emf_to_svg(data: &[u8]) -> Option<Vec<u8>> {
    emf_to_svg_inner(data, true)
}

fn emf_to_svg_inner(data: &[u8], allow_gdi_png: bool) -> Option<Vec<u8>> {
    if data.len() < 88 {
        return None;
    }
    let rec_type = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let hdr_sz = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let sig = u32::from_le_bytes([data[40], data[41], data[42], data[43]]);
    if rec_type != 1 || hdr_sz < 88 || hdr_sz > data.len() || sig != 0x464D_4520 {
        return None;
    }
    let bl = i32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let bt = i32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let br = i32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let bb = i32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let vw_b = (i64::from(br) - i64::from(bl)).abs();
    let vh_b = (i64::from(bb) - i64::from(bt)).abs();
    if vw_b <= 0 || vh_b <= 0 || vw_b > 500_000 || vh_b > 500_000 {
        return None;
    }
    let coord = |i: usize| f64::from(i32::from_le_bytes(data[i..i + 4].try_into().unwrap()));
    // rclFrame is the authored picture rectangle in .01 mm. rclBounds
    // only encloses the ink and can have a different origin and aspect.
    let axis = |start: usize, end: usize, pixels: usize, mm: usize, fallback: (f64, f64)| {
        let scale = coord(pixels) / (100.0 * coord(mm));
        let span = (coord(end) - coord(start)) * scale;
        if scale.is_finite() && scale > 0.0 && span > 0.0 && span <= 500_000.0 {
            (coord(start) * scale, span)
        } else {
            fallback
        }
    };
    let (vx, vw) = axis(24, 32, 72, 80, (bl.min(br) as f64, vw_b as f64));
    let (vy, vh) = axis(28, 36, 76, 84, (bt.min(bb) as f64, vh_b as f64));

    let mut pos = 0usize;
    let mut objects: std::collections::HashMap<u32, EmfObj> = std::collections::HashMap::new();
    let mut palettes: std::collections::HashMap<u32, Vec<[u8; 3]>> = std::collections::HashMap::new();
    let mut cur_palette = None;
    let mut cur_font = EmfFont::default();
    let mut cur_pen = EmfPen::default();
    let mut cur_brush = EmfBrush::default();
    let mut cur_text_color = "#000000".to_string();
    let mut cur_bk_color = "#ffffff".to_string();
    let mut cur_bk_mode: u32 = 1; // TRANSPARENT
    let mut cur_poly_fill_mode: u32 = 1; // ALTERNATE
    let mut cur_x: i32 = 0;
    let mut cur_y: i32 = 0;
    let mut arc_dir_cw = false;
    // MS-EMF §2.2.28 XFORM: [m11, m12, m21, m22, dx, dy], где
    // x' = m11*x + m21*y + dx, y' = m12*x + m22*y + dy.
    let mut xf: [f64; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let mut viewport = EmfViewport::default();
    let mut text_align = 0u32;
    let mut cur_clip: Option<usize> = None;
    let mut dc_stack: Vec<EmfDcState> = Vec::new();
    let mut defs: Vec<String> = Vec::new();
    let mut next_def_id: usize = 0;

    let mut in_path = false;
    let mut path_buf = String::new();
    let mut path_has_sub = false;
    let mut path_sub_start: Option<(i32, i32)> = None;
    let mut last_path = String::new();

    let mul_xf = |a: [f64; 6], b: [f64; 6]| -> [f64; 6] {
        [
            a[0] * b[0] + a[1] * b[2],
            a[0] * b[1] + a[1] * b[3],
            a[2] * b[0] + a[3] * b[2],
            a[2] * b[1] + a[3] * b[3],
            a[4] * b[0] + a[5] * b[2] + b[4],
            a[4] * b[1] + a[5] * b[3] + b[5],
        ]
    };
    let apply_xf = |m: [f64; 6], x: f64, y: f64| -> (f64, f64) {
        (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
    };
    let xf_scale = |m: [f64; 6]| -> f64 {
        let sx = (m[0] * m[0] + m[1] * m[1]).sqrt();
        let sy = (m[2] * m[2] + m[3] * m[3]).sqrt();
        ((sx + sy) * 0.5).max(0.01)
    };

    let mut search_text_elems: Vec<String> = Vec::new();
    let mut draw_elems: Vec<String> = Vec::new();
    let mut plus_comments = Vec::new();
    let mut standalone_dib = false;

    let push_drawn = |draw_elems: &mut Vec<String>,
                      elem: String,
                      device_xf: [f64; 6],
                      apply_matrix: bool,
                      clip: Option<usize>| {
        let transformed = if apply_matrix && device_xf != [1., 0., 0., 1., 0., 0.] {
            let [a, b, c, d, e, f] = device_xf;
            format!("<g transform=\"matrix({a} {b} {c} {d} {e} {f})\">{elem}</g>")
        } else {
            elem
        };
        if let Some(cid) = clip {
            draw_elems.push(format!("<g clip-path=\"url(#ec{cid})\">{transformed}</g>"));
        } else {
            draw_elems.push(transformed);
        }
    };

    while pos + 8 <= data.len() {
        let rt = u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let rs =
            u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
                as usize;
        if rs < 8 || pos + rs > data.len() {
            break;
        }
        let rec = &data[pos..pos + rs];
        pos += rs;

        let device_xf = mul_xf(xf, viewport.device_transform());
        let dev_scale = xf_scale(device_xf);
        let fill_rule = if cur_poly_fill_mode == 2 {
            "nonzero"
        } else {
            "evenodd"
        };

        let palette = cur_palette
            .and_then(|id| palettes.get(&id).map(Vec::as_slice))
            .unwrap_or(&DEFAULT_EMF_PALETTE);
        let rop = match rt {
            77 => emf_dword(rec, 40),
            81 => emf_dword(rec, 68),
            _ => None,
        };
        if rop == Some(SRCPAINT)
            && let Some(tail) = data.get(pos..)
            && let Some(size) = emf_dword(tail, 4)
            && let Some(source) = tail.get(..size as usize)
            && let Some(image) = masked_stretch_dib(rec, source, palette)
            && let Some(svg) = image.svg()
        {
            push_drawn(&mut draw_elems, svg, device_xf, true, cur_clip);
            pos += size as usize;
            continue;
        }

        match rt {
            9..=12 if rs >= 16 => {
                let point = [
                    f64::from(i32::from_le_bytes(rec[8..12].try_into().unwrap())),
                    f64::from(i32::from_le_bytes(rec[12..16].try_into().unwrap())),
                ];
                let valid_extent = point.iter().all(|value| *value != 0.0);
                match rt {
                    9 if viewport.anisotropic && valid_extent => viewport.window_extent = point,
                    10 => viewport.window_origin = point,
                    11 if viewport.anisotropic && valid_extent => viewport.viewport_extent = point,
                    12 => viewport.viewport_origin = point,
                    _ => {}
                }
            }
            17 if rs >= 12 => {
                let mode = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                viewport.anisotropic = matches!(mode, 7 | 8);
            }
            18 if rs >= 12 => {
                cur_bk_mode = u32::from_le_bytes(rec[8..12].try_into().unwrap());
            }
            19 if rs >= 12 => {
                cur_poly_fill_mode = u32::from_le_bytes(rec[8..12].try_into().unwrap());
            }
            22 if rs >= 12 => {
                text_align = u32::from_le_bytes(rec[8..12].try_into().unwrap());
            }
            24 if rs >= 12 => {
                cur_text_color = wmf_color_hex(rec[8], rec[9], rec[10]);
            }
            25 if rs >= 12 => {
                cur_bk_color = wmf_color_hex(rec[8], rec[9], rec[10]);
            }
            14 => break, // EMR_EOF
            30 if rs >= 24 => {
                // EMR_INTERSECTCLIPRECT (logical coordinates)
                let l = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                let t = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                let r = i32::from_le_bytes(rec[16..20].try_into().unwrap()) as f64;
                let b = i32::from_le_bytes(rec[20..24].try_into().unwrap()) as f64;
                let (x1, y1) = apply_xf(device_xf, l, t);
                let (x2, y2) = apply_xf(device_xf, r, b);
                let rx = x1.min(x2);
                let ry = y1.min(y2);
                let rw = (x2 - x1).abs();
                let rh = (y2 - y1).abs();
                // Skip degenerate clip rects that cover the entire viewBox.
                let covers_all =
                    rx <= vx + 0.5 && ry <= vy + 0.5 && rx + rw >= vx + vw - 0.5 && ry + rh >= vy + vh - 0.5;
                if !covers_all && rw > 0.0 && rh > 0.0 {
                    let cid = next_def_id;
                    next_def_id += 1;
                    let parent = cur_clip
                        .map(|p| format!(" clip-path=\"url(#ec{p})\""))
                        .unwrap_or_default();
                    defs.push(format!(
                        "<clipPath id=\"ec{cid}\"{parent}><rect x=\"{rx:.2}\" y=\"{ry:.2}\" width=\"{rw:.2}\" height=\"{rh:.2}\"/></clipPath>"
                    ));
                    cur_clip = Some(cid);
                }
            }
            75 if rs >= 16 => {
                // EMR_EXTSELECTCLIPRGN (device coordinates)
                let rgn_size = u32::from_le_bytes(rec[8..12].try_into().unwrap()) as usize;
                let rgn_mode = u32::from_le_bytes(rec[12..16].try_into().unwrap());
                if rgn_mode == 5 && rgn_size == 0 {
                    cur_clip = None;
                } else if matches!(rgn_mode, 1 | 5) && rgn_size >= 32 && 16 + rgn_size <= rs {
                    let rgn = &rec[16..16 + rgn_size];
                    let hdr_sz_r = u32::from_le_bytes(rgn[0..4].try_into().unwrap()) as usize;
                    let rgn_type = u32::from_le_bytes(rgn[4..8].try_into().unwrap());
                    let n_rects = u32::from_le_bytes(rgn[8..12].try_into().unwrap()) as usize;
                    if hdr_sz_r == 32 && rgn_type == 1 && n_rects == 0 && rgn_mode == 5 {
                        cur_clip = None;
                    } else if hdr_sz_r == 32 && rgn_type == 1 && n_rects > 0 && 32 + n_rects * 16 <= rgn.len() {
                        let mut rects_svg = String::new();
                        let mut all_cover = n_rects == 1;
                        for k in 0..n_rects.min(64) {
                            let ro = 32 + k * 16;
                            let rl = i32::from_le_bytes(rgn[ro..ro + 4].try_into().unwrap()) as f64;
                            let rt_y = i32::from_le_bytes(rgn[ro + 4..ro + 8].try_into().unwrap()) as f64;
                            let rr = i32::from_le_bytes(rgn[ro + 8..ro + 12].try_into().unwrap()) as f64;
                            let rb = i32::from_le_bytes(rgn[ro + 12..ro + 16].try_into().unwrap()) as f64;
                            let rx = rl.min(rr);
                            let ry = rt_y.min(rb);
                            let rw = (rr - rl).abs();
                            let rh = (rb - rt_y).abs();
                            if !(rx <= vx + 0.5 && ry <= vy + 0.5 && rx + rw >= vx + vw - 0.5 && ry + rh >= vy + vh - 0.5) {
                                all_cover = false;
                            }
                            if rw > 0.0 && rh > 0.0 {
                                rects_svg.push_str(&format!(
                                    "<rect x=\"{rx:.2}\" y=\"{ry:.2}\" width=\"{rw:.2}\" height=\"{rh:.2}\"/>"
                                ));
                            }
                        }
                        if all_cover && rgn_mode == 5 {
                            cur_clip = None;
                        } else if !rects_svg.is_empty() && !all_cover {
                            let cid = next_def_id;
                            next_def_id += 1;
                            let parent = if rgn_mode == 1 {
                                cur_clip
                                    .map(|p| format!(" clip-path=\"url(#ec{p})\""))
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            defs.push(format!(
                                "<clipPath id=\"ec{cid}\"{parent}>{rects_svg}</clipPath>"
                            ));
                            cur_clip = Some(cid);
                        }
                    }
                }
            }
            33 => {
                // EMR_SAVEDC
                dc_stack.push(EmfDcState {
                    xf,
                    viewport,
                    font: cur_font.clone(),
                    pen: cur_pen.clone(),
                    brush: cur_brush.clone(),
                    text_color: cur_text_color.clone(),
                    bk_color: cur_bk_color.clone(),
                    bk_mode: cur_bk_mode,
                    poly_fill_mode: cur_poly_fill_mode,
                    text_align,
                    cur_x,
                    cur_y,
                    clip: cur_clip,
                    palette: cur_palette,
                    arc_dir_cw,
                });
            }
            34 if rs >= 12 => {
                // EMR_RESTOREDC
                let idx = i32::from_le_bytes(rec[8..12].try_into().unwrap());
                let target = if idx < 0 {
                    Some(dc_stack.len().saturating_sub(idx.unsigned_abs() as usize))
                } else if idx > 0 {
                    Some(idx as usize - 1)
                } else {
                    None
                };
                if let Some(target) = target {
                    if let Some(saved) = dc_stack.get(target).cloned() {
                        xf = saved.xf;
                        viewport = saved.viewport;
                        cur_font = saved.font;
                        cur_pen = saved.pen;
                        cur_brush = saved.brush;
                        cur_text_color = saved.text_color;
                        cur_bk_color = saved.bk_color;
                        cur_bk_mode = saved.bk_mode;
                        cur_poly_fill_mode = saved.poly_fill_mode;
                        text_align = saved.text_align;
                        cur_x = saved.cur_x;
                        cur_y = saved.cur_y;
                        cur_clip = saved.clip;
                        cur_palette = saved.palette;
                        arc_dir_cw = saved.arc_dir_cw;
                        dc_stack.truncate(target);
                    }
                }
            }
            35 if rs >= 32 => {
                // EMR_SETWORLDTRANSFORM
                xf = [
                    f32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[16..20].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[20..24].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[24..28].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[28..32].try_into().unwrap()) as f64,
                ];
            }
            36 if rs >= 36 => {
                // EMR_MODIFYWORLDTRANSFORM
                let m = [
                    f32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[16..20].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[20..24].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[24..28].try_into().unwrap()) as f64,
                    f32::from_le_bytes(rec[28..32].try_into().unwrap()) as f64,
                ];
                let mode = u32::from_le_bytes(rec[32..36].try_into().unwrap());
                match mode {
                    1 => xf = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0], // MWT_IDENTITY
                    2 => xf = mul_xf(m, xf),                  // MWT_LEFTMULTIPLY
                    3 => xf = mul_xf(xf, m),                  // MWT_RIGHTMULTIPLY
                    4 => xf = m,                              // MWT_SET
                    _ => {}
                }
            }
            59 => {
                // EMR_BEGINPATH
                in_path = true;
                path_buf.clear();
                path_has_sub = false;
                path_sub_start = None;
            }
            60 => {
                // EMR_ENDPATH
                in_path = false;
                last_path = std::mem::take(&mut path_buf);
            }
            61 => {
                // EMR_CLOSEFIGURE
                if in_path && path_has_sub {
                    path_buf.push_str(" Z");
                    if let Some((sx, sy)) = path_sub_start {
                        cur_x = sx;
                        cur_y = sy;
                    }
                    path_has_sub = false;
                }
            }
            68 => {
                // EMR_ABORTPATH
                in_path = false;
                path_buf.clear();
                last_path.clear();
                path_has_sub = false;
            }
            62 | 63 | 64 => {
                // EMR_FILLPATH / EMR_STROKEANDFILLPATH / EMR_STROKEPATH
                let d = std::mem::take(&mut last_path);
                let trimmed = d.trim();
                if !trimmed.is_empty() {
                    let fill = if rt == 64 { "none" } else { cur_brush.fill_attr() };
                    let stroke = if rt == 62 {
                        "stroke=\"none\"".to_string()
                    } else {
                        cur_pen.stroke_attrs(dev_scale, true)
                    };
                    if !(fill == "none" && stroke == "stroke=\"none\"") {
                        let elem = format!(
                            "<path d=\"{trimmed}\" fill=\"{fill}\" fill-rule=\"{fill_rule}\" {stroke}/>"
                        );
                        push_drawn(&mut draw_elems, elem, device_xf, false, cur_clip);
                    }
                }
            }
            67 if rs >= 12 => {
                // EMR_SELECTCLIPPATH
                let rgn_mode = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                let d = std::mem::take(&mut last_path);
                let trimmed = d.trim();
                if !trimmed.is_empty() && matches!(rgn_mode, 1 | 5) {
                    let cid = next_def_id;
                    next_def_id += 1;
                    let parent = if rgn_mode == 1 {
                        cur_clip
                            .map(|p| format!(" clip-path=\"url(#ec{p})\""))
                            .unwrap_or_default()
                    } else {
                        String::new()
                    };
                    defs.push(format!(
                        "<clipPath id=\"ec{cid}\"{parent}><path d=\"{trimmed}\" clip-rule=\"{fill_rule}\"/></clipPath>"
                    ));
                    cur_clip = Some(cid);
                }
            }
            27 if rs >= 16 => {
                // EMR_MOVETOEX
                cur_x = i32::from_le_bytes(rec[8..12].try_into().unwrap());
                cur_y = i32::from_le_bytes(rec[12..16].try_into().unwrap());
                if in_path {
                    let (dx, dy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                    path_buf.push_str(&format!(" M{dx:.2} {dy:.2}"));
                    path_has_sub = true;
                    path_sub_start = Some((cur_x, cur_y));
                }
            }
            54 if rs >= 16 => {
                // EMR_LINETO
                let nx = i32::from_le_bytes(rec[8..12].try_into().unwrap());
                let ny = i32::from_le_bytes(rec[12..16].try_into().unwrap());
                if in_path {
                    if !path_has_sub {
                        let (sx, sy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                        path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                        path_has_sub = true;
                        path_sub_start = Some((cur_x, cur_y));
                    }
                    let (dx, dy) = apply_xf(device_xf, nx as f64, ny as f64);
                    path_buf.push_str(&format!(" L{dx:.2} {dy:.2}"));
                } else if !cur_pen.is_null() {
                    let stroke = cur_pen.stroke_attrs(dev_scale, false);
                    let elem = format!("<line x1=\"{cur_x}\" y1=\"{cur_y}\" x2=\"{nx}\" y2=\"{ny}\" {stroke}/>");
                    push_drawn(&mut draw_elems, elem, device_xf, true, cur_clip);
                }
                cur_x = nx;
                cur_y = ny;
            }
            42 | 43 | 44 if rs >= 24 => {
                // EMR_ELLIPSE / EMR_RECTANGLE / EMR_ROUNDRECT
                let l = i32::from_le_bytes(rec[8..12].try_into().unwrap());
                let t = i32::from_le_bytes(rec[12..16].try_into().unwrap());
                let r = i32::from_le_bytes(rec[16..20].try_into().unwrap());
                let b = i32::from_le_bytes(rec[20..24].try_into().unwrap());
                let x = l.min(r);
                let y = t.min(b);
                let w = (r - l).abs();
                let h = (b - t).abs();
                if in_path {
                    if rt == 42 && w > 0 && h > 0 {
                        let cx = x as f64 + w as f64 * 0.5;
                        let cy = y as f64 + h as f64 * 0.5;
                        append_ellipse_arc_bezier(
                            &mut path_buf,
                            device_xf,
                            cx,
                            cy,
                            w as f64 * 0.5,
                            h as f64 * 0.5,
                            0.0,
                            std::f64::consts::TAU,
                            true,
                        );
                        path_buf.push_str(" Z");
                    } else if rt == 44 && rs >= 32 && w > 0 && h > 0 {
                        let rw = (i32::from_le_bytes(rec[24..28].try_into().unwrap()).abs() as f64 * 0.5)
                            .min(w as f64 * 0.5);
                        let rh = (i32::from_le_bytes(rec[28..32].try_into().unwrap()).abs() as f64 * 0.5)
                            .min(h as f64 * 0.5);
                        if rw > 0.0 && rh > 0.0 {
                            let x0 = x as f64;
                            let y0 = y as f64;
                            let x1 = (x + w) as f64;
                            let y1 = (y + h) as f64;
                            // Top-right -> bottom-right -> bottom-left -> top-left corners
                            let (sx, sy) = apply_xf(device_xf, x0 + rw, y0);
                            path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                x1 - rw,
                                y0 + rh,
                                rw,
                                rh,
                                -std::f64::consts::FRAC_PI_2,
                                std::f64::consts::FRAC_PI_2,
                                false,
                            );
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                x1 - rw,
                                y1 - rh,
                                rw,
                                rh,
                                0.0,
                                std::f64::consts::FRAC_PI_2,
                                false,
                            );
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                x0 + rw,
                                y1 - rh,
                                rw,
                                rh,
                                std::f64::consts::FRAC_PI_2,
                                std::f64::consts::FRAC_PI_2,
                                false,
                            );
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                x0 + rw,
                                y0 + rh,
                                rw,
                                rh,
                                std::f64::consts::PI,
                                std::f64::consts::FRAC_PI_2,
                                false,
                            );
                            path_buf.push_str(" Z");
                        } else {
                            let (x1, y1) = apply_xf(device_xf, x as f64, y as f64);
                            let (x2, y2) = apply_xf(device_xf, (x + w) as f64, y as f64);
                            let (x3, y3) = apply_xf(device_xf, (x + w) as f64, (y + h) as f64);
                            let (x4, y4) = apply_xf(device_xf, x as f64, (y + h) as f64);
                            path_buf.push_str(&format!(
                                " M{x1:.2} {y1:.2} L{x2:.2} {y2:.2} L{x3:.2} {y3:.2} L{x4:.2} {y4:.2} Z"
                            ));
                        }
                    } else {
                        let (x1, y1) = apply_xf(device_xf, x as f64, y as f64);
                        let (x2, y2) = apply_xf(device_xf, (x + w) as f64, y as f64);
                        let (x3, y3) = apply_xf(device_xf, (x + w) as f64, (y + h) as f64);
                        let (x4, y4) = apply_xf(device_xf, x as f64, (y + h) as f64);
                        path_buf.push_str(&format!(
                            " M{x1:.2} {y1:.2} L{x2:.2} {y2:.2} L{x3:.2} {y3:.2} L{x4:.2} {y4:.2} Z"
                        ));
                    }
                    path_has_sub = false;
                } else {
                    let fill = cur_brush.fill_attr();
                    let stroke = cur_pen.stroke_attrs(dev_scale, false);
                    if !(fill == "none" && cur_pen.is_null()) {
                        let elem = if rt == 42 {
                            let cx = x as f64 + w as f64 / 2.0;
                            let cy = y as f64 + h as f64 / 2.0;
                            format!(
                                "<ellipse cx=\"{cx:.1}\" cy=\"{cy:.1}\" rx=\"{:.1}\" ry=\"{:.1}\" fill=\"{fill}\" {stroke}/>",
                                w as f64 / 2.0,
                                h as f64 / 2.0
                            )
                        } else if rt == 44 && rs >= 32 {
                            let rw = i32::from_le_bytes(rec[24..28].try_into().unwrap()).abs() as f64 / 2.0;
                            let rh = i32::from_le_bytes(rec[28..32].try_into().unwrap()).abs() as f64 / 2.0;
                            format!(
                                "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{rw:.1}\" ry=\"{rh:.1}\" fill=\"{fill}\" {stroke}/>"
                            )
                        } else {
                            format!(
                                "<rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" fill=\"{fill}\" {stroke}/>"
                            )
                        };
                        push_drawn(&mut draw_elems, elem, device_xf, true, cur_clip);
                    }
                }
            }
            57 if rs >= 12 => {
                // EMR_SETARCDIRECTION (AD_COUNTERCLOCKWISE = 1, AD_CLOCKWISE = 2)
                arc_dir_cw = u32::from_le_bytes(rec[8..12].try_into().unwrap()) == 2;
            }
            45 | 46 | 47 | 55 if rs >= 40 => {
                // EMR_ARC (45) / EMR_CHORD (46) / EMR_PIE (47) / EMR_ARCTO (55)
                let l = i32::from_le_bytes(rec[8..12].try_into().unwrap()) as f64;
                let t = i32::from_le_bytes(rec[12..16].try_into().unwrap()) as f64;
                let r = i32::from_le_bytes(rec[16..20].try_into().unwrap()) as f64;
                let b = i32::from_le_bytes(rec[20..24].try_into().unwrap()) as f64;
                let sx_r = i32::from_le_bytes(rec[24..28].try_into().unwrap()) as f64;
                let sy_r = i32::from_le_bytes(rec[28..32].try_into().unwrap()) as f64;
                let ex_r = i32::from_le_bytes(rec[32..36].try_into().unwrap()) as f64;
                let ey_r = i32::from_le_bytes(rec[36..40].try_into().unwrap()) as f64;
                let cx = (l + r) * 0.5;
                let cy = (t + b) * 0.5;
                let rx = (r - l).abs() * 0.5;
                let ry = (b - t).abs() * 0.5;
                if rx > 0.0 && ry > 0.0 {
                    let a1 = ((sy_r - cy) / ry).atan2((sx_r - cx) / rx);
                    let a2 = ((ey_r - cy) / ry).atan2((ex_r - cx) / rx);
                    let x1 = cx + rx * a1.cos();
                    let y1 = cy + ry * a1.sin();
                    let x2 = cx + rx * a2.cos();
                    let y2 = cy + ry * a2.sin();
                    let (mut sweep, svg_sweep, signed_sweep_sign) = if arc_dir_cw {
                        (a2 - a1, 1u8, 1.0)
                    } else {
                        (a1 - a2, 0u8, -1.0)
                    };
                    if sweep <= 0.0 {
                        sweep += std::f64::consts::TAU;
                    }
                    let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
                    if in_path {
                        if rt == 47 {
                            let (dcx, dcy) = apply_xf(device_xf, cx, cy);
                            path_buf.push_str(&format!(" M{dcx:.2} {dcy:.2}"));
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                cx,
                                cy,
                                rx,
                                ry,
                                a1,
                                signed_sweep_sign * sweep,
                                false,
                            );
                            path_buf.push_str(" Z");
                            path_has_sub = false;
                        } else if rt == 55 {
                            if !path_has_sub {
                                let (scx, scy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                                path_buf.push_str(&format!(" M{scx:.2} {scy:.2}"));
                                path_has_sub = true;
                                path_sub_start = Some((cur_x, cur_y));
                            }
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                cx,
                                cy,
                                rx,
                                ry,
                                a1,
                                signed_sweep_sign * sweep,
                                false,
                            );
                        } else {
                            append_ellipse_arc_bezier(
                                &mut path_buf,
                                device_xf,
                                cx,
                                cy,
                                rx,
                                ry,
                                a1,
                                signed_sweep_sign * sweep,
                                true,
                            );
                            if rt == 46 {
                                path_buf.push_str(" Z");
                                path_has_sub = false;
                            } else {
                                path_has_sub = true;
                                path_sub_start = Some((x1.round() as i32, y1.round() as i32));
                            }
                        }
                    } else {
                        let d = match rt {
                            47 => format!(
                                "M{cx:.2} {cy:.2} L{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} {svg_sweep} {x2:.2} {y2:.2} Z"
                            ),
                            46 => format!(
                                "M{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} {svg_sweep} {x2:.2} {y2:.2} Z"
                            ),
                            55 => format!(
                                "M{cur_x} {cur_y} L{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} {svg_sweep} {x2:.2} {y2:.2}"
                            ),
                            _ => format!(
                                "M{x1:.2} {y1:.2} A{rx:.2} {ry:.2} 0 {large} {svg_sweep} {x2:.2} {y2:.2}"
                            ),
                        };
                        let fill = if matches!(rt, 45 | 55) {
                            "none"
                        } else {
                            cur_brush.fill_attr()
                        };
                        let stroke = cur_pen.stroke_attrs(dev_scale, false);
                        let elem = format!("<path d=\"{d}\" fill=\"{fill}\" {stroke}/>");
                        push_drawn(&mut draw_elems, elem, device_xf, true, cur_clip);
                    }
                    if rt == 55 {
                        cur_x = x2.round() as i32;
                        cur_y = y2.round() as i32;
                    }
                }
            }
            56 | 92 if rs >= 28 => {
                // EMR_POLYDRAW (56, 32-bit) / EMR_POLYDRAW16 (92, 16-bit)
                let is16 = rt == 92;
                let stride = if is16 { 4usize } else { 8usize };
                let cnt = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let types_off = 28usize.saturating_add(cnt.saturating_mul(stride));
                if cnt >= 1 && types_off.saturating_add(cnt) <= rs {
                    let read_pt = |k: usize| -> (i32, i32) {
                        let o = 28 + k * stride;
                        if is16 {
                            (
                                i16::from_le_bytes([rec[o], rec[o + 1]]) as i32,
                                i16::from_le_bytes([rec[o + 2], rec[o + 3]]) as i32,
                            )
                        } else {
                            (
                                i32::from_le_bytes(rec[o..o + 4].try_into().unwrap()),
                                i32::from_le_bytes(rec[o + 4..o + 8].try_into().unwrap()),
                            )
                        }
                    };
                    let mut local_d = String::new();
                    let mut k = 0usize;
                    while k < cnt {
                        let ty = rec[types_off + k];
                        let kind = ty & !0x01;
                        let close = (ty & 0x01) != 0;
                        match kind {
                            0x06 => {
                                // PT_MOVETO
                                let (px, py) = read_pt(k);
                                if in_path {
                                    let (dx, dy) = apply_xf(device_xf, px as f64, py as f64);
                                    path_buf.push_str(&format!(" M{dx:.2} {dy:.2}"));
                                    path_has_sub = true;
                                    path_sub_start = Some((px, py));
                                } else {
                                    local_d.push_str(&format!(" M{px} {py}"));
                                }
                                cur_x = px;
                                cur_y = py;
                                k += 1;
                            }
                            0x02 => {
                                // PT_LINETO
                                let (px, py) = read_pt(k);
                                if in_path {
                                    if !path_has_sub {
                                        let (sx, sy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                                        path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                                        path_has_sub = true;
                                        path_sub_start = Some((cur_x, cur_y));
                                    }
                                    let (dx, dy) = apply_xf(device_xf, px as f64, py as f64);
                                    path_buf.push_str(&format!(" L{dx:.2} {dy:.2}"));
                                    if close {
                                        path_buf.push_str(" Z");
                                        path_has_sub = false;
                                    }
                                } else {
                                    if local_d.is_empty() {
                                        local_d.push_str(&format!(" M{cur_x} {cur_y}"));
                                    }
                                    local_d.push_str(&format!(" L{px} {py}"));
                                    if close {
                                        local_d.push_str(" Z");
                                    }
                                }
                                cur_x = px;
                                cur_y = py;
                                k += 1;
                            }
                            0x04 if k + 2 < cnt => {
                                // PT_BEZIERTO (3 points; PT_CLOSEFIGURE sits on the 3rd byte)
                                let (x1, y1) = read_pt(k);
                                let (x2, y2) = read_pt(k + 1);
                                let (x3, y3) = read_pt(k + 2);
                                let close_bez = (rec[types_off + k + 2] & 0x01) != 0;
                                if in_path {
                                    if !path_has_sub {
                                        let (sx, sy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                                        path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                                        path_has_sub = true;
                                        path_sub_start = Some((cur_x, cur_y));
                                    }
                                    let (d1x, d1y) = apply_xf(device_xf, x1 as f64, y1 as f64);
                                    let (d2x, d2y) = apply_xf(device_xf, x2 as f64, y2 as f64);
                                    let (d3x, d3y) = apply_xf(device_xf, x3 as f64, y3 as f64);
                                    path_buf.push_str(&format!(
                                        " C{d1x:.2} {d1y:.2} {d2x:.2} {d2y:.2} {d3x:.2} {d3y:.2}"
                                    ));
                                    if close_bez {
                                        path_buf.push_str(" Z");
                                        path_has_sub = false;
                                    }
                                } else {
                                    if local_d.is_empty() {
                                        local_d.push_str(&format!(" M{cur_x} {cur_y}"));
                                    }
                                    local_d.push_str(&format!(" C{x1} {y1} {x2} {y2} {x3} {y3}"));
                                    if close_bez {
                                        local_d.push_str(" Z");
                                    }
                                }
                                cur_x = x3;
                                cur_y = y3;
                                k += 3;
                            }
                            _ => {
                                k += 1;
                            }
                        }
                    }
                    if !in_path && !local_d.is_empty() && !cur_pen.is_null() {
                        let stroke = cur_pen.stroke_attrs(dev_scale, false);
                        let elem = format!(
                            "<path d=\"{}\" fill=\"none\" {stroke}/>",
                            local_d.trim()
                        );
                        push_drawn(&mut draw_elems, elem, device_xf, true, cur_clip);
                    }
                }
            }
            2 | 3 | 4 | 5 | 6 | 85 | 86 | 87 | 88 | 89 if rs >= 28 => {
                // 32-bit (2..=6) and 16-bit (85..=89) PolyBezier / Polygon / Polyline / PolyBezierTo / PolylineTo
                let is16 = rt >= 85;
                let stride = if is16 { 4 } else { 8 };
                let cnt = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                if cnt >= 1 && 28 + cnt * stride <= rs {
                    let read_pt = |k: usize| -> (i32, i32) {
                        let o = 28 + k * stride;
                        if is16 {
                            (
                                i16::from_le_bytes([rec[o], rec[o + 1]]) as i32,
                                i16::from_le_bytes([rec[o + 2], rec[o + 3]]) as i32,
                            )
                        } else {
                            (
                                i32::from_le_bytes(rec[o..o + 4].try_into().unwrap()),
                                i32::from_le_bytes(rec[o + 4..o + 8].try_into().unwrap()),
                            )
                        }
                    };
                    let kind = match rt {
                        2 | 85 => 0, // PolyBezier
                        3 | 86 => 1, // Polygon
                        4 | 87 => 2, // Polyline
                        5 | 88 => 3, // PolyBezierTo
                        _ => 4,      // PolylineTo (6 | 89)
                    };
                    if in_path {
                        match kind {
                            0 if cnt >= 4 => {
                                let (x0, y0) = read_pt(0);
                                let (dx0, dy0) = apply_xf(device_xf, x0 as f64, y0 as f64);
                                path_buf.push_str(&format!(" M{dx0:.2} {dy0:.2}"));
                                path_has_sub = true;
                                path_sub_start = Some((x0, y0));
                                let mut k = 1;
                                while k + 2 < cnt {
                                    let (x1, y1) = read_pt(k);
                                    let (x2, y2) = read_pt(k + 1);
                                    let (x3, y3) = read_pt(k + 2);
                                    let (d1x, d1y) = apply_xf(device_xf, x1 as f64, y1 as f64);
                                    let (d2x, d2y) = apply_xf(device_xf, x2 as f64, y2 as f64);
                                    let (d3x, d3y) = apply_xf(device_xf, x3 as f64, y3 as f64);
                                    path_buf.push_str(&format!(
                                        " C{d1x:.2} {d1y:.2} {d2x:.2} {d2y:.2} {d3x:.2} {d3y:.2}"
                                    ));
                                    cur_x = x3;
                                    cur_y = y3;
                                    k += 3;
                                }
                            }
                            3 if cnt >= 3 => {
                                if !path_has_sub {
                                    let (sx, sy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                                    path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                                    path_has_sub = true;
                                    path_sub_start = Some((cur_x, cur_y));
                                }
                                let mut k = 0;
                                while k + 2 < cnt {
                                    let (x1, y1) = read_pt(k);
                                    let (x2, y2) = read_pt(k + 1);
                                    let (x3, y3) = read_pt(k + 2);
                                    let (d1x, d1y) = apply_xf(device_xf, x1 as f64, y1 as f64);
                                    let (d2x, d2y) = apply_xf(device_xf, x2 as f64, y2 as f64);
                                    let (d3x, d3y) = apply_xf(device_xf, x3 as f64, y3 as f64);
                                    path_buf.push_str(&format!(
                                        " C{d1x:.2} {d1y:.2} {d2x:.2} {d2y:.2} {d3x:.2} {d3y:.2}"
                                    ));
                                    cur_x = x3;
                                    cur_y = y3;
                                    k += 3;
                                }
                            }
                            4 => {
                                if !path_has_sub {
                                    let (sx, sy) = apply_xf(device_xf, cur_x as f64, cur_y as f64);
                                    path_buf.push_str(&format!(" M{sx:.2} {sy:.2}"));
                                    path_has_sub = true;
                                    path_sub_start = Some((cur_x, cur_y));
                                }
                                for k in 0..cnt {
                                    let (px, py) = read_pt(k);
                                    let (dx, dy) = apply_xf(device_xf, px as f64, py as f64);
                                    path_buf.push_str(&format!(" L{dx:.2} {dy:.2}"));
                                    cur_x = px;
                                    cur_y = py;
                                }
                            }
                            1 | 2 if cnt >= 2 => {
                                for k in 0..cnt {
                                    let (px, py) = read_pt(k);
                                    let (dx, dy) = apply_xf(device_xf, px as f64, py as f64);
                                    if k == 0 {
                                        path_buf.push_str(&format!(" M{dx:.2} {dy:.2}"));
                                        path_sub_start = Some((px, py));
                                    } else {
                                        path_buf.push_str(&format!(" L{dx:.2} {dy:.2}"));
                                    }
                                }
                                if kind == 1 {
                                    path_buf.push_str(" Z");
                                    path_has_sub = false;
                                } else {
                                    path_has_sub = true;
                                }
                            }
                            _ => {}
                        }
                    } else {
                        match kind {
                            0 if cnt >= 4 && !cur_pen.is_null() => {
                                let (x0, y0) = read_pt(0);
                                let mut d = format!("M{x0} {y0}");
                                let mut k = 1;
                                while k + 2 < cnt {
                                    let (x1, y1) = read_pt(k);
                                    let (x2, y2) = read_pt(k + 1);
                                    let (x3, y3) = read_pt(k + 2);
                                    d.push_str(&format!(" C{x1} {y1} {x2} {y2} {x3} {y3}"));
                                    cur_x = x3;
                                    cur_y = y3;
                                    k += 3;
                                }
                                let stroke = cur_pen.stroke_attrs(dev_scale, false);
                                push_drawn(
                                    &mut draw_elems,
                                    format!("<path d=\"{d}\" fill=\"none\" {stroke}/>"),
                                    device_xf,
                                    true,
                                    cur_clip,
                                );
                            }
                            3 if cnt >= 3 => {
                                let mut d = format!("M{cur_x} {cur_y}");
                                let mut k = 0;
                                while k + 2 < cnt {
                                    let (x1, y1) = read_pt(k);
                                    let (x2, y2) = read_pt(k + 1);
                                    let (x3, y3) = read_pt(k + 2);
                                    d.push_str(&format!(" C{x1} {y1} {x2} {y2} {x3} {y3}"));
                                    cur_x = x3;
                                    cur_y = y3;
                                    k += 3;
                                }
                                if !cur_pen.is_null() {
                                    let stroke = cur_pen.stroke_attrs(dev_scale, false);
                                    push_drawn(
                                        &mut draw_elems,
                                        format!("<path d=\"{d}\" fill=\"none\" {stroke}/>"),
                                        device_xf,
                                        true,
                                        cur_clip,
                                    );
                                }
                            }
                            4 => {
                                let mut d = format!("M{cur_x} {cur_y}");
                                for k in 0..cnt {
                                    let (px, py) = read_pt(k);
                                    d.push_str(&format!(" L{px} {py}"));
                                    cur_x = px;
                                    cur_y = py;
                                }
                                if !cur_pen.is_null() {
                                    let stroke = cur_pen.stroke_attrs(dev_scale, false);
                                    push_drawn(
                                        &mut draw_elems,
                                        format!("<path d=\"{d}\" fill=\"none\" {stroke}/>"),
                                        device_xf,
                                        true,
                                        cur_clip,
                                    );
                                }
                            }
                            1 | 2 if cnt >= 2 => {
                                let mut pts = Vec::with_capacity(cnt);
                                for k in 0..cnt {
                                    let (px, py) = read_pt(k);
                                    pts.push(format!("{px},{py}"));
                                }
                                let stroke = cur_pen.stroke_attrs(dev_scale, false);
                                if kind == 1 {
                                    let fill = cur_brush.fill_attr();
                                    if !(fill == "none" && cur_pen.is_null()) {
                                        push_drawn(
                                            &mut draw_elems,
                                            format!(
                                                "<polygon points=\"{}\" fill=\"{fill}\" fill-rule=\"{fill_rule}\" {stroke}/>",
                                                pts.join(" ")
                                            ),
                                            device_xf,
                                            true,
                                            cur_clip,
                                        );
                                    }
                                } else if !cur_pen.is_null() {
                                    push_drawn(
                                        &mut draw_elems,
                                        format!(
                                            "<polyline points=\"{}\" fill=\"none\" {stroke}/>",
                                            pts.join(" ")
                                        ),
                                        device_xf,
                                        true,
                                        cur_clip,
                                    );
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            7 | 8 | 90 | 91 if rs >= 32 => {
                // EMR_POLYPOLYLINE / EMR_POLYPOLYGON (32-bit: 7/8, 16-bit: 90/91)
                let is16 = rt >= 90;
                let is_poly = matches!(rt, 8 | 91);
                let stride = if is16 { 4 } else { 8 };
                let npolys = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let total_pts = u32::from_le_bytes(rec[28..32].try_into().unwrap()) as usize;
                let counts_end = 32usize.saturating_add(npolys.saturating_mul(4));
                if npolys > 0 && counts_end.saturating_add(total_pts.saturating_mul(stride)) <= rs {
                    let mut d = String::new();
                    let mut p_off = counts_end;
                    for p in 0..npolys {
                        let c = u32::from_le_bytes(rec[32 + p * 4..36 + p * 4].try_into().unwrap()) as usize;
                        if p_off + c * stride > rs {
                            break;
                        }
                        for k in 0..c {
                            let (px, py) = if is16 {
                                (
                                    i16::from_le_bytes([rec[p_off], rec[p_off + 1]]) as i32,
                                    i16::from_le_bytes([rec[p_off + 2], rec[p_off + 3]]) as i32,
                                )
                            } else {
                                (
                                    i32::from_le_bytes(rec[p_off..p_off + 4].try_into().unwrap()),
                                    i32::from_le_bytes(rec[p_off + 4..p_off + 8].try_into().unwrap()),
                                )
                            };
                            p_off += stride;
                            if in_path {
                                let (dx, dy) = apply_xf(device_xf, px as f64, py as f64);
                                if k == 0 {
                                    path_buf.push_str(&format!(" M{dx:.2} {dy:.2}"));
                                } else {
                                    path_buf.push_str(&format!(" L{dx:.2} {dy:.2}"));
                                }
                            } else if k == 0 {
                                d.push_str(&format!(" M{px} {py}"));
                            } else {
                                d.push_str(&format!(" L{px} {py}"));
                            }
                        }
                        if is_poly && c > 0 {
                            if in_path {
                                path_buf.push_str(" Z");
                            } else {
                                d.push_str(" Z");
                            }
                        }
                    }
                    if !in_path && !d.is_empty() {
                        let fill = if is_poly { cur_brush.fill_attr() } else { "none" };
                        let stroke = cur_pen.stroke_attrs(dev_scale, false);
                        if !(fill == "none" && cur_pen.is_null()) {
                            push_drawn(
                                &mut draw_elems,
                                format!(
                                    "<path d=\"{}\" fill=\"{fill}\" fill-rule=\"{fill_rule}\" {stroke}/>",
                                    d.trim()
                                ),
                                device_xf,
                                true,
                                cur_clip,
                            );
                        }
                    }
                }
            }
            38 if rs >= 28 => {
                // EMR_CREATEPEN
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                let style = u32::from_le_bytes(rec[12..16].try_into().unwrap());
                let width = i32::from_le_bytes(rec[16..20].try_into().unwrap()).abs() as f64;
                let color = wmf_color_hex(rec[24], rec[25], rec[26]);
                objects.insert(
                    ih,
                    EmfObj::Pen(EmfPen {
                        style,
                        width,
                        color,
                        geometric: width > 1.0,
                        dash: None,
                    }),
                );
            }
            95 if rs >= 52 => {
                // EMR_EXTCREATEPEN
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                let style = u32::from_le_bytes(rec[28..32].try_into().unwrap());
                let width = u32::from_le_bytes(rec[32..36].try_into().unwrap()) as f64;
                let brush_style = u32::from_le_bytes(rec[36..40].try_into().unwrap());
                let color = wmf_color_hex(rec[40], rec[41], rec[42]);
                let num_entries = u32::from_le_bytes(rec[48..52].try_into().unwrap()) as usize;
                let effective_style = if brush_style == 1 { 5 } else { style };
                let dash = if (style & 0x0F) == 7 && num_entries > 0 && 52 + num_entries * 4 <= rs {
                    let mut parts = Vec::with_capacity(num_entries.min(16));
                    for k in 0..num_entries.min(16) {
                        let v = u32::from_le_bytes(rec[52 + k * 4..56 + k * 4].try_into().unwrap());
                        parts.push(v.max(1).to_string());
                    }
                    Some(parts.join(" "))
                } else {
                    None
                };
                objects.insert(
                    ih,
                    EmfObj::Pen(EmfPen {
                        style: effective_style,
                        width,
                        color,
                        geometric: (style & 0x0001_0000) != 0,
                        dash,
                    }),
                );
            }
            39 if rs >= 24 => {
                // EMR_CREATEBRUSHINDIRECT
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                let style = u32::from_le_bytes(rec[12..16].try_into().unwrap());
                let color = wmf_color_hex(rec[16], rec[17], rec[18]);
                objects.insert(ih, EmfObj::Brush(EmfBrush { style, color }));
            }
            82 if rs >= 20 => {
                // EMR_EXTCREATEFONTINDIRECTW
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                let raw_h = i32::from_le_bytes(rec[12..16].try_into().unwrap());
                let escapement = if rs >= 24 {
                    i32::from_le_bytes(rec[20..24].try_into().unwrap())
                } else {
                    0
                };
                let weight = if rs >= 32 {
                    i32::from_le_bytes(rec[28..32].try_into().unwrap())
                } else {
                    400
                };
                let italic = rs > 32 && rec[32] != 0;
                let charset = if rs > 35 { rec[35] } else { 0 };
                let face = if rs >= 42 {
                    let end = rs.min(104);
                    let mut u16s = Vec::with_capacity((end - 40) / 2);
                    let mut off = 40;
                    while off + 1 < end {
                        let u = u16::from_le_bytes([rec[off], rec[off + 1]]);
                        if u == 0 {
                            break;
                        }
                        u16s.push(u);
                        off += 2;
                    }
                    String::from_utf16_lossy(&u16s)
                } else {
                    "Times New Roman".to_string()
                };
                let (clean_face, eff_weight, eff_italic) = clean_emf_font_face(&face, weight, italic);
                let final_face = if clean_face.is_empty() {
                    "Times New Roman".to_string()
                } else {
                    clean_face
                };
                let h = if raw_h.abs() > 0 && raw_h.abs() < 40_000 {
                    raw_h
                } else {
                    -16
                };
                objects.insert(
                    ih,
                    EmfObj::Font(EmfFont {
                        height: h,
                        escapement,
                        weight: eff_weight,
                        italic: eff_italic,
                        charset,
                        face: final_face,
                    }),
                );
            }
            37 if rs >= 12 => {
                // EMR_SELECTOBJECT (user objects + GDI stock objects 0x80000000..=0x80000013)
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                if (ih & 0x8000_0000) != 0 {
                    match ih & 0x7FFF_FFFF {
                        0 => cur_brush = EmfBrush { style: 0, color: "#ffffff".to_string() },
                        1 => cur_brush = EmfBrush { style: 0, color: "#c0c0c0".to_string() },
                        2 => cur_brush = EmfBrush { style: 0, color: "#808080".to_string() },
                        3 => cur_brush = EmfBrush { style: 0, color: "#404040".to_string() },
                        4 => cur_brush = EmfBrush { style: 0, color: "#000000".to_string() },
                        5 => cur_brush = EmfBrush { style: 1, color: "#ffffff".to_string() },
                        6 => {
                            cur_pen = EmfPen {
                                style: 0,
                                width: 1.0,
                                color: "#ffffff".to_string(),
                                geometric: false,
                                dash: None,
                            }
                        }
                        7 => cur_pen = EmfPen::default(),
                        8 => {
                            cur_pen = EmfPen {
                                style: 5,
                                width: 0.0,
                                color: "#000000".to_string(),
                                geometric: false,
                                dash: None,
                            }
                        }
                        10 | 11 => {
                            cur_font = EmfFont {
                                face: "Courier New".to_string(),
                                ..EmfFont::default()
                            }
                        }
                        12..=17 => {
                            cur_font = EmfFont {
                                face: "Arial".to_string(),
                                ..EmfFont::default()
                            }
                        }
                        _ => {}
                    }
                } else if let Some(obj) = objects.get(&ih) {
                    match obj {
                        EmfObj::Font(f) => cur_font = f.clone(),
                        EmfObj::Pen(p) => cur_pen = p.clone(),
                        EmfObj::Brush(b) => cur_brush = b.clone(),
                    }
                }
            }
            40 if rs >= 12 => {
                // EMR_DELETEOBJECT
                let ih = u32::from_le_bytes(rec[8..12].try_into().unwrap());
                objects.remove(&ih);
                palettes.remove(&ih);
            }
            48 if rs >= 12 => {
                // EMR_SELECTPALETTE
                let handle = emf_dword(rec, 8).unwrap();
                if handle == 0x8000_000F {
                    cur_palette = None;
                } else if palettes.contains_key(&handle) {
                    cur_palette = Some(handle);
                }
            }
            49 if rs >= 16 => {
                // EMR_CREATEPALETTE
                let handle = emf_dword(rec, 8).unwrap();
                let version = u16::from_le_bytes(rec[12..14].try_into().unwrap());
                let count = u16::from_le_bytes(rec[14..16].try_into().unwrap());
                if handle != 0
                    && version == 0x0300
                    && let Some(entries) = palette_entries(rec, 16, count.into())
                {
                    palettes.insert(handle, entries.collect());
                }
            }
            50 if rs >= 20 => {
                // EMR_SETPALETTEENTRIES
                let handle = emf_dword(rec, 8).unwrap();
                let first = emf_dword(rec, 12).unwrap() as usize;
                let count = emf_dword(rec, 16).unwrap() as usize;
                if let Some(entries) = palette_entries(rec, 20, count)
                    && let Some(end) = first.checked_add(count)
                    && let Some(slots) = palettes
                        .get_mut(&handle)
                        .and_then(|p| p.get_mut(first..end))
                {
                    for (slot, entry) in slots.iter_mut().zip(entries) {
                        *slot = entry;
                    }
                }
            }
            51 if rs >= 16 => {
                // EMR_RESIZEPALETTE
                let handle = emf_dword(rec, 8).unwrap();
                let count = emf_dword(rec, 12).unwrap() as usize;
                if count <= u16::MAX as usize
                    && let Some(palette) = palettes.get_mut(&handle)
                {
                    palette.resize(count, [0; 3]);
                }
            }
            76 if rs >= 44 => {
                // EMR_BITBLT
                let x = i32::from_le_bytes(rec[24..28].try_into().unwrap());
                let y = i32::from_le_bytes(rec[28..32].try_into().unwrap());
                let w = i32::from_le_bytes(rec[32..36].try_into().unwrap());
                let h = i32::from_le_bytes(rec[36..40].try_into().unwrap());
                let rop = u32::from_le_bytes(rec[40..44].try_into().unwrap());
                if rop == 0x00CC_0020 {
                    if let Some(image) = bitblt_dib_image(rec) {
                        push_drawn(&mut draw_elems, image, device_xf, true, cur_clip);
                    }
                } else if w != 0 && h != 0 {
                    let rx = x.min(x + w);
                    let ry = y.min(y + h);
                    let rw = w.abs();
                    let rh = h.abs();
                    let fill = match rop {
                        0x00F0_0021 if !cur_brush.is_null() => Some(cur_brush.color.as_str()),
                        0x0000_0042 => Some("#000000"),
                        0x00FF_0062 => Some("#ffffff"),
                        _ => None,
                    };
                    if let Some(fill) = fill {
                        push_drawn(
                            &mut draw_elems,
                            format!(
                                "<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"{fill}\" stroke=\"none\"/>"
                            ),
                            device_xf,
                            true,
                            cur_clip,
                        );
                    }
                }
            }
            77 if rs >= 108 => {
                // EMR_STRETCHBLT
                let x = i32::from_le_bytes(rec[24..28].try_into().unwrap());
                let y = i32::from_le_bytes(rec[28..32].try_into().unwrap());
                let w = i32::from_le_bytes(rec[32..36].try_into().unwrap());
                let h = i32::from_le_bytes(rec[36..40].try_into().unwrap());
                let rop = u32::from_le_bytes(rec[40..44].try_into().unwrap());
                if rop == 0x00CC_0020 {
                    if let Some(image) = stretchblt_dib_image(rec) {
                        push_drawn(&mut draw_elems, image, device_xf, true, cur_clip);
                    }
                } else if w != 0 && h != 0 {
                    let rx = x.min(x + w);
                    let ry = y.min(y + h);
                    let rw = w.abs();
                    let rh = h.abs();
                    let fill = match rop {
                        0x00F0_0021 if !cur_brush.is_null() => Some(cur_brush.color.as_str()),
                        0x0000_0042 => Some("#000000"),
                        0x00FF_0062 => Some("#ffffff"),
                        _ => None,
                    };
                    if let Some(fill) = fill {
                        push_drawn(
                            &mut draw_elems,
                            format!(
                                "<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"{fill}\" stroke=\"none\"/>"
                            ),
                            device_xf,
                            true,
                            cur_clip,
                        );
                    }
                }
            }
            118 if rs >= 36 => {
                // EMR_GRADIENTFILL (0: RECT_H, 1: RECT_V, 2: TRIANGLE)
                let n_ver = u32::from_le_bytes(rec[24..28].try_into().unwrap()) as usize;
                let n_tri = u32::from_le_bytes(rec[28..32].try_into().unwrap()) as usize;
                let ul_mode = u32::from_le_bytes(rec[32..36].try_into().unwrap());
                let ver_end = 36usize.saturating_add(n_ver.saturating_mul(16));
                let read_ver = |idx: usize| -> Option<(i32, i32, u8, u8, u8)> {
                    if idx >= n_ver {
                        return None;
                    }
                    let o = 36 + idx * 16;
                    let vx_i = i32::from_le_bytes(rec[o..o + 4].try_into().unwrap());
                    let vy_i = i32::from_le_bytes(rec[o + 4..o + 8].try_into().unwrap());
                    Some((vx_i, vy_i, rec[o + 9], rec[o + 11], rec[o + 13]))
                };
                if matches!(ul_mode, 0 | 1) && ver_end.saturating_add(n_tri.saturating_mul(8)) <= rs {
                    for k in 0..n_tri {
                        let mo = ver_end + k * 8;
                        let i0 = u32::from_le_bytes(rec[mo..mo + 4].try_into().unwrap()) as usize;
                        let i1 = u32::from_le_bytes(rec[mo + 4..mo + 8].try_into().unwrap()) as usize;
                        if let (Some((x0, y0, r0, g0, b0)), Some((x1, y1, r1, g1, b1))) =
                            (read_ver(i0), read_ver(i1))
                        {
                            let rx = x0.min(x1);
                            let ry = y0.min(y1);
                            let rw = (x1 - x0).abs();
                            let rh = (y1 - y0).abs();
                            if rw > 0 && rh > 0 {
                                let c0 = wmf_color_hex(r0, g0, b0);
                                let c1 = wmf_color_hex(r1, g1, b1);
                                let gid = next_def_id;
                                next_def_id += 1;
                                let (gx2, gy2) = if ul_mode == 0 { ("100%", "0%") } else { ("0%", "100%") };
                                defs.push(format!(
                                    "<linearGradient id=\"eg{gid}\" x1=\"0%\" y1=\"0%\" x2=\"{gx2}\" y2=\"{gy2}\"><stop offset=\"0%\" stop-color=\"{c0}\"/><stop offset=\"100%\" stop-color=\"{c1}\"/></linearGradient>"
                                ));
                                push_drawn(
                                    &mut draw_elems,
                                    format!(
                                        "<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"url(#eg{gid})\" stroke=\"none\"/>"
                                    ),
                                    device_xf,
                                    true,
                                    cur_clip,
                                );
                            }
                        }
                    }
                } else if ul_mode == 2 && ver_end.saturating_add(n_tri.saturating_mul(12)) <= rs {
                    // Fast path: 4 vertices forming a flat-shaded axis-aligned strip (2 triangles),
                    // commonly emitted by Office/Matplotlib for gradient fills.
                    let mut handled_strip = false;
                    if n_ver == 4 && n_tri == 2 {
                        if let (Some(v0), Some(v1), Some(v2), Some(v3)) =
                            (read_ver(0), read_ver(1), read_ver(2), read_ver(3))
                        {
                            let vs = [v0, v1, v2, v3];
                            let min_x = vs.iter().map(|v| v.0).min().unwrap();
                            let max_x = vs.iter().map(|v| v.0).max().unwrap();
                            let min_y = vs.iter().map(|v| v.1).min().unwrap();
                            let max_y = vs.iter().map(|v| v.1).max().unwrap();
                            let is_rect = vs.iter().all(|v| (v.0 == min_x || v.0 == max_x) && (v.1 == min_y || v.1 == max_y));
                            let max_cdiff = (0..4)
                                .flat_map(|a| (a + 1..4).map(move |b| (a, b)))
                                .map(|(a, b)| {
                                    vs[a].2.abs_diff(vs[b].2)
                                        .max(vs[a].3.abs_diff(vs[b].3))
                                        .max(vs[a].4.abs_diff(vs[b].4))
                                })
                                .max()
                                .unwrap_or(0);
                            if is_rect && max_cdiff <= 3 && max_x > min_x && max_y > min_y {
                                let r = (vs.iter().map(|v| u16::from(v.2)).sum::<u16>() / 4) as u8;
                                let g = (vs.iter().map(|v| u16::from(v.3)).sum::<u16>() / 4) as u8;
                                let b = (vs.iter().map(|v| u16::from(v.4)).sum::<u16>() / 4) as u8;
                                let fill = wmf_color_hex(r, g, b);
                                push_drawn(
                                    &mut draw_elems,
                                    format!(
                                        "<rect x=\"{min_x}\" y=\"{min_y}\" width=\"{}\" height=\"{}\" fill=\"{fill}\" stroke=\"none\"/>",
                                        max_x - min_x,
                                        max_y - min_y
                                    ),
                                    device_xf,
                                    true,
                                    cur_clip,
                                );
                                handled_strip = true;
                            }
                        }
                    }
                    if !handled_strip {
                        for k in 0..n_tri {
                            let mo = ver_end + k * 12;
                            let i0 = u32::from_le_bytes(rec[mo..mo + 4].try_into().unwrap()) as usize;
                            let i1 = u32::from_le_bytes(rec[mo + 4..mo + 8].try_into().unwrap()) as usize;
                            let i2 = u32::from_le_bytes(rec[mo + 8..mo + 12].try_into().unwrap()) as usize;
                            if let (Some(v0), Some(v1), Some(v2)) = (read_ver(i0), read_ver(i1), read_ver(i2)) {
                                let vs = [v0, v1, v2];
                                let cdiff = |a: (i32, i32, u8, u8, u8), b: (i32, i32, u8, u8, u8)| -> u16 {
                                    u16::from(a.2.abs_diff(b.2))
                                        + u16::from(a.3.abs_diff(b.3))
                                        + u16::from(a.4.abs_diff(b.4))
                                };
                                let pairs = [(0, 1, cdiff(v0, v1)), (0, 2, cdiff(v0, v2)), (1, 2, cdiff(v1, v2))];
                                let &(pa, pb, max_d) = pairs.iter().max_by_key(|p| p.2).unwrap();
                                let fill = if max_d <= 12 {
                                    let r = ((u16::from(v0.2) + u16::from(v1.2) + u16::from(v2.2)) / 3) as u8;
                                    let g = ((u16::from(v0.3) + u16::from(v1.3) + u16::from(v2.3)) / 3) as u8;
                                    let b = ((u16::from(v0.4) + u16::from(v1.4) + u16::from(v2.4)) / 3) as u8;
                                    wmf_color_hex(r, g, b)
                                } else {
                                    let gid = next_def_id;
                                    next_def_id += 1;
                                    let va = vs[pa];
                                    let vb = vs[pb];
                                    let ca = wmf_color_hex(va.2, va.3, va.4);
                                    let cb = wmf_color_hex(vb.2, vb.3, vb.4);
                                    defs.push(format!(
                                        "<linearGradient id=\"eg{gid}\" gradientUnits=\"userSpaceOnUse\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\"><stop offset=\"0%\" stop-color=\"{ca}\"/><stop offset=\"100%\" stop-color=\"{cb}\"/></linearGradient>",
                                        va.0, va.1, vb.0, vb.1
                                    ));
                                    format!("url(#eg{gid})")
                                };
                                push_drawn(
                                    &mut draw_elems,
                                    format!(
                                        "<polygon points=\"{},{} {},{} {},{}\" fill=\"{fill}\" stroke=\"none\"/>",
                                        v0.0, v0.1, v1.0, v1.1, v2.0, v2.1
                                    ),
                                    device_xf,
                                    true,
                                    cur_clip,
                                );
                            }
                        }
                    }
                }
            }
            114 if rs >= 108 => {
                // EMR_ALPHABLEND
                if let Some(image) = alphablend_dib_image(rec) {
                    push_drawn(&mut draw_elems, image, device_xf, true, cur_clip);
                }
            }
            81 if rs >= 80 => {
                // MS-EMF 2.3.1.7. Bounds describe the ink and may already be
                // in device coordinates. The transfer uses xDest/cxDest.
                if rop == Some(SRCCOPY) {
                    if let Some(image) = read_stretch_dib(rec, palette)
                        && let Some(svg) = image.svg()
                    {
                        // A single SRCCOPY transfer already contains all of the
                        // source pixels. Preserve its placement and physical frame.
                        standalone_dib = pos - rs == hdr_sz
                            && emf_dword(data, 52) == Some(3)
                            && emf_dword(data, pos) == Some(14)
                            && emf_dword(data, pos + 4)
                                .is_some_and(|size| size >= 20 && size as usize == data.len() - pos);
                        push_drawn(&mut draw_elems, svg, device_xf, true, cur_clip);
                    }
                } else {
                    let coord = |offset| i64::from(emf_dword(rec, offset).unwrap() as i32);
                    let (x, y, w, h) = (coord(24), coord(28), coord(72), coord(76));
                    let fill = match rop {
                        Some(0x00F0_0021) if !cur_brush.is_null() => Some(cur_brush.color.as_str()),
                        Some(0x0000_0042) => Some("#000000"),
                        Some(0x00FF_0062) => Some("#ffffff"),
                        _ => None,
                    };
                    if w != 0
                        && h != 0
                        && let Some(fill) = fill
                    {
                        let (x, y) = (x + (w + 1).min(0), y + (h + 1).min(0));
                        let (w, h) = (w.abs(), h.abs());
                        let rect = format!(
                            r#"<rect x="{x}" y="{y}" width="{w}" height="{h}" fill="{fill}"/>"#
                        );
                        push_drawn(&mut draw_elems, rect, device_xf, true, cur_clip);
                    }
                }
            }
            70 if rs >= 16 && rec.get(12..16) == Some(b"EMF+") => {
                let size = u32::from_le_bytes(rec[8..12].try_into().unwrap()) as usize;
                if let Some(comment) = 12usize.checked_add(size).and_then(|end| rec.get(16..end)) {
                    plus_comments.push(comment);
                }
            }
            84 | 83 if rs >= 76 => {
                // EMR_EXTTEXTOUTW (84) / EMR_EXTTEXTOUTA (83)
                let is_wide = rt == 84;
                let rec_x = i32::from_le_bytes(rec[36..40].try_into().unwrap());
                let rec_y = i32::from_le_bytes(rec[40..44].try_into().unwrap());
                let nch = u32::from_le_bytes(rec[44..48].try_into().unwrap()) as usize;
                let off_str = u32::from_le_bytes(rec[48..52].try_into().unwrap()) as usize;
                let opts = u32::from_le_bytes(rec[52..56].try_into().unwrap());
                let off_dx = u32::from_le_bytes(rec[72..76].try_into().unwrap()) as usize;

                if (opts & 0x02) != 0 {
                    // ETO_OPAQUE background rectangle
                    let rl = i32::from_le_bytes(rec[56..60].try_into().unwrap());
                    let rt_y = i32::from_le_bytes(rec[60..64].try_into().unwrap());
                    let rr = i32::from_le_bytes(rec[64..68].try_into().unwrap());
                    let rb = i32::from_le_bytes(rec[68..72].try_into().unwrap());
                    let rx = rl.min(rr);
                    let ry = rt_y.min(rb);
                    let rw = (rr - rl).abs();
                    let rh = (rb - rt_y).abs();
                    if rw > 0 && rh > 0 {
                        push_drawn(
                            &mut draw_elems,
                            format!(
                                "<rect x=\"{rx}\" y=\"{ry}\" width=\"{rw}\" height=\"{rh}\" fill=\"{cur_bk_color}\" stroke=\"none\"/>"
                            ),
                            device_xf,
                            true,
                            cur_clip,
                        );
                    }
                }

                let byte_len = if is_wide { nch.saturating_mul(2) } else { nch };
                if nch > 0 && (opts & 0x10) == 0 && off_str >= 76 && off_str + byte_len <= rs {
                    let is_symbol = cur_font.charset == 2 || cur_font.face.eq_ignore_ascii_case("symbol");
                    let txt = if is_wide {
                        let mut u16s = Vec::with_capacity(nch);
                        for k in 0..nch {
                            u16s.push(u16::from_le_bytes([
                                rec[off_str + k * 2],
                                rec[off_str + k * 2 + 1],
                            ]));
                        }
                        if is_symbol {
                            decode_emf_symbol_u16s(&u16s)
                        } else {
                            String::from_utf16_lossy(&u16s)
                        }
                    } else if is_symbol {
                        let mut s = String::with_capacity(nch * 2);
                        for &b in &rec[off_str..off_str + nch] {
                            if let Some(ch) = decode_symbol_byte(b) {
                                s.push(ch);
                            } else {
                                s.push(b as char);
                            }
                        }
                        s
                    } else {
                        let raw_bytes = &rec[off_str..off_str + nch];
                        let use_cp1252 = cur_font.charset == 0
                            && !raw_bytes.windows(2).any(|w| w[0] >= 0xC0 && w[1] >= 0xC0);
                        raw_bytes
                            .iter()
                            .map(|&b| {
                                if use_cp1252 {
                                    decode_cp1252_byte(b)
                                } else {
                                    decode_cp1251_byte(b)
                                }
                            })
                            .collect()
                    };

                    let update_cp = (text_align & 0x01) != 0;
                    let (ptx, pty) = if update_cp { (cur_x, cur_y) } else { (rec_x, rec_y) };
                    let dx_stride = if (opts & 0x2000) != 0 { 8 } else { 4 }; // ETO_PDY
                    let dx_vals: Option<Vec<i32>> = if off_dx >= 76 && off_dx + nch * dx_stride <= rs {
                        let mut v = Vec::with_capacity(nch);
                        for k in 0..nch {
                            let o = off_dx + k * dx_stride;
                            v.push(i32::from_le_bytes(rec[o..o + 4].try_into().unwrap()));
                        }
                        Some(v)
                    } else {
                        None
                    };

                    if !txt.trim().is_empty() {
                        let fsz_logical = if cur_font.height < 0 {
                            -cur_font.height as f64
                        } else if cur_font.height > 0 {
                            (cur_font.height as f64) * 0.85
                        } else {
                            16.0
                        };
                        let face_low = cur_font.face.to_ascii_lowercase();
                        let fam_raw = if is_symbol || face_low == "system" || face_low.is_empty() {
                            "Times New Roman"
                        } else {
                            cur_font.face.as_str()
                        };
                        let fam = svg_font_family_stack(fam_raw);
                        let weight_attr = if cur_font.weight >= 600 {
                            " font-weight=\"bold\""
                        } else {
                            ""
                        };
                        let style_attr = if cur_font.italic {
                            " font-style=\"italic\""
                        } else {
                            ""
                        };
                        let anchor = match text_align & 0x06 {
                            0x06 => "middle",
                            0x02 => "end",
                            _ => "start",
                        };
                        let has_matrix_rot = device_xf[1].abs() > 1e-4 || device_xf[2].abs() > 1e-4;
                        let esc_deg = (cur_font.escapement as f64) / 10.0;

                        if has_matrix_rot {
                            // Preserve exact rotation/shear in `device_xf` by placing text in logical coords inside matrix<g>.
                            // In Win32 GDI, TA_TOP places the character cell top (internalLeading + ascent ~ 0.89em above baseline).
                            let dy_align = match text_align & 24 {
                                24 => 0.0,            // TA_BASELINE
                                8 => -fsz_logical * 0.20,
                                _ => fsz_logical * 0.89,
                            };
                            let rot_attr = if cur_font.escapement != 0 {
                                format!(" transform=\"rotate({:.2} {ptx} {pty})\"", -esc_deg)
                            } else {
                                String::new()
                            };
                            let ly = pty as f64 + dy_align;
                            let trimmed = txt.trim();
                            let elem = format!(
                                "<text x=\"{ptx}\" y=\"{ly:.1}\" font-family=\"{fam}\" font-size=\"{fsz_logical:.1}\"{weight_attr}{style_attr} text-anchor=\"{anchor}\" fill=\"{cur_text_color}\"{rot_attr}>{}</text>",
                                xml_escape(trimmed)
                            );
                            push_drawn(&mut draw_elems, elem, device_xf, true, cur_clip);

                            let (tx, ty) = apply_xf(device_xf, ptx as f64, pty as f64);
                            let eff_h = (fsz_logical * dev_scale).clamp(4.0, (vh * 0.95).max(14.0));
                            search_text_elems.push(format!(
                                "<text x=\"{tx:.1}\" y=\"{ty:.1}\" font-family=\"{fam}\" font-size=\"{eff_h:.1}\">{}</text>",
                                xml_escape(trimmed)
                            ));
                        } else {
                            let (tx, ty) = apply_xf(device_xf, ptx as f64, pty as f64);
                            let sy_scale = device_xf[3].abs().max(0.05);
                            let sx_scale = device_xf[0].abs().max(0.05);
                            let eff_h = fsz_logical * sy_scale;
                            let fsz = eff_h.clamp(4.0, (vh * 0.95).max(14.0));
                            let dy_align = match text_align & 24 {
                                24 => 0.0,            // TA_BASELINE
                                8 => -eff_h * 0.20,   // TA_BOTTOM
                                _ => eff_h * 0.89,    // TA_TOP (internalLeading + ascent)
                            };
                            let sy = ty + dy_align;
                            let rot_attr = if cur_font.escapement != 0 {
                                format!(" transform=\"rotate({:.2} {tx:.1} {ty:.1})\"", -esc_deg)
                            } else {
                                String::new()
                            };

                            // Split text only if Dx contains large tabular column jumps (> 2.5x em)
                            // on horizontal unaligned (`start`) strings.
                            let split_by_dx = cur_font.escapement == 0
                                && anchor == "start"
                                && dx_vals.as_ref().is_some_and(|dx| {
                                    dx.len() > 1
                                        && dx[..dx.len() - 1]
                                            .iter()
                                            .any(|&d| (d as f64) > fsz_logical * 2.5)
                                });
                            if split_by_dx {
                                let dx = dx_vals.as_ref().unwrap();
                                let chars: Vec<char> = txt.chars().collect();
                                if chars.len() == dx.len() {
                                    let mut seg = String::new();
                                    let mut seg_x = tx;
                                    let mut cx = tx;
                                    for (i, (&ch, &step)) in chars.iter().zip(dx.iter()).enumerate() {
                                        if seg.is_empty() {
                                            seg_x = cx;
                                        }
                                        seg.push(ch);
                                        cx += (step as f64) * sx_scale;
                                        let is_jump = i + 1 < dx.len()
                                            && (step as f64) > fsz_logical * 2.5;
                                        if is_jump || i + 1 == dx.len() {
                                            let st = seg.trim();
                                            if !st.is_empty() {
                                                let elem = format!(
                                                    "<text x=\"{seg_x:.1}\" y=\"{sy:.1}\" font-family=\"{fam}\" font-size=\"{fsz:.1}\"{weight_attr}{style_attr} text-anchor=\"start\" fill=\"{cur_text_color}\">{}</text>",
                                                    xml_escape(st)
                                                );
                                                push_drawn(&mut draw_elems, elem, device_xf, false, cur_clip);
                                                search_text_elems.push(format!(
                                                    "<text x=\"{seg_x:.1}\" y=\"{sy:.1}\" font-family=\"{fam}\" font-size=\"{fsz:.1}\">{}</text>",
                                                    xml_escape(st)
                                                ));
                                            }
                                            seg.clear();
                                        }
                                    }
                                }
                            } else {
                                let trimmed = txt.trim();
                                // Для горизонтального LTR-текста с массивом Dx (EMR_EXTTEXTOUTW/A)
                                // сохраняем точные позиции символов из GDI, чтобы в Open-режиме
                                // строки таблиц/графиков не вылезали за viewBox и не наезжали на соседние колонки.
                                let dx_placed = if cur_font.escapement == 0 {
                                    dx_vals.as_ref().and_then(|dx| {
                                        let chars: Vec<char> = txt.chars().collect();
                                        if chars.len() != dx.len()
                                            || chars.len() <= 1
                                            || !chars.iter().all(|&c| is_simple_ltr_dx_char(c))
                                            || !dx.iter().all(|&d| d >= 0)
                                        {
                                            return None;
                                        }
                                        let first = chars.iter().position(|c| !c.is_whitespace())?;
                                        let last = chars.iter().rposition(|c| !c.is_whitespace())?;
                                        let total_dx: f64 = dx.iter().map(|&d| (d as f64) * sx_scale).sum();
                                        if total_dx <= 0.0 || last <= first {
                                            return None;
                                        }
                                        let base_x = match anchor {
                                            "end" => tx - total_dx,
                                            "middle" => tx - total_dx * 0.5,
                                            _ => tx,
                                        };
                                        let mut cx = base_x
                                            + dx[..first].iter().map(|&d| (d as f64) * sx_scale).sum::<f64>();
                                        let mut xs = String::with_capacity((last - first + 1) * 6);
                                        for (idx_k, &step) in dx[first..=last].iter().enumerate() {
                                            if idx_k > 0 {
                                                xs.push(' ');
                                            }
                                            use std::fmt::Write as _;
                                            let _ = write!(xs, "{cx:.1}");
                                            cx += (step as f64) * sx_scale;
                                        }
                                        let slice_txt: String = chars[first..=last].iter().collect();
                                        Some((xs, slice_txt))
                                    })
                                } else {
                                    None
                                };
                                let elem = if let Some((x_list, slice_txt)) = dx_placed {
                                    format!(
                                        "<text x=\"{x_list}\" y=\"{sy:.1}\" font-family=\"{fam}\" font-size=\"{fsz:.1}\"{weight_attr}{style_attr} text-anchor=\"start\" fill=\"{cur_text_color}\" xml:space=\"preserve\">{}</text>",
                                        xml_escape(&slice_txt)
                                    )
                                } else {
                                    format!(
                                        "<text x=\"{tx:.1}\" y=\"{sy:.1}\" font-family=\"{fam}\" font-size=\"{fsz:.1}\"{weight_attr}{style_attr} text-anchor=\"{anchor}\" fill=\"{cur_text_color}\"{rot_attr}>{}</text>",
                                        xml_escape(trimmed)
                                    )
                                };
                                push_drawn(&mut draw_elems, elem, device_xf, false, cur_clip);
                                search_text_elems.push(format!(
                                    "<text x=\"{tx:.1}\" y=\"{sy:.1}\" font-family=\"{fam}\" font-size=\"{fsz:.1}\"{rot_attr}>{}</text>",
                                    xml_escape(trimmed)
                                ));
                            }
                        }
                    }

                    if update_cp {
                        if let Some(ref dx) = dx_vals {
                            cur_x = ptx.saturating_add(dx.iter().sum::<i32>());
                        } else {
                            let fsz_l = cur_font.height.abs().max(1) as f64;
                            cur_x = ptx.saturating_add(
                                ((txt.chars().count() as f64) * fsz_l * 0.55).round() as i32,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }

    if search_text_elems.is_empty()
        && draw_elems.is_empty()
        && (!allow_gdi_png || crate::metrics::is_pure_rust() || !cfg!(windows))
        && let Some(image) = emf_plus_bitmap_element(&plus_comments)
    {
        draw_elems.push(image);
    }
    if search_text_elems.is_empty() && draw_elems.is_empty() {
        return None;
    }

    // Если доступен нативный растровый рендер EMF (Windows GDI+), совмещаем
    // пиксельно-точную диаграмму с невидимым поисковым текстовым слоем SVG.
    if allow_gdi_png && !standalone_dib && let Some(png) = wmf_emf_to_png(data) {
        if search_text_elems.is_empty() {
            return None; // Без текста чистый PNG компактнее и быстрее
        }
        let b64 = base64_encode(&png);
        let mut svg = String::with_capacity(b64.len() + search_text_elems.len() * 96 + 256);
        svg.push_str(&format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"{vx} {vy} {vw} {vh}\" width=\"{vw}\" height=\"{vh}\" preserveAspectRatio=\"none\">\n"
        ));
        svg.push_str(&format!(
            "<image x=\"{vx}\" y=\"{vy}\" width=\"{vw}\" height=\"{vh}\" href=\"data:image/png;base64,{b64}\"/>\n"
        ));
        svg.push_str("<g fill=\"#000000\" fill-opacity=\"0\">\n");
        for t in search_text_elems {
            svg.push_str(&t);
            svg.push('\n');
        }
        svg.push_str("</g>\n</svg>\n");
        return Some(svg.into_bytes());
    }

    // Pure-Rust / Linux векторный fallback без GDI+ (в строгом порядке GDI painter's order)
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"{vx} {vy} {vw} {vh}\" width=\"{vw}\" height=\"{vh}\" preserveAspectRatio=\"none\">\n"
    );
    if !defs.is_empty() {
        svg.push_str("<defs>\n");
        for d in defs {
            svg.push_str(&d);
            svg.push('\n');
        }
        svg.push_str("</defs>\n");
    }
    for elem in draw_elems {
        svg.push_str(&elem);
        svg.push('\n');
    }
    svg.push_str("</svg>\n");
    Some(svg.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_rec(buf: &mut Vec<u8>, rfn: u16, body: &[u8]) {
        assert_eq!(body.len() % 2, 0);
        let rsz_words = (3 + body.len() / 2) as u32;
        buf.extend_from_slice(&rsz_words.to_le_bytes());
        buf.extend_from_slice(&rfn.to_le_bytes());
        buf.extend_from_slice(body);
    }

    fn build_standard_wmf(records: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + records.len() + 6);
        let total_words = ((18 + records.len() + 6) / 2) as u32;
        out.extend_from_slice(&1u16.to_le_bytes()); // mtType = memory
        out.extend_from_slice(&9u16.to_le_bytes()); // mtHeaderSize = 9 words
        out.extend_from_slice(&0x0300u16.to_le_bytes()); // mtVersion
        out.extend_from_slice(&total_words.to_le_bytes()); // mtSize
        out.extend_from_slice(&4u16.to_le_bytes()); // mtNoObjects
        out.extend_from_slice(&32u32.to_le_bytes()); // mtMaxRecord
        out.extend_from_slice(&0u16.to_le_bytes()); // mtNoParameters
        out.extend_from_slice(records);
        push_rec(&mut out, 0x0000, &[]); // META_EOF
        out
    }

    #[test]
    fn svg_font_family_stack_maps_ms_families_and_parses_in_svg() {
        let arial = svg_font_family_stack("Arial");
        assert!(arial.starts_with("Arial, Liberation Sans,"), "{arial}");
        assert!(arial.ends_with("sans-serif"), "{arial}");

        let tnr = svg_font_family_stack("Times New Roman");
        assert!(tnr.starts_with("Times New Roman, Liberation Serif,"), "{tnr}");
        assert!(tnr.ends_with("serif"), "{tnr}");

        let calibri = svg_font_family_stack("Calibri");
        assert!(calibri.starts_with("Calibri, Carlito,"), "{calibri}");

        let aptos = svg_font_family_stack_with_defaults("Aptos", &["Calibri", "Arial"]);
        assert!(aptos.starts_with("Aptos, Intos, Calibri, Arial, Carlito,"), "{aptos}");

        let cjk = svg_font_family_stack("宋体");
        assert!(cjk.contains("'宋体'") && cjk.contains("Noto Sans SC"), "{cjk}");

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="40" viewBox="0 0 100 40"><text x="4" y="20" font-family="{arial}" font-size="12">Hi</text><text x="4" y="36" font-family="{cjk}" font-size="12">中文</text></svg>"#
        );
        assert!(svg.contains("<svg "));
    }

    #[test]
    fn wmf_to_svg_rejects_short_and_corrupt_buffers() {
        assert!(wmf_to_svg(&[]).is_none());
        assert!(wmf_to_svg(&[0u8; 10]).is_none());
        assert!(wmf_to_svg(&[0xFFu8; 64]).is_none());
    }

    #[test]
    fn emf_plus_uses_the_bitmap_object_and_draw_image_rectangle() {
        fn record(kind: u16, flags: u16, data: &[u8]) -> Vec<u8> {
            let length = data.len() as u32;
            let mut result = Vec::new();
            result.extend(kind.to_le_bytes());
            result.extend(flags.to_le_bytes());
            result.extend((length + 12).to_le_bytes());
            result.extend(length.to_le_bytes());
            result.extend(data);
            result
        }

        let mut bitmap: Vec<u8> = [0xDBC0_1002u32, 1, 2, 1, 8, 0x000E_200B, 0]
            .into_iter().flat_map(u32::to_le_bytes).collect();
        bitmap.extend([0, 0, 128, 128, 255, 0, 0, 255]);
        assert_eq!(emf_plus_bitmap(&bitmap).unwrap().into_raw(), [255, 0, 0, 128, 0, 0, 255, 255]);
        assert!(emf_plus_bitmap(&bitmap[..bitmap.len() - 1]).is_none());

        let object = record(0x4008, 0x0501, &bitmap);
        let mut draw: Vec<u8> = [u32::MAX, 2].into_iter().flat_map(u32::to_le_bytes).collect();
        draw.extend([1.0f32, 0.0, 1.0, 1.0].into_iter().flat_map(f32::to_le_bytes));
        draw.extend([25i16, 30, 4, 2].into_iter().flat_map(i16::to_le_bytes));
        let src = emf_plus_bitmap_element(&[&object, &record(0x401A, 0x4001, &draw)]).unwrap();
        assert!(src.contains(r#"<image x="25" y="30" width="4" height="2""#));
        assert!(src.contains("data:image/png;base64,iVBOR"));
        assert!(emf_plus_bitmap_element(&[&object, &record(0x401A, 0x4002, &draw)]).is_none());
        draw[16..20].copy_from_slice(&2.0f32.to_le_bytes());
        assert!(emf_plus_bitmap_element(&[&object, &record(0x401A, 0x4001, &draw)]).is_none());
    }

    #[test]
    fn wmf_to_svg_converts_standard_wmf_with_text_and_line() {
        let mut recs = Vec::new();
        // SETWINDOWORG (y=0, x=0) and SETWINDOWEXT (y=200, x=600)
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&200i16.to_le_bytes());
        ext.extend_from_slice(&600i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        // MOVETO (y=100, x=10) -> LINETO (y=100, x=250)
        let mut mv = Vec::new();
        mv.extend_from_slice(&100i16.to_le_bytes());
        mv.extend_from_slice(&10i16.to_le_bytes());
        push_rec(&mut recs, 0x0214, &mv);
        let mut ln = Vec::new();
        ln.extend_from_slice(&100i16.to_le_bytes());
        ln.extend_from_slice(&250i16.to_le_bytes());
        push_rec(&mut recs, 0x0213, &ln);
        // EXTTEXTOUT: y=80, x=20, nch=4, opts=0, bytes="x=5" + CP1251 'А'(0xC0)
        let mut txt = Vec::new();
        txt.extend_from_slice(&80i16.to_le_bytes());
        txt.extend_from_slice(&20i16.to_le_bytes());
        txt.extend_from_slice(&4u16.to_le_bytes());
        txt.extend_from_slice(&0u16.to_le_bytes());
        txt.extend_from_slice(&[b'x', b'=', b'5', 0xC0]);
        push_rec(&mut recs, 0x0A32, &txt);

        let wmf = build_standard_wmf(&recs);
        let svg_bytes = wmf_to_svg(&wmf).expect("valid WMF must convert to SVG");
        let svg = String::from_utf8(svg_bytes).unwrap();
        assert!(svg.contains("viewBox=\"0 0 600 200\""));
        assert!(svg.contains("preserveAspectRatio=\"none\""));
        assert!(svg.contains("<line x1=\"10\" y1=\"100\" x2=\"250\" y2=\"100\""));
        assert!(svg.contains(">x=5А</text>"));
    }

    #[test]
    fn filled_wmf_polygons_stay_vector_in_native_mode() {
        let mut records = Vec::new();
        push_rec(&mut records, 0x020B, &[0; 4]);
        push_rec(&mut records, 0x020C, &[80, 0, 100, 0]);
        let pen_style_offset = records.len() + 6;
        push_rec(&mut records, 0x02FA, &[5, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        push_rec(&mut records, 0x02FC, &[0, 0, 32, 64, 96, 0, 0, 0]);
        push_rec(&mut records, 0x012D, &[0, 0]);
        push_rec(&mut records, 0x012D, &[1, 0]);
        push_rec(&mut records, 0x0324, &[3, 0, 10, 0, 10, 0, 80, 0, 10, 0, 10, 0, 70, 0]);

        let wmf = build_standard_wmf(&records);
        let svg = String::from_utf8(wmf_to_svg_inner(&wmf, false).unwrap()).unwrap();
        assert!(svg.contains(r##"<polygon points="10,10 80,10 10,70" fill="#204060""##));
        assert!(svg.contains(r#"stroke="none""#));

        let mut stroked = records.clone();
        stroked[pen_style_offset] = 0;
        assert!(wmf_to_svg_inner(&build_standard_wmf(&stroked), false).is_none());

        push_rec(&mut records, 0x020B, &[1, 0, 0, 0]);
        assert!(wmf_to_svg_inner(&build_standard_wmf(&records), false).is_none());
    }

    #[test]
    fn wmf_to_svg_handles_aldus_header_and_symbol_font() {
        let mut recs = Vec::new();
        // CREATEFONTINDIRECT: height=-24, weight=400, charset=2 (SYMBOL), face="Symbol\0"
        let mut font = vec![0u8; 26];
        font[0..2].copy_from_slice(&(-24i16).to_le_bytes());
        font[8..10].copy_from_slice(&400i16.to_le_bytes());
        font[13] = 2; // SYMBOL_CHARSET
        font[18..24].copy_from_slice(b"Symbol");
        push_rec(&mut recs, 0x02FB, &font);
        push_rec(&mut recs, 0x012D, &0u16.to_le_bytes()); // SELECTOBJECT(0)
        // TEXTOUT: nch=2, bytes=[0x61 ('α'), 0xB1 ('±')], y=50, x=15
        let mut t = Vec::new();
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&[0x61, 0xB1]);
        t.extend_from_slice(&50i16.to_le_bytes());
        t.extend_from_slice(&15i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t);

        let std_wmf = build_standard_wmf(&recs);
        let mut aldus = vec![0u8; 22];
        aldus[0..4].copy_from_slice(&0x9AC6CDD7u32.to_le_bytes());
        aldus[6..8].copy_from_slice(&0i16.to_le_bytes());
        aldus[8..10].copy_from_slice(&0i16.to_le_bytes());
        aldus[10..12].copy_from_slice(&400i16.to_le_bytes());
        aldus[12..14].copy_from_slice(&120i16.to_le_bytes());
        aldus[14..16].copy_from_slice(&1440u16.to_le_bytes());
        aldus.extend_from_slice(&std_wmf);

        let svg = String::from_utf8(wmf_to_svg(&aldus).expect("Aldus WMF must convert")).unwrap();
        assert!(svg.contains("viewBox=\"0 0 400 120\""));
        assert!(svg.contains(">α±</text>"));
    }

    #[test]
    fn wmf_to_svg_falls_back_on_unsupported_record_or_mt_extra() {
        let mut recs = Vec::new();
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&100i16.to_le_bytes());
        ext.extend_from_slice(&100i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        // Неподдерживаемая запись 0x0F43 (META_STRETCHDIB)
        push_rec(&mut recs, 0x0F43, &[0, 0, 0, 0]);
        assert!(wmf_to_svg(&build_standard_wmf(&recs)).is_none());

        // Шрифт MT Extra должен уходить в fallback (None)
        let mut recs_mt = Vec::new();
        push_rec(&mut recs_mt, 0x020B, &[0, 0, 0, 0]);
        push_rec(&mut recs_mt, 0x020C, &ext);
        let mut font = vec![0u8; 28];
        font[0..2].copy_from_slice(&(-18i16).to_le_bytes());
        font[18..26].copy_from_slice(b"MT Extra");
        push_rec(&mut recs_mt, 0x02FB, &font);
        push_rec(&mut recs_mt, 0x012D, &0u16.to_le_bytes());
        let mut t = Vec::new();
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&[b'a', b'b']);
        t.extend_from_slice(&20i16.to_le_bytes());
        t.extend_from_slice(&10i16.to_le_bytes());
        push_rec(&mut recs_mt, 0x0521, &t);
        assert!(wmf_to_svg(&build_standard_wmf(&recs_mt)).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn ensure_aldus_wmf_header_synthesizes_valid_checksum() {
        let mut recs = Vec::new();
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&300i16.to_le_bytes());
        ext.extend_from_slice(&500i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        let std_wmf = build_standard_wmf(&recs);

        let wrapped = ensure_aldus_wmf_header(&std_wmf);
        assert_eq!(wrapped.len(), std_wmf.len() + 22);
        assert_eq!(&wrapped[0..4], &[0xD7, 0xCD, 0xC6, 0x9A]);
        let mut chk = 0u16;
        for chunk in wrapped[0..20].chunks_exact(2) {
            chk ^= u16::from_le_bytes([chunk[0], chunk[1]]);
        }
        assert_eq!(u16::from_le_bytes([wrapped[20], wrapped[21]]), chk);
    }

    #[cfg(windows)]
    #[test]
    fn ensure_aldus_wmf_header_uses_origin_after_extent() {
        let mut records = Vec::new();
        let extents = [200i16, 500].into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();
        let origin = [-80i16, -150].into_iter().flat_map(i16::to_le_bytes).collect::<Vec<_>>();
        push_rec(&mut records, 0x020C, &extents);
        push_rec(&mut records, 0x020B, &origin);
        let wmf = build_standard_wmf(&records);
        let result = ensure_aldus_wmf_header(&wmf);
        let bounds = result[6..14]
            .chunks_exact(2)
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        assert_eq!(bounds, [-150, -80, 350, 120]);
        assert_eq!(&result[22..], wmf);
    }

    #[test]
    fn wmf_to_svg_supports_ta_updatecp_and_dx_character_offsets() {
        let mut recs = Vec::new();
        // SETTEXTALIGN 0x0019 = TA_UPDATECP (0x01) | TA_BASELINE (0x18)
        push_rec(&mut recs, 0x012E, &0x0019u16.to_le_bytes());
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&1000i16.to_le_bytes());
        ext.extend_from_slice(&3000i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        // MOVETO (y=768, x=705)
        let mut mv = Vec::new();
        mv.extend_from_slice(&768i16.to_le_bytes());
        mv.extend_from_slice(&705i16.to_le_bytes());
        push_rec(&mut recs, 0x0214, &mv);
        // EXTTEXTOUT with (x=0, y=0) ignored due to TA_UPDATECP, nch=2 "CC", Dx=[1544, 240]
        let mut txt = Vec::new();
        txt.extend_from_slice(&0i16.to_le_bytes());
        txt.extend_from_slice(&0i16.to_le_bytes());
        txt.extend_from_slice(&2u16.to_le_bytes());
        txt.extend_from_slice(&0u16.to_le_bytes());
        txt.extend_from_slice(b"CC");
        txt.extend_from_slice(&1544i16.to_le_bytes());
        txt.extend_from_slice(&240i16.to_le_bytes());
        push_rec(&mut recs, 0x0A32, &txt);

        let svg = String::from_utf8(
            wmf_to_svg(&build_standard_wmf(&recs)).expect("TA_UPDATECP WMF must convert"),
        )
        .unwrap();
        assert!(svg.contains("x=\"705\" y=\"768.0\""), "first glyph must use cur_x/cur_y: {svg}");
        assert!(svg.contains("x=\"2249\" y=\"768.0\""), "second glyph must offset by dx[0]=1544: {svg}");
    }

    #[test]
    fn wmf_exttextout_clip_is_local_to_the_record() {
        let mut records = Vec::new();
        push_rec(&mut records, 0x020B, &[0; 4]);
        push_rec(&mut records, 0x020C, &[100, 0, 100, 0]);

        let mut clipped = Vec::new();
        for value in [40i16, 5, 2, 4, 10, 20, 80, 90] {
            clipped.extend_from_slice(&value.to_le_bytes());
        }
        clipped.extend_from_slice(b"AB");
        clipped.extend_from_slice(&30i16.to_le_bytes());
        clipped.extend_from_slice(&30i16.to_le_bytes());
        push_rec(&mut records, 0x0A32, &clipped);

        let unclipped = [60, 0, 5, 0, 1, 0, 0, 0, b'C', 0];
        push_rec(&mut records, 0x0A32, &unclipped);

        let svg = String::from_utf8(wmf_to_svg(&build_standard_wmf(&records)).unwrap()).unwrap();
        let document = roxmltree::Document::parse(&svg).unwrap();
        let clip = document
            .descendants()
            .find(|node| node.tag_name().name() == "clipPath")
            .unwrap();
        let bounds = clip.first_element_child().unwrap();
        assert_eq!(bounds.attribute("x"), Some("10"));
        assert_eq!(bounds.attribute("y"), Some("20"));
        assert_eq!(bounds.attribute("width"), Some("70"));
        assert_eq!(bounds.attribute("height"), Some("70"));

        let clips: Vec<_> = document
            .descendants()
            .filter(|n| n.tag_name().name() == "text")
            .map(|text| {
                (
                    text.text(),
                    text.parent_element().unwrap().attribute("clip-path"),
                )
            })
            .collect();
        assert_eq!(
            clips,
            vec![
                (Some("A"), Some("url(#wc0)")),
                (Some("B"), Some("url(#wc0)")),
                (Some("C"), None),
            ]
        );
    }

    #[test]
    fn wmf_symbol_maps_extended_brackets_and_integrals() {
        let mut recs = Vec::new();
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&120i16.to_le_bytes());
        ext.extend_from_slice(&400i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        let mut font = vec![0u8; 28];
        font[0..2].copy_from_slice(&(-20i16).to_le_bytes());
        font[18..24].copy_from_slice(b"Symbol");
        push_rec(&mut recs, 0x02FB, &font);
        push_rec(&mut recs, 0x012D, &0u16.to_le_bytes());
        // Adobe Symbol: 0xE6='⎛', 0xE8='⎝', 0xF6='⎞', 0xF8='⎠'
        let mut t = Vec::new();
        t.extend_from_slice(&4u16.to_le_bytes());
        t.extend_from_slice(&[0xE6, 0xE8, 0xF6, 0xF8]);
        t.extend_from_slice(&30i16.to_le_bytes());
        t.extend_from_slice(&10i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t);

        let svg = String::from_utf8(
            wmf_to_svg(&build_standard_wmf(&recs)).expect("Symbol bracket WMF must convert"),
        )
        .unwrap();
        assert!(
            svg.contains('⎛') && svg.contains('⎝') && svg.contains('⎞') && svg.contains('⎠'),
            "Adobe Symbol extensible brackets must map to Unicode U+239B..U+239E: {svg}"
        );
    }

    #[test]
    fn wmf_font_lfwidth_applies_horizontal_scale_for_tall_delimiters() {
        let mut recs = Vec::new();
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&900i16.to_le_bytes());
        ext.extend_from_slice(&600i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        let mut font = vec![0u8; 28];
        font[0..2].copy_from_slice(&(-800i16).to_le_bytes());
        font[2..4].copy_from_slice(&200i16.to_le_bytes());
        font[13] = 2;
        font[18..24].copy_from_slice(b"Symbol");
        push_rec(&mut recs, 0x02FB, &font);
        push_rec(&mut recs, 0x012D, &0u16.to_le_bytes());
        let mut t = Vec::new();
        t.extend_from_slice(&1u16.to_le_bytes());
        t.extend_from_slice(&[b'(', 0]);
        t.extend_from_slice(&700i16.to_le_bytes());
        t.extend_from_slice(&100i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t);

        let svg = String::from_utf8(
            wmf_to_svg(&build_standard_wmf(&recs)).expect("tall delimiter WMF must convert"),
        )
        .unwrap();
        assert!(
            svg.contains("scale(0.556 1)"),
            "narrow lfWidth on tall delimiter must emit horizontal scale transform: {svg}"
        );
    }

    #[test]
    fn wmf_explicit_text_advances_preserve_logfont_width_and_glyph_origins() {
        let mut records = Vec::new();
        push_rec(&mut records, 0x020B, &[0; 4]);
        push_rec(&mut records, 0x020C, &[0x84, 0x03, 0x58, 0x02]);
        push_rec(&mut records, 0x012E, &0x0019u16.to_le_bytes());
        let mut font = vec![0u8; 28];
        font[..2].copy_from_slice(&(-800i16).to_le_bytes());
        font[2..4].copy_from_slice(&200i16.to_le_bytes());
        font[18..24].copy_from_slice(b"Symbol");
        push_rec(&mut records, 0x02FB, &font);
        push_rec(&mut records, 0x012D, &[0; 2]);

        let position: Vec<_> = [700i16, 100].into_iter().flat_map(i16::to_le_bytes).collect();
        push_rec(&mut records, 0x0214, &position);
        // Initial (x, y) comes from MoveTo. Both Dx values are already in
        // logical units, including the last advance used by TA_UPDATECP.
        let mut text = vec![0, 0, 0, 0, 2, 0, 0, 0, b'(', b')'];
        text.extend([120i16, 140].into_iter().flat_map(i16::to_le_bytes));
        push_rec(&mut records, 0x0A32, &text);
        // The odd-length string is followed by a padding byte and one advance.
        let mut single = vec![0, 0, 0, 0, 1, 0, 0, 0, b'(', 0];
        single.extend(100i16.to_le_bytes());
        push_rec(&mut records, 0x0A32, &single);

        let svg = String::from_utf8(wmf_to_svg(&build_standard_wmf(&records)).unwrap()).unwrap();
        let tree = roxmltree::Document::parse(&svg).unwrap();
        let glyphs: Vec<_> = tree.descendants().filter(|n| n.has_tag_name("text")).collect();
        assert_eq!(glyphs.len(), 3);
        for (glyph, x) in glyphs.iter().zip(["100", "220", "360"]) {
            assert_eq!(glyph.attribute("x"), Some(x));
            assert_eq!(glyph.attribute("y"), Some("700.0"));
            let transform = format!("translate({x} 0) scale(0.556 1) translate(-{x} 0)");
            assert_eq!(glyph.attribute("transform"), Some(transform.as_str()));
        }
    }

    #[test]
    fn emf_physical_frame_and_baseline_reference_are_independent_of_ink_bounds() {
        fn write_u32(buf: &mut [u8], pos: usize, value: u32) {
            buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut header = vec![0; 88];
        for (offset, value) in [(0, 1), (4, 88), (8, 3), (12, 4), (16, 93), (20, 48),
            (32, 2000), (36, 1000), (40, 0x464d4520), (72, 1000), (76, 1000),
            (80, 200), (84, 200)] {
            write_u32(&mut header, offset, value);
        }
        let mut align = vec![0; 12];
        write_u32(&mut align, 0, 22);
        write_u32(&mut align, 4, 12);
        write_u32(&mut align, 8, 24);
        let mut text = vec![0; 80];
        for (offset, value) in [(0, 84), (4, 80), (36, 23), (40, 31), (44, 1), (48, 76)] {
            write_u32(&mut text, offset, value);
        }
        text[76] = b'A';
        let svg = String::from_utf8(emf_to_svg(&[header, align, text].concat()).unwrap()).unwrap();
        assert!(svg.contains("viewBox=\"0 0 100 50\""), "{svg}");
        assert!(svg.contains("<text x=\"23.0\" y=\"31.0\""), "{svg}");
    }

    #[test]
    fn emf_anisotropic_mapping_composes_with_the_world_transform_and_restores() {
        fn record(kind: i32, values: &[i32]) -> Vec<u8> {
            let size = 8 + 4 * values.len() as i32;
            [kind, size].iter().chain(values).flat_map(|value| value.to_le_bytes()).collect()
        }
        let mut header = vec![0; 88];
        for (offset, value) in [(0, 1u32), (4, 88), (16, 100), (20, 100), (40, 0x464d4520)] {
            header[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let one = 1.0f32.to_bits() as i32;
        let mut text = record(84, &[0; 18]);
        for (offset, value) in [(36, 10u32), (40, 20), (44, 1), (48, 76)] {
            text[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        text[76] = b'A';
        let data = [
            header,
            record(17, &[8]),
            record(9, &[100, 200]), record(11, &[200, 600]),
            record(10, &[3, 4]), record(12, &[5, 6]),
            record(35, &[one, 0, 0, one, 2.0f32.to_bits() as i32, 1.0f32.to_bits() as i32]),
            record(33, &[]), record(11, &[100, 200]),
            record(27, &[4, 7]), record(54, &[8, 10]),
            record(34, &[-1]),
            record(27, &[8, 10]), record(54, &[12, 14]),
            record(22, &[24]), text, record(14, &[]),
        ].concat();
        let svg = String::from_utf8(emf_to_svg(&data).unwrap()).unwrap();
        assert!(svg.contains("matrix(1 0 0 1 4 3)"), "{svg}");
        assert!(svg.contains("matrix(2 0 0 3 3 -3)"), "{svg}");
        assert!(svg.contains("<text x=\"23.0\" y=\"57.0\""), "{svg}");
    }

    fn dib_record(
        width: i32, height: i32, bpp: u16, table: &[u8], pixels: &[u8],
    ) -> Vec<u8> {
        let header_len = 40 + table.len();
        let pixel_off = 80 + header_len + 16;
        let mut record = vec![0; pixel_off + pixels.len()];
        let record_len = record.len() as u32;
        for (off, value) in [
            (0, 81), (4, record_len), (24, 7), (28, 9),
            (40, width as u32), (44, height.unsigned_abs()),
            (48, 80), (52, header_len as u32), (56, pixel_off as u32), (60, pixels.len() as u32),
            (68, SRCCOPY), (72, 12), (76, 3),
            (80, 40), (84, width as u32), (88, height as u32), (92, (u32::from(bpp) << 16) | 1),
        ] {
            record[off..off + 4].copy_from_slice(&value.to_le_bytes());
        }
        record[120..120 + table.len()].copy_from_slice(table);
        record[pixel_off..].copy_from_slice(pixels);
        record
    }

    #[test]
    fn packed_wmf_stretch_dib_clips_source_without_stretching_the_remainder() {
        let mut record = SRCCOPY.to_le_bytes().to_vec();
        for value in [0i16, 1, 3, 0, -1, 6, 12, 9, 7] {
            record.extend(value.to_le_bytes());
        }
        let emf = dib_record(2, 1, 24, &[], &[0, 0, 255, 0, 255, 0, 0, 0]);
        record.extend_from_slice(&emf[80..120]);
        record.extend_from_slice(&emf[136..]);

        let image = read_packed_wmf_dib(0x0F43, &record).unwrap();
        assert_eq!(image.rect, [11., 9., 8., 6.]);
        assert_eq!(image.bitmap.into_rgb8().as_raw(), &[255, 0, 0, 0, 255, 0]);
        assert!(read_packed_wmf_dib(0x0F43, &record[..22]).is_none());
    }

    #[test]
    fn stretch_dib_reads_separate_bitmap_header_and_pixel_offsets() {
        let mut record = dib_record(2, 1, 24, &[], &[0, 0, 255, 0, 255, 0, 0, 0]);
        let image = read_stretch_dib(&record, &DEFAULT_EMF_PALETTE).unwrap();
        let svg = image.svg().unwrap();
        assert!(svg.contains(r#"x="7" y="9" width="12" height="3""#));
        assert!(svg.contains("image/png;base64,iVBOR"));
        assert_eq!(image.bitmap.into_rgb8().as_raw(), &[255, 0, 0, 0, 255, 0]);

        record[56..60].copy_from_slice(&108u32.to_le_bytes());
        assert!(read_stretch_dib(&record, &DEFAULT_EMF_PALETTE).is_none());
        assert!(read_stretch_dib(&record[..12], &DEFAULT_EMF_PALETTE).is_none());
    }

    #[test]
    fn stretch_dib_clips_source_in_its_native_orientation_and_mirrors_destination() {
        let bottom_row = [0, 0, 30, 0, 0, 40, 0, 0];
        let top_row = [0, 0, 10, 0, 0, 20, 0, 0];
        for (height, rows, expected) in [
            (2, [bottom_row, top_row].concat(), &[40, 0, 0, 30, 0, 0]),
            (-2, [top_row, bottom_row].concat(), &[20, 0, 0, 10, 0, 0]),
        ] {
            let mut record = dib_record(2, height, 24, &[], &rows);
            for (offset, field) in [(32, -1i32), (40, 3), (44, 1), (72, -12)] {
                record[offset..offset + 4].copy_from_slice(&field.to_le_bytes());
            }
            let image = read_stretch_dib(&record, &DEFAULT_EMF_PALETTE).unwrap();
            assert_eq!(image.rect, [-4.0, 9.0, 8.0, 3.0]);
            assert_eq!(image.bitmap.into_rgb8().as_raw(), expected);
        }
    }

    #[test]
    fn stretch_dib_indexes_the_logical_palette() {
        let mut record = dib_record(2, 1, 1, &[1, 0, 0, 0], &[0b0100_0000, 0, 0, 0]);
        record[64..68].copy_from_slice(&1u32.to_le_bytes());
        let palette = [[31, 41, 51], [61, 71, 81]];
        let image = read_stretch_dib(&record, &palette).unwrap();
        assert_eq!(image.bitmap.into_rgb8().as_raw(), &[61, 71, 81, 31, 41, 51]);
        assert!(read_stretch_dib(&record, &palette[..1]).is_none());

        record[64..68].copy_from_slice(&2u32.to_le_bytes());
        let image = read_stretch_dib(&record, &palette).unwrap();
        assert_eq!(image.bitmap.into_rgb8().as_raw(), &[31, 41, 51, 61, 71, 81]);
    }

    #[test]
    fn stretch_dib_combines_matching_mask_and_color_records() {
        let mask = dib_record(2, 1, 24, &[], &[0, 0, 0, 255, 255, 255, 0, 0]);
        let mut color = dib_record(2, 1, 24, &[], &[255, 255, 255, 12, 34, 56, 0, 0]);
        color[68..72].copy_from_slice(&SRCAND.to_le_bytes());
        let image = masked_stretch_dib(&mask, &color, &DEFAULT_EMF_PALETTE).unwrap();
        assert_eq!(image.bitmap.into_rgba8().as_raw(), &[0, 0, 0, 0, 56, 34, 12, 255]);

        color[24] += 1;
        assert!(masked_stretch_dib(&mask, &color, &DEFAULT_EMF_PALETTE).is_none());
    }

    #[test]
    fn emf_to_svg_handles_minimal_emf_and_rejects_garbage() {
        assert!(emf_to_svg(&[]).is_none());
        assert!(emf_to_svg(b"not an emf buffer at all").is_none());

        // Минимальный валидный EMF (EMR_HEADER + EMR_EOF)
        let mut emf = vec![0u8; 108];
        emf[0..4].copy_from_slice(&1u32.to_le_bytes()); // EMR_HEADER
        emf[4..8].copy_from_slice(&88u32.to_le_bytes()); // header size
        emf[8..12].copy_from_slice(&0i32.to_le_bytes()); // bounds left
        emf[12..16].copy_from_slice(&0i32.to_le_bytes()); // bounds top
        emf[16..20].copy_from_slice(&200i32.to_le_bytes()); // bounds right
        emf[20..24].copy_from_slice(&100i32.to_le_bytes()); // bounds bottom
        emf[24..28].copy_from_slice(&0i32.to_le_bytes()); // frame left
        emf[28..32].copy_from_slice(&0i32.to_le_bytes()); // frame top
        emf[32..36].copy_from_slice(&5000i32.to_le_bytes()); // frame right (0.01mm)
        emf[36..40].copy_from_slice(&2500i32.to_le_bytes()); // frame bottom
        emf[40..44].copy_from_slice(&0x464D4520u32.to_le_bytes()); // " EMF" signature
        emf[48..52].copy_from_slice(&108u32.to_le_bytes()); // nBytes
        emf[52..56].copy_from_slice(&2u32.to_le_bytes()); // nRecords
        // EMR_EOF at offset 88 (size 20)
        emf[88..92].copy_from_slice(&14u32.to_le_bytes()); // EMR_EOF
        emf[92..96].copy_from_slice(&20u32.to_le_bytes());
        emf[104..108].copy_from_slice(&20u32.to_le_bytes());
        // Без текста/примитивов на чистом pure-Rust или с GDI+ на Windows: не должно паниковать
        let _ = emf_to_svg(&emf);
    }

    #[test]
    fn emf_renders_paths_beziers_pens_brushes_bitblt_and_rotated_font() {
        fn rec(rt: u32, payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + payload.len());
            out.extend_from_slice(&rt.to_le_bytes());
            out.extend_from_slice(&((8 + payload.len()) as u32).to_le_bytes());
            out.extend_from_slice(payload);
            out
        }
        let mut header = vec![0u8; 88];
        for (off, val) in [(0, 1u32), (4, 88), (16, 400), (20, 300), (40, 0x464d_4520)] {
            header[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        // EMR_CREATEBRUSHINDIRECT ih=1 solid #eaf2f3
        let mut brush = Vec::new();
        brush.extend_from_slice(&1u32.to_le_bytes());
        brush.extend_from_slice(&0u32.to_le_bytes());
        brush.extend_from_slice(&[0xEA, 0xF2, 0xF3, 0]);
        brush.extend_from_slice(&0u32.to_le_bytes());
        // EMR_CREATEPEN ih=2 solid w=3 #1a476f
        let mut pen = Vec::new();
        pen.extend_from_slice(&2u32.to_le_bytes());
        pen.extend_from_slice(&0u32.to_le_bytes());
        pen.extend_from_slice(&3i32.to_le_bytes());
        pen.extend_from_slice(&0i32.to_le_bytes());
        pen.extend_from_slice(&[0x1A, 0x47, 0x6F, 0]);
        // EMR_EXTCREATEFONTINDIRECTW ih=3 h=-24 esc=900 weight=700 face="Arial"
        let mut font = vec![0u8; 96];
        font[0..4].copy_from_slice(&3u32.to_le_bytes());
        font[4..8].copy_from_slice(&(-24i32).to_le_bytes());
        font[12..16].copy_from_slice(&900i32.to_le_bytes());
        font[20..24].copy_from_slice(&700i32.to_le_bytes());
        for (i, u) in "Arial".encode_utf16().enumerate() {
            font[32 + i * 2..34 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        // EMR_BITBLT PATCOPY (10, 20, 100, 50)
        let mut blt = vec![0u8; 92];
        blt[16..20].copy_from_slice(&10i32.to_le_bytes());
        blt[20..24].copy_from_slice(&20i32.to_le_bytes());
        blt[24..28].copy_from_slice(&100i32.to_le_bytes());
        blt[28..32].copy_from_slice(&50i32.to_le_bytes());
        blt[32..36].copy_from_slice(&0x00F0_0021u32.to_le_bytes());
        // EMR_POLYBEZIERTO16 3 pts inside BEGINPATH..ENDPATH..FILLPATH
        let mut bez = vec![0u8; 20 + 12];
        bez[16..20].copy_from_slice(&3u32.to_le_bytes());
        for (i, (x, y)) in [(40i16, 10i16), (80, 10), (100, 60)].into_iter().enumerate() {
            bez[20 + i * 4..22 + i * 4].copy_from_slice(&x.to_le_bytes());
            bez[22 + i * 4..24 + i * 4].copy_from_slice(&y.to_le_bytes());
        }
        // EMR_EXTTEXTOUTW "Y" at (50, 150)
        let mut txt = vec![0u8; 72];
        txt[28..32].copy_from_slice(&50i32.to_le_bytes());
        txt[32..36].copy_from_slice(&150i32.to_le_bytes());
        txt[36..40].copy_from_slice(&1u32.to_le_bytes());
        txt[40..44].copy_from_slice(&76u32.to_le_bytes());
        txt[68] = b'Y';

        let emf = [
            header,
            rec(39, &brush),
            rec(38, &pen),
            rec(82, &font),
            rec(37, &1u32.to_le_bytes()),
            rec(37, &2u32.to_le_bytes()),
            rec(37, &3u32.to_le_bytes()),
            rec(24, &[0x11, 0x22, 0x33, 0]),
            rec(22, &0x06u32.to_le_bytes()), // TA_CENTER
            rec(76, &blt),
            rec(59, &[]),
            rec(27, &[10i32, 60].into_iter().flat_map(i32::to_le_bytes).collect::<Vec<_>>()),
            rec(88, &bez),
            rec(61, &[]),
            rec(60, &[]),
            rec(63, &[]),
            rec(84, &txt),
            rec(14, &[0u8; 12]),
        ]
        .concat();

        let svg_bytes = emf_to_svg_inner(&emf, false).expect("pure-Rust EMF must render to SVG");
        let svg = String::from_utf8(svg_bytes.clone()).unwrap();
        assert!(svg.contains("fill=\"#eaf2f3\""), "{svg}");
        assert!(svg.contains("stroke=\"#1a476f\""), "{svg}");
        assert!(svg.contains("C40.00 10.00 80.00 10.00 100.00 60.00 Z"), "{svg}");
        assert!(svg.contains("font-family=\"Arial, Liberation Sans,"), "{svg}");
        assert!(svg.contains("rotate(-90.00 50.0 150.0)"), "{svg}");
        assert!(svg.contains("text-anchor=\"middle\""), "{svg}");
        assert!(svg.contains("fill=\"#112233\""), "{svg}");
    }

    #[test]
    fn emf_alphablend_32bpp_bitfields_and_gradient_triangles_and_dx_render() {
        let rec = |rt: u32, body: &[u8]| -> Vec<u8> {
            let mut v = Vec::with_capacity(8 + body.len());
            v.extend_from_slice(&rt.to_le_bytes());
            v.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
            v.extend_from_slice(body);
            v
        };
        let mut header = vec![0u8; 88];
        for (off, val) in [(0, 1u32), (4, 88), (16, 400), (20, 300), (40, 0x464d_4520)] {
            header[off..off + 4].copy_from_slice(&val.to_le_bytes());
        }
        // EMR_ALPHABLEND (114): 2x1 32bpp BI_BITFIELDS premultiplied BGRA
        let mut alpha = vec![0u8; 100 + 52 + 8]; // total record size = 8 + 160 = 168
        alpha[16..20].copy_from_slice(&10i32.to_le_bytes()); // xDest
        alpha[20..24].copy_from_slice(&20i32.to_le_bytes()); // yDest
        alpha[24..28].copy_from_slice(&40i32.to_le_bytes()); // cxDest
        alpha[28..32].copy_from_slice(&20i32.to_le_bytes()); // cyDest
        alpha[32..36].copy_from_slice(&0x01FF_0000u32.to_le_bytes()); // AC_SRC_ALPHA | 255
        alpha[76..80].copy_from_slice(&108u32.to_le_bytes()); // offBmiSrc
        alpha[80..84].copy_from_slice(&52u32.to_le_bytes()); // cbBmiSrc
        alpha[84..88].copy_from_slice(&160u32.to_le_bytes()); // offBitsSrc
        alpha[88..92].copy_from_slice(&8u32.to_le_bytes()); // cbBitsSrc
        alpha[92..96].copy_from_slice(&2i32.to_le_bytes()); // cxSrc
        alpha[96..100].copy_from_slice(&1i32.to_le_bytes()); // cySrc
        // BITMAPINFOHEADER (40) + 3 masks (12) at body offset 100 (rec offset 108)
        alpha[100..104].copy_from_slice(&40u32.to_le_bytes());
        alpha[104..108].copy_from_slice(&2i32.to_le_bytes());
        alpha[108..112].copy_from_slice(&1i32.to_le_bytes());
        alpha[112..114].copy_from_slice(&1u16.to_le_bytes());
        alpha[114..116].copy_from_slice(&32u16.to_le_bytes());
        alpha[116..120].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        alpha[140..144].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        alpha[144..148].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        alpha[148..152].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        // Pixels at body offset 152 (rec offset 160): premultiplied red 50% alpha, solid blue
        alpha[152..156].copy_from_slice(&[0u8, 0, 128, 128]);
        alpha[156..160].copy_from_slice(&[255u8, 0, 0, 255]);

        // EMR_GRADIENTFILL (118) ulMode=2 (4 vertices -> 2 triangles flat strip)
        let mut grad = vec![0u8; 28 + 4 * 16 + 2 * 12];
        grad[16..20].copy_from_slice(&4u32.to_le_bytes());
        grad[20..24].copy_from_slice(&2u32.to_le_bytes());
        grad[24..28].copy_from_slice(&2u32.to_le_bytes()); // GRADIENT_FILL_TRIANGLE
        let verts = [(0i32, 0i32), (100, 0), (100, 2), (0, 2)];
        for (i, (vx_i, vy_i)) in verts.into_iter().enumerate() {
            let o = 28 + i * 16;
            grad[o..o + 4].copy_from_slice(&vx_i.to_le_bytes());
            grad[o + 4..o + 8].copy_from_slice(&vy_i.to_le_bytes());
            grad[o + 8..o + 10].copy_from_slice(&(0xB100u16).to_le_bytes());
            grad[o + 10..o + 12].copy_from_slice(&(0xCB00u16).to_le_bytes());
            grad[o + 12..o + 14].copy_from_slice(&(0xE900u16).to_le_bytes());
        }
        let tris = [(0u32, 1u32, 2u32), (0, 2, 3)];
        for (i, (a, b, c)) in tris.into_iter().enumerate() {
            let o = 28 + 4 * 16 + i * 12;
            grad[o..o + 4].copy_from_slice(&a.to_le_bytes());
            grad[o + 4..o + 8].copy_from_slice(&b.to_le_bytes());
            grad[o + 8..o + 12].copy_from_slice(&c.to_le_bytes());
        }

        // EMR_EXTTEXTOUTW (84) "ABC" with Dx = [10, 12, 11]
        let mut txt = vec![0u8; 68 + 8 + 12];
        txt[28..32].copy_from_slice(&5i32.to_le_bytes());
        txt[32..36].copy_from_slice(&50i32.to_le_bytes());
        txt[36..40].copy_from_slice(&3u32.to_le_bytes());
        txt[40..44].copy_from_slice(&76u32.to_le_bytes()); // offString = 76 (body 68)
        txt[64..68].copy_from_slice(&84u32.to_le_bytes()); // offDx = 84 (body 76)
        for (i, u) in "ABC".encode_utf16().enumerate() {
            txt[68 + i * 2..70 + i * 2].copy_from_slice(&u.to_le_bytes());
        }
        for (i, d) in [10i32, 12, 11].into_iter().enumerate() {
            txt[76 + i * 4..80 + i * 4].copy_from_slice(&d.to_le_bytes());
        }

        let emf = [
            header,
            rec(114, &alpha),
            rec(118, &grad),
            rec(84, &txt),
            rec(14, &[0u8; 12]),
        ]
        .concat();

        let svg_bytes = emf_to_svg_inner(&emf, false).expect("pure-Rust EMF must render");
        let svg = String::from_utf8(svg_bytes.clone()).unwrap();
        assert!(svg.contains("xlink:href=\"data:image/png;base64,"), "expected AlphaBlend PNG: {svg}");
        assert!(svg.contains("fill=\"#b1cbe9\""), "expected gradient strip rect: {svg}");
        assert!(svg.contains("x=\"5.0 15.0 27.0\""), "expected Dx glyph positions: {svg}");
    }

    #[test]
    fn emf_plus_decodes_24bpp_and_compressed_bitmaps() {
        // 24bpp 1x1 BGR=(0x33, 0x22, 0x11) with 4-byte padded stride
        let mut b24 = Vec::new();
        for w in [0xDBC0_1002u32, 1, 1, 1, 4, 0x0002_1808, 0] {
            b24.extend_from_slice(&w.to_le_bytes());
        }
        b24.extend_from_slice(&[0x33, 0x22, 0x11, 0x00]);
        let img24 = emf_plus_bitmap(&b24).expect("24bpp EMF+ bitmap must decode");
        assert_eq!(img24.get_pixel(0, 0).0, [0x11, 0x22, 0x33, 255]);

        // Compressed PNG embedded in EMF+ bitmap (BitmapDataTypeCompressed = 1)
        use image::ImageEncoder;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&[10u8, 20, 30, 255], 1, 1, image::ExtendedColorType::Rgba8)
            .unwrap();
        let mut bcomp = Vec::new();
        for w in [0xDBC0_1002u32, 1, 1, 1, 0, 0, 1] {
            bcomp.extend_from_slice(&w.to_le_bytes());
        }
        bcomp.extend_from_slice(&png);
        let imgc = emf_plus_bitmap(&bcomp).expect("compressed EMF+ bitmap must decode");
        assert_eq!(imgc.get_pixel(0, 0).0, [10, 20, 30, 255]);
    }

    #[test]
    fn decode_raster_via_wic_png_handles_wdp_cmyk_deflate_tiff_and_downscale() {
        use base64::Engine;

        // Invalid or empty payloads must safely return None on every platform.
        assert!(decode_raster_via_wic_png(&[], 2400).is_none());
        assert!(decode_raster_via_wic_png(b"not-an-image", 2400).is_none());

        // Synthetic 4x4 HD Photo / JPEG XR (.wdp, magic 49 49 BC 01) red square.
        let wdp = base64::engine::general_purpose::STANDARD
            .decode(
                "SUm8AQgAAAALAAG8AQAQAAAAkgAAAAK8BAABAAAAAAAAAAS8BAABAAAAAAAAAIC8BAABAAAABAAAAIG8BAABAAAABAAAAIK8CwABAAAAAADAQoO8CwABAAAAAADAQsC8BAABAAAAogAAAMG8BAABAAAAVgAAAMK8BAABAAAA+AAAAMO8BAABAAAAOwAAAAAAAAAkw91vA07+S7GFPXd2jckPV01QSE9UTwARRMBxAAMAA3AAwgNjbCBISMMFRUAAAQAAAAkAJP8ABEKAAAEAAAEBaA0uy5AAAAECAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAEDRyBXTVBIT1RPABFEwAEAAwADAIAgCAAAAQAAAAYAEv8ABEKAAAEAAAEBm8AAAAECAAAAAAAAAAAAAAEDSA==",
            )
            .unwrap();
        assert_eq!(&wdp[..4], &[0x49, 0x49, 0xBC, 0x01]);

        // Synthetic 4x4 CMYK LZW TIFF (PhotometricInterpretation=5, Compression=5).
        let cmyk_lzw_tiff = base64::engine::general_purpose::STANDARD
            .decode(
                "SUkqACIAAACAAB/v8AQKCQaCwOEweFQiHQ2IQyJQuKQiAg8A/gAEAAEAAAAAAAAAAAEEAAEAAAAEAAAAAQEEAAEAAAAEAAAAAgEDAAQAAADcAAAAAwEDAAEAAAAFAAAABgEDAAEAAAAFAAAAEQEEAAEAAAAIAAAAFQEDAAEAAAAEAAAAFgEEAAEAAAAEAAAAFwEEAAEAAAAaAAAAGgEFAAEAAADkAAAAGwEFAAEAAADsAAAAHAEDAAEAAAABAAAAKAEDAAEAAAACAAAAPQEDAAEAAAABAAAAAAAAAAgACAAIAAgAAHcBAOgDAAAAdwEA6AMAAA==",
            )
            .unwrap();

        // Synthetic 16x8 Deflate/Zip RGBA TIFF (Compression=8).
        let zip_tiff = base64::engine::general_purpose::STANDARD
            .decode(
                "SUkqABgAAAB4nGP4zzAKRzAEABDx/wEADwD+AAQAAQAAAAAAAAAAAQQAAQAAABAAAAABAQQAAQAAAAgAAAACAQMABAAAANIAAAADAQMAAQAAAAgAAAAGAQMAAQAAAAIAAAARAQQAAQAAAAgAAAAVAQMAAQAAAAQAAAAWAQQAAQAAAAgAAAAXAQQAAQAAAA8AAAAaAQUAAQAAANoAAAAbAQUAAQAAAOIAAAAcAQMAAQAAAAEAAAAoAQMAAQAAAAIAAABSAQMAAQAAAAIAAAAAAAAACAAIAAgACAAAdwEA6AMAAAB3AQDoAwAA",
            )
            .unwrap();

        #[cfg(windows)]
        {
            if !crate::metrics::is_pure_rust() {
                let wdp_png =
                    decode_raster_via_wic_png(&wdp, 2400).expect("WIC must decode HD Photo .wdp");
                let wdp_img = image::load_from_memory_with_format(&wdp_png, image::ImageFormat::Png)
                    .expect("decoded .wdp output must be valid PNG")
                    .to_rgba8();
                assert_eq!(wdp_img.dimensions(), (4, 4));
                let px = wdp_img.get_pixel(1, 1).0;
                assert!(px[0] > 200 && px[1] < 40 && px[2] < 40, "expected red pixel, got {px:?}");

                let cmyk_png = decode_raster_via_wic_png(&cmyk_lzw_tiff, 2400)
                    .expect("WIC must decode CMYK LZW .tif");
                let cmyk_img =
                    image::load_from_memory_with_format(&cmyk_png, image::ImageFormat::Png)
                        .expect("decoded CMYK TIFF must be valid PNG")
                        .to_rgba8();
                assert_eq!(cmyk_img.dimensions(), (4, 4));
                let cpx = cmyk_img.get_pixel(1, 1).0;
                assert!(cpx[0] > 180 && cpx[1] < 80 && cpx[2] < 80, "expected red CMYK->RGBA, got {cpx:?}");

                let zip_png = decode_raster_via_wic_png(&zip_tiff, 8)
                    .expect("WIC must decode and downscale Deflate .tif");
                let zip_img =
                    image::load_from_memory_with_format(&zip_png, image::ImageFormat::Png)
                        .expect("decoded Deflate TIFF must be valid PNG")
                        .to_rgba8();
                assert_eq!(zip_img.dimensions(), (8, 4));
                let zpx = zip_img.get_pixel(2, 2).0;
                assert!(zpx[1] > 200 && zpx[0] < 40 && zpx[2] < 40, "expected green pixel, got {zpx:?}");
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (&wdp, &cmyk_lzw_tiff, &zip_tiff);
            assert!(decode_raster_via_wic_png(&wdp, 2400).is_none());
        }
    }

    #[test]
    fn decode_palette_tiff_handles_uncompressed_packbits_and_downscale() {
        // Build a synthetic 8x4 8-bit Palette Color TIFF (Photometric=3, Compression=1, LE).
        let build_palette_tiff = |w: u32, h: u32, bps: u16, comp: u16, strip: &[u8]| -> Vec<u8> {
            let pal_len = 1usize << bps;
            let mut buf = Vec::new();
            buf.extend_from_slice(b"II");
            buf.extend_from_slice(&42u16.to_le_bytes());
            buf.extend_from_slice(&8u32.to_le_bytes()); // IFD at offset 8
            let n_entries = 10u16;
            buf.extend_from_slice(&n_entries.to_le_bytes());
            let cmap_off = 8 + 2 + usize::from(n_entries) * 12 + 4;
            let strip_off = cmap_off + pal_len * 3 * 2;
            let push_tag = |b: &mut Vec<u8>, tag: u16, typ: u16, cnt: u32, val: u32| {
                b.extend_from_slice(&tag.to_le_bytes());
                b.extend_from_slice(&typ.to_le_bytes());
                b.extend_from_slice(&cnt.to_le_bytes());
                if typ == 3 && cnt == 1 {
                    b.extend_from_slice(&(val as u16).to_le_bytes());
                    b.extend_from_slice(&0u16.to_le_bytes());
                } else {
                    b.extend_from_slice(&val.to_le_bytes());
                }
            };
            push_tag(&mut buf, 256, 4, 1, w);
            push_tag(&mut buf, 257, 4, 1, h);
            push_tag(&mut buf, 258, 3, 1, u32::from(bps));
            push_tag(&mut buf, 259, 3, 1, u32::from(comp));
            push_tag(&mut buf, 262, 3, 1, 3); // Palette
            push_tag(&mut buf, 273, 4, 1, strip_off as u32);
            push_tag(&mut buf, 277, 3, 1, 1);
            push_tag(&mut buf, 278, 4, 1, h);
            push_tag(&mut buf, 279, 4, 1, strip.len() as u32);
            push_tag(&mut buf, 320, 3, (pal_len * 3) as u32, cmap_off as u32);
            buf.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
            // ColorMap: index 0 = red (255, 0, 0), index 1 = green (0, 255, 0), rest = black
            let mut r_plane = vec![0u16; pal_len];
            let mut g_plane = vec![0u16; pal_len];
            let b_plane = vec![0u16; pal_len];
            r_plane[0] = 65535;
            g_plane[1] = 65535;
            for v in r_plane.into_iter().chain(g_plane).chain(b_plane) {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(strip);
            buf
        };

        // 8x4 8-bit uncompressed: left half index 0 (red), right half index 1 (green)
        let mut raw8 = Vec::with_capacity(32);
        for _ in 0..4 {
            raw8.extend_from_slice(&[0, 0, 0, 0, 1, 1, 1, 1]);
        }
        let tif8 = build_palette_tiff(8, 4, 8, 1, &raw8);
        let png8 = decode_palette_tiff_png(&tif8, 4).expect("8-bit palette TIFF must decode");
        let img8 = image::load_from_memory_with_format(&png8, image::ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        assert_eq!(img8.dimensions(), (4, 2));
        assert!(img8.get_pixel(0, 0).0[0] > 200);
        assert!(img8.get_pixel(3, 0).0[1] > 200);

        // 4x2 4-bit PackBits: each row is 2 bytes [0x01, 0x01] -> [red, green, red, green]
        let packbits = [0xFDu8, 0x01]; // repeat 0x01 four times (2 rows x 2 bytes)
        let tif4 = build_palette_tiff(4, 2, 4, 32773, &packbits);
        let png4 = decode_palette_tiff_png(&tif4, 0).expect("4-bit PackBits palette TIFF must decode");
        let img4 = image::load_from_memory_with_format(&png4, image::ImageFormat::Png)
            .unwrap()
            .to_rgb8();
        assert_eq!(img4.dimensions(), (4, 2));
        assert_eq!(img4.get_pixel(0, 0).0, [255, 0, 0]);
        assert_eq!(img4.get_pixel(1, 0).0, [0, 255, 0]);
    }

    #[test]
    fn wmf_to_svg_handles_setrelabs_mt_extra_euclid_math_one_and_cp1252() {
        let mut recs = Vec::new();
        push_rec(&mut recs, 0x020B, &[0, 0, 0, 0]);
        let mut ext = Vec::new();
        ext.extend_from_slice(&200i16.to_le_bytes());
        ext.extend_from_slice(&600i16.to_le_bytes());
        push_rec(&mut recs, 0x020C, &ext);
        // META_SETRELABS (0x0105) reserved no-op record must not trigger fallback.
        push_rec(&mut recs, 0x0105, &0u16.to_le_bytes());

        // Font 0: MT Extra -> 0x25 maps to U+02DC small tilde
        let mut f_mt = vec![0u8; 28];
        f_mt[0..2].copy_from_slice(&(-24i16).to_le_bytes());
        f_mt[13] = 1;
        f_mt[18..26].copy_from_slice(b"MT Extra");
        push_rec(&mut recs, 0x02FB, &f_mt);
        push_rec(&mut recs, 0x012D, &0u16.to_le_bytes());
        let mut t_mt = Vec::new();
        t_mt.extend_from_slice(&1u16.to_le_bytes());
        t_mt.extend_from_slice(&[0x25, 0x00]); // padded to word boundary
        t_mt.extend_from_slice(&40i16.to_le_bytes());
        t_mt.extend_from_slice(&10i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t_mt);

        // Font 1: Euclid Math One -> 'T' (0x54) maps to U+1D4AF (𝒯)
        let mut f_eu = vec![0u8; 34];
        f_eu[0..2].copy_from_slice(&(-24i16).to_le_bytes());
        f_eu[13] = 1;
        f_eu[18..33].copy_from_slice(b"Euclid Math One");
        push_rec(&mut recs, 0x02FB, &f_eu);
        push_rec(&mut recs, 0x012D, &1u16.to_le_bytes());
        let mut t_eu = Vec::new();
        t_eu.extend_from_slice(&1u16.to_le_bytes());
        t_eu.extend_from_slice(&[b'T', 0x00]);
        t_eu.extend_from_slice(&40i16.to_le_bytes());
        t_eu.extend_from_slice(&40i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t_eu);

        // Font 2: Times New Roman charset=0 -> 0x88 maps to CP1252 circumflex (ˆ), not €
        let mut f_tnr = vec![0u8; 34];
        f_tnr[0..2].copy_from_slice(&(-24i16).to_le_bytes());
        f_tnr[13] = 0; // ANSI_CHARSET
        f_tnr[18..33].copy_from_slice(b"Times New Roman");
        push_rec(&mut recs, 0x02FB, &f_tnr);
        push_rec(&mut recs, 0x012D, &2u16.to_le_bytes());
        let mut t_hat = Vec::new();
        t_hat.extend_from_slice(&1u16.to_le_bytes());
        t_hat.extend_from_slice(&[0x88, 0x00]);
        t_hat.extend_from_slice(&40i16.to_le_bytes());
        t_hat.extend_from_slice(&80i16.to_le_bytes());
        push_rec(&mut recs, 0x0521, &t_hat);

        let svg = String::from_utf8(wmf_to_svg(&build_standard_wmf(&recs)).expect("WMF must convert")).unwrap();
        assert!(svg.contains(">\u{02DC}</text>"), "expected MT Extra tilde: {svg}");
        assert!(svg.contains(">\u{1D4AF}</text>"), "expected Euclid script T: {svg}");
        assert!(svg.contains(">\u{02C6}</text>"), "expected CP1252 circumflex: {svg}");
        assert!(!svg.contains('\u{20AC}'), "must not decode 0x88 as Euro: {svg}");
    }

    #[test]
    fn emf_stretchblt_renders_32bpp_bitfields_dib() {
        let rec = |rt: u32, body: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&rt.to_le_bytes());
            out.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
            out.extend_from_slice(body);
            out
        };
        let mut header = vec![0u8; 88];
        header[0..4].copy_from_slice(&1u32.to_le_bytes());
        header[4..8].copy_from_slice(&88u32.to_le_bytes());
        header[16..20].copy_from_slice(&100i32.to_le_bytes());
        header[20..24].copy_from_slice(&100i32.to_le_bytes());
        header[32..36].copy_from_slice(&1000i32.to_le_bytes());
        header[36..40].copy_from_slice(&1000i32.to_le_bytes());
        header[40..44].copy_from_slice(&0x464D_4520u32.to_le_bytes());

        // EMR_STRETCHBLT (77): 1x1 32bpp BI_BITFIELDS opaque green (0x0000FF00, alpha=0)
        let mut sblt = vec![0u8; 100 + 52 + 4];
        sblt[16..20].copy_from_slice(&10i32.to_le_bytes()); // xDest
        sblt[20..24].copy_from_slice(&20i32.to_le_bytes()); // yDest
        sblt[24..28].copy_from_slice(&80i32.to_le_bytes()); // cxDest
        sblt[28..32].copy_from_slice(&60i32.to_le_bytes()); // cyDest
        sblt[32..36].copy_from_slice(&0x00CC_0020u32.to_le_bytes()); // SRCCOPY
        sblt[76..80].copy_from_slice(&108u32.to_le_bytes()); // offBmiSrc
        sblt[80..84].copy_from_slice(&52u32.to_le_bytes()); // cbBmiSrc
        sblt[84..88].copy_from_slice(&160u32.to_le_bytes()); // offBitsSrc
        sblt[88..92].copy_from_slice(&4u32.to_le_bytes()); // cbBitsSrc
        sblt[92..96].copy_from_slice(&1i32.to_le_bytes()); // cxSrc
        sblt[96..100].copy_from_slice(&1i32.to_le_bytes()); // cySrc
        sblt[100..104].copy_from_slice(&40u32.to_le_bytes()); // biSize
        sblt[104..108].copy_from_slice(&1i32.to_le_bytes()); // biWidth
        sblt[108..112].copy_from_slice(&1i32.to_le_bytes()); // biHeight (bottom-up)
        sblt[112..114].copy_from_slice(&1u16.to_le_bytes()); // biPlanes
        sblt[114..116].copy_from_slice(&32u16.to_le_bytes()); // biBitCount
        sblt[116..120].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        sblt[140..144].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
        sblt[144..148].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
        sblt[148..152].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
        sblt[152..156].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // pure green, alpha byte 0

        let emf = [header, rec(77, &sblt), rec(14, &[0u8; 12])].concat();
        let svg_bytes = emf_to_svg_inner(&emf, false).expect("EMR_STRETCHBLT EMF must render");
        let svg = String::from_utf8(svg_bytes.clone()).unwrap();
        assert!(svg.contains(r#"<image x="10" y="20" width="80" height="60""#), "{svg}");
        assert!(svg.contains("xlink:href=\"data:image/png;base64,iVBOR"), "{svg}");
    }

    #[test]
    fn emf_mm_text_honors_window_and_viewport_origins_and_ta_top_ascent() {
        let vp = EmfViewport {
            anisotropic: false,
            window_origin: [10.0, 20.0],
            viewport_origin: [35.0, 5.0],
            window_extent: [100.0, 100.0],
            viewport_extent: [200.0, 200.0],
        };
        assert_eq!(vp.device_transform(), [1.0, 0.0, 0.0, 1.0, 25.0, -15.0]);

        let rec = |rt: u32, body: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&rt.to_le_bytes());
            out.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
            out.extend_from_slice(body);
            out
        };
        let mut header = vec![0u8; 88];
        header[0..4].copy_from_slice(&1u32.to_le_bytes());
        header[4..8].copy_from_slice(&88u32.to_le_bytes());
        header[16..20].copy_from_slice(&200i32.to_le_bytes());
        header[20..24].copy_from_slice(&100i32.to_le_bytes());
        header[32..36].copy_from_slice(&2000i32.to_le_bytes());
        header[36..40].copy_from_slice(&1000i32.to_le_bytes());
        header[40..44].copy_from_slice(&0x464D_4520u32.to_le_bytes());
        // EMR_SETWINDOWORGEX (10): (-5, -10) -> translates (+5, +10) in MM_TEXT
        let mut worg = Vec::new();
        worg.extend_from_slice(&(-5i32).to_le_bytes());
        worg.extend_from_slice(&(-10i32).to_le_bytes());
        // EMR_EXTTEXTOUTW (84): "Hi" at logical (10, 20) with default h=-16 (TA_TOP -> +14.24)
        let mut txt = vec![0u8; 68 + 4];
        txt[28..32].copy_from_slice(&10i32.to_le_bytes()); // ptx
        txt[32..36].copy_from_slice(&20i32.to_le_bytes()); // pty
        txt[36..40].copy_from_slice(&2u32.to_le_bytes());  // nch
        txt[40..44].copy_from_slice(&76u32.to_le_bytes()); // off_str
        txt[68..70].copy_from_slice(&(b'H' as u16).to_le_bytes());
        txt[70..72].copy_from_slice(&(b'i' as u16).to_le_bytes());

        let emf = [header, rec(10, &worg), rec(84, &txt), rec(14, &[0u8; 12])].concat();
        let svg = String::from_utf8(emf_to_svg_inner(&emf, false).expect("EMF must render")).unwrap();
        // tx = 10 - (-5) = 15.0; ty = 20 - (-10) = 30.0; sy = 30.0 + 16.0 * 0.89 = 44.24 -> 44.2
        assert!(svg.contains("x=\"15.0\" y=\"44.2\""), "expected MM_TEXT origin + 0.89em TA_TOP: {svg}");
    }

    #[test]
    fn emf_parametric_arc_direction_path_curves_polydraw_and_cp1252_text() {
        let rec = |rt: u32, body: &[u8]| -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&rt.to_le_bytes());
            out.extend_from_slice(&((8 + body.len()) as u32).to_le_bytes());
            out.extend_from_slice(body);
            out
        };
        let mut header = vec![0u8; 88];
        header[0..4].copy_from_slice(&1u32.to_le_bytes());
        header[4..8].copy_from_slice(&88u32.to_le_bytes());
        header[16..20].copy_from_slice(&300i32.to_le_bytes());
        header[20..24].copy_from_slice(&200i32.to_le_bytes());
        header[32..36].copy_from_slice(&3000i32.to_le_bytes());
        header[36..40].copy_from_slice(&2000i32.to_le_bytes());
        header[40..44].copy_from_slice(&0x464D_4520u32.to_le_bytes());

        // EMR_SAVEDC (33), EMR_SETARCDIRECTION (57) = AD_CLOCKWISE (2),
        // EMR_ARC (45) on a 200x100 non-circular ellipse (0,0)-(200,100), start=(200,50) end=(100,100)
        let mut arc_body = Vec::new();
        for v in [0i32, 0, 200, 100, 200, 50, 100, 100] {
            arc_body.extend_from_slice(&v.to_le_bytes());
        }
        // EMR_BEGINPATH (59), EMR_ELLIPSE (42) (10,10)-(110,90), EMR_ENDPATH (60), EMR_STROKEPATH (64)
        let mut ell_body = Vec::new();
        for v in [10i32, 10, 110, 90] {
            ell_body.extend_from_slice(&v.to_le_bytes());
        }
        // EMR_POLYDRAW16 (92): 2 points PT_MOVETO (0,0) -> PT_LINETO (80,40)
        let mut pd = vec![0u8; 20 + 2 * 4 + 4];
        pd[16..20].copy_from_slice(&2u32.to_le_bytes());
        pd[20..22].copy_from_slice(&5i16.to_le_bytes());
        pd[22..24].copy_from_slice(&5i16.to_le_bytes());
        pd[24..26].copy_from_slice(&80i16.to_le_bytes());
        pd[26..28].copy_from_slice(&40i16.to_le_bytes());
        pd[28] = 0x06; // PT_MOVETO
        pd[29] = 0x02; // PT_LINETO
        // EMR_EXTTEXTOUTA (83) with CP1252 "caf\xE9" (charset=0 default)
        let mut txt_a = vec![0u8; 68 + 4];
        txt_a[28..32].copy_from_slice(&12i32.to_le_bytes());
        txt_a[32..36].copy_from_slice(&24i32.to_le_bytes());
        txt_a[36..40].copy_from_slice(&4u32.to_le_bytes());
        txt_a[40..44].copy_from_slice(&76u32.to_le_bytes());
        txt_a[68..72].copy_from_slice(b"caf\xE9");

        let emf = [
            header,
            rec(33, &[]),
            rec(57, &2u32.to_le_bytes()),
            rec(45, &arc_body),
            rec(34, &(-1i32).to_le_bytes()),
            rec(59, &[]),
            rec(42, &ell_body),
            rec(60, &[]),
            rec(64, &[0u8; 16]),
            rec(92, &pd),
            rec(83, &txt_a),
            rec(14, &[0u8; 12]),
        ]
        .concat();
        let svg = String::from_utf8(emf_to_svg_inner(&emf, false).expect("EMF must render")).unwrap();
        assert!(svg.contains("A100.00 50.00 0 0 1 100.00 100.00"), "expected CW arc sweep=1: {svg}");
        assert!(svg.contains("C110.00 "), "expected cubic Bezier curve for path ellipse: {svg}");
        assert!(svg.contains("M5 5 L80 40"), "expected PolyDraw16 path: {svg}");
        assert!(svg.contains("café"), "expected CP1252 decoding for ANSI ExtTextOutA: {svg}");
    }

    #[test]
    fn wmf_arc_chord_pie_restoredc_and_window_ops_render_svg() {
        let wmf_rec = |rfn: u16, words: &[u16]| -> Vec<u8> {
            let sz_words = (3 + words.len()) as u32;
            let mut out = Vec::with_capacity((sz_words as usize) * 2);
            out.extend_from_slice(&sz_words.to_le_bytes());
            out.extend_from_slice(&rfn.to_le_bytes());
            for &w in words {
                out.extend_from_slice(&w.to_le_bytes());
            }
            out
        };
        let mut hdr = vec![0u8; 18];
        hdr[0..2].copy_from_slice(&1u16.to_le_bytes()); // mtType = memory
        hdr[2..4].copy_from_slice(&9u16.to_le_bytes()); // mtHeaderSize = 9 words
        hdr[4..6].copy_from_slice(&0x0300u16.to_le_bytes()); // mtVersion

        // SetWindowOrg (0,0), SetWindowExt (100,200), OffsetWindowOrg (dy=10, dx=5),
        // ScaleWindowExt (yDen=1, yNum=2, xDen=1, xNum=2), SaveDC x2, RestoreDC(-2),
        // META_PIE (0x081A): yEnd=50, xEnd=100, yStart=0, xStart=50, bottom=100, right=100, top=0, left=0
        let mut wmf = [
            hdr,
            wmf_rec(0x020B, &[0, 0]),
            wmf_rec(0x020C, &[100, 200]),
            wmf_rec(0x0211, &[10, 5]),
            wmf_rec(0x0410, &[1, 2, 1, 2]),
            wmf_rec(0x020D, &[0, 0]),
            wmf_rec(0x001E, &[]),
            wmf_rec(0x001E, &[]),
            wmf_rec(0x0127, &[(-2i16) as u16]),
            wmf_rec(0x081A, &[50, 100, 0, 50, 100, 100, 0, 0]),
            wmf_rec(0x0000, &[]),
        ]
        .concat();
        let total_words = (wmf.len() / 2) as u32;
        wmf[6..10].copy_from_slice(&total_words.to_le_bytes());

        let svg = String::from_utf8(wmf_to_svg_inner(&wmf, true).expect("WMF must render in pure-rust"))
            .unwrap();
        assert!(svg.contains("viewBox=\"5 10 400 200\""), "expected offset+scaled viewBox: {svg}");
        assert!(svg.contains("<path d=\"M50.00 50.00 L50.00 0.00 A50.00 50.00"), "expected META_PIE path: {svg}");
    }
}
