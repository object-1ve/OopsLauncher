use std::path::Path;

#[cfg(target_os = "windows")]
mod win_icon {
    use std::collections::{HashMap, VecDeque};
    use std::io::Cursor;
    use std::path::Path;
    use std::sync::LazyLock;

    use base64::Engine as _;
    use base64::engine::general_purpose;
    use image::{
        imageops::{flip_vertical, resize, FilterType},
        ImageBuffer, ImageFormat, Rgba,
    };
    use parking_lot::Mutex;
    use windows::{
        core::{ComInterface, HSTRING, PCWSTR},
        Win32::Foundation::SIZE,
        Win32::Graphics::Gdi::{DeleteObject, GetObjectW, BITMAP},
        Win32::UI::Shell::{
            IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
        },
    };

    use crate::utils::{apps_folder_app_id, create_apps_folder_item, ensure_com_ready};

    /// 默认图标边长（像素）。资源管理器网格项图标 CSS 尺寸 48px，2 倍屏需要 96px，128 留余量。
    pub const DEFAULT_ICON_SIZE: u32 = 128;

    /// 允许的图标边长范围，防止前端传入异常值导致无谓的位图分配。
    const ICON_SIZE_MIN: u32 = 16;
    const ICON_SIZE_MAX: u32 = 256;

    /// 这些类型的图标随文件本身变化（图标来自文件内嵌资源），必须按完整路径缓存；
    /// 其它类型在资源管理器里按扩展名共用同一个系统图标，可按扩展名缓存。
    const PER_FILE_ICON_EXTS: &[&str] = &[
        "exe", "lnk", "ico", "url", "msi", "scr", "cpl", "com", "pif", "bat", "cmd", "ps1",
        "vbs", "jar", "dll", "ocx",
    ];

    /// 缓存键数量上限：一个键 = 一种尺寸 + 一个目录/扩展名/路径。
    const ICON_CACHE_LIMIT: usize = 512;

    /// 计算图标可见内容边界时的 alpha 阈值，忽略半透明阴影和外框。
    const CONTENT_ALPHA_THRESHOLD: u8 = 128;

    /// 裁切内容边界时向外保留的像素数，避免裁掉抗锯齿边缘。
    const CONTENT_PADDING: u32 = 1;

    struct IconCache {
        entries: HashMap<String, String>,
        order: VecDeque<String>,
    }

    impl IconCache {
        fn insert(&mut self, key: String, icon: String) {
            if self.entries.len() >= ICON_CACHE_LIMIT {
                let drop_count = ICON_CACHE_LIMIT / 4 + 1;
                for _ in 0..drop_count {
                    if let Some(oldest) = self.order.pop_front() {
                        self.entries.remove(&oldest);
                    }
                }
            }
            self.order.push_back(key.clone());
            self.entries.insert(key, icon);
        }
    }

    /// 进程级图标缓存：目录/扩展名类图标只走一次 Shell。
    static ICON_CACHE: LazyLock<Mutex<IconCache>> = LazyLock::new(|| {
        Mutex::new(IconCache {
            entries: HashMap::new(),
            order: VecDeque::new(),
        })
    });

    /// 计算图标缓存键：目录共用一个图标；扩展名类图标按扩展名共用；带内嵌图标的类型按完整路径区分；
    /// AppsFolder 中的 UWP/打包应用按 AUMID 单独缓存。
    pub(super) fn cache_key(path: &Path, size: u32) -> String {
        if let Some(app_id) = path.to_str().and_then(apps_folder_app_id) {
            return format!("app:{size}:{}", app_id.to_lowercase());
        }
        if path.is_dir() {
            return format!("dir:{size}");
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if PER_FILE_ICON_EXTS.contains(&ext.as_str()) {
            format!("file:{size}:{}", path.to_string_lossy().to_lowercase())
        } else {
            format!("ext:{size}:{ext}")
        }
    }

    /// 该路径的图标能否被其它文件复用（目录图标、按扩展名的类型图标）：能则返回其通用缓存键。
    /// 前端按同一键前缀直接命中通用图标，避免「先占位符再换图标」的闪烁。
    pub(super) fn shared_cache_key(path: &Path, size: u32) -> Option<String> {
        let key = cache_key(path, size);
        let shared = key.starts_with("dir:") || key.starts_with("ext:");
        shared.then_some(key)
    }

    /// 取指定边长的图标（data:image/png;base64），命中缓存时不做任何 Shell 调用。
    pub fn get_file_icon(path: &Path, size: u32) -> Result<String, String> {
        let size = size.clamp(ICON_SIZE_MIN, ICON_SIZE_MAX);
        let path_str = path.to_str().ok_or("Invalid path")?;
        let key = cache_key(path, size);

        if let Some(cached) = ICON_CACHE.lock().entries.get(&key) {
            return Ok(cached.clone());
        }

        let icon = extract_icon(path_str, size)?;
        // 只缓存成功结果：失败多为路径不可访问或临时占用，缓存会让整类文件永久丢图标
        ICON_CACHE.lock().insert(key, icon.clone());
        Ok(icon)
    }

    fn extract_icon(path_str: &str, size: u32) -> Result<String, String> {
        ensure_com_ready();

        let shell_item_image_factory: IShellItemImageFactory =
            if let Some(app_id) = apps_folder_app_id(path_str) {
                let shell_item: IShellItem = create_apps_folder_item(app_id)
                    .map_err(|e| format!("Failed to create shell item: {}", e))?;
                shell_item
                    .cast()
                    .map_err(|e| format!("Failed to get image factory: {}", e))?
            } else {
                // SHCreateItemFromParsingName 只认反斜杠，混用 '/' 会直接返回 E_INVALIDARG(0x80070057)
                let shell_path = path_str.replace('/', "\\");
                let h_path = HSTRING::from(shell_path.as_str());

                unsafe {
                    SHCreateItemFromParsingName(PCWSTR(h_path.as_ptr()), None)
                        .map_err(|e| format!("Failed to create shell item: {}", e))?
                }
            };

        let image_buffer = get_image_buffer(&shell_item_image_factory, size as i32)?;

        // 统一裁掉透明留白并缩放到目标边长，避免小尺寸原生图标在大画布里显示偏小
        let normalized = normalize_icon(image_buffer, size);

        // 转换为 base64
        Ok(image_buffer_to_base64(normalized))
    }

    fn get_image_buffer(
        factory: &IShellItemImageFactory,
        size: i32,
    ) -> Result<ImageBuffer<Rgba<u8>, Vec<u8>>, String> {
        unsafe {
            let h_bitmap = factory
                .GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY)
                .map_err(|e| format!("Failed to get image: {}", e))?;

            let mut bitmap: BITMAP = BITMAP::default();
            GetObjectW(
                h_bitmap,
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut bitmap as *mut _ as _),
            );

            let width = bitmap.bmWidth as u32;
            let height = bitmap.bmHeight as u32;

            // 确保有位图数据
            if bitmap.bmBits.is_null() {
                DeleteObject(h_bitmap);
                return Err("Bitmap bits are null".to_string());
            }

            let pixel_data = std::slice::from_raw_parts(
                bitmap.bmBits as *const u8,
                (width * height * 4) as usize,
            );

            let mut buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixel_data.to_vec())
                .ok_or("Failed to create image buffer")?;

            // Windows 返回的是 BGRA，转换为 RGBA
            for pixel in buffer.pixels_mut() {
                let b = pixel[0];
                let r = pixel[2];
                pixel[0] = r;
                pixel[2] = b;
            }

            DeleteObject(h_bitmap);
            Ok(buffer)
        }
    }

    /// 将图标裁到可见内容并等比缩放到目标边长，居中放到透明正方形画布上。
    ///
    /// Shell 在请求尺寸大于图标原生尺寸时不会放大图标，而是把原生小图标居中放进大画布
    /// （例如只有 48px 资源的程序在 128px 画布里只占 48px），直接显示会导致各程序图标大小不一。
    pub(super) fn normalize_icon(
        buffer: ImageBuffer<Rgba<u8>, Vec<u8>>,
        size: u32,
    ) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
        let Some((x0, y0, x1, y1)) = content_bounds(&buffer) else {
            return buffer;
        };

        let x0 = x0.saturating_sub(CONTENT_PADDING);
        let y0 = y0.saturating_sub(CONTENT_PADDING);
        let x1 = (x1 + CONTENT_PADDING).min(buffer.width() - 1);
        let y1 = (y1 + CONTENT_PADDING).min(buffer.height() - 1);
        let crop_w = x1 - x0 + 1;
        let crop_h = y1 - y0 + 1;
        let target = size.max(1);

        // 已经铺满目标画布时无需重采样，保持原始像素
        if x0 == 0
            && y0 == 0
            && buffer.width() == target
            && buffer.height() == target
            && crop_w == target
            && crop_h == target
        {
            return buffer;
        }

        let scale = target as f32 / crop_w.max(crop_h) as f32;
        let new_w = ((crop_w as f32 * scale).round() as u32).clamp(1, target);
        let new_h = ((crop_h as f32 * scale).round() as u32).clamp(1, target);

        let cropped = image::imageops::crop_imm(&buffer, x0, y0, crop_w, crop_h).to_image();
        let resized = resize_premultiplied(&cropped, new_w, new_h);

        let mut canvas = ImageBuffer::from_pixel(target, target, Rgba([0, 0, 0, 0]));
        image::imageops::replace(
            &mut canvas,
            &resized,
            ((target - new_w) / 2) as i64,
            ((target - new_h) / 2) as i64,
        );
        canvas
    }

    /// 可见内容（alpha 达到阈值）的外接矩形；整张图都近乎透明时退化为任意非透明像素。
    fn content_bounds(buffer: &ImageBuffer<Rgba<u8>, Vec<u8>>) -> Option<(u32, u32, u32, u32)> {
        bounds_with_alpha(buffer, CONTENT_ALPHA_THRESHOLD)
            .or_else(|| bounds_with_alpha(buffer, 1))
    }

    fn bounds_with_alpha(
        buffer: &ImageBuffer<Rgba<u8>, Vec<u8>>,
        min_alpha: u8,
    ) -> Option<(u32, u32, u32, u32)> {
        let mut min_x = u32::MAX;
        let mut min_y = u32::MAX;
        let mut max_x = 0;
        let mut max_y = 0;
        let mut found = false;

        for (x, y, pixel) in buffer.enumerate_pixels() {
            if pixel[3] >= min_alpha {
                found = true;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }

        found.then_some((min_x, min_y, max_x, max_y))
    }

    /// 先预乘 alpha 再缩放，避免透明像素的黑色 RGB 在插值时污染边缘。
    fn resize_premultiplied(
        buffer: &ImageBuffer<Rgba<u8>, Vec<u8>>,
        width: u32,
        height: u32,
    ) -> ImageBuffer<Rgba<u8>, Vec<u8>> {
        let mut premultiplied = buffer.clone();
        for pixel in premultiplied.pixels_mut() {
            let alpha = pixel[3] as u32;
            for channel in &mut pixel.0[..3] {
                *channel = ((*channel as u32 * alpha + 127) / 255) as u8;
            }
        }

        let mut resized = resize(&premultiplied, width, height, FilterType::Triangle);
        for pixel in resized.pixels_mut() {
            let alpha = pixel[3] as u32;
            if alpha == 0 {
                pixel.0[..3].fill(0);
            } else if alpha < 255 {
                for channel in &mut pixel.0[..3] {
                    *channel = (((*channel as u32 * 255) + alpha / 2) / alpha).min(255) as u8;
                }
            }
        }
        resized
    }

    fn image_buffer_to_base64(buffer: ImageBuffer<Rgba<u8>, Vec<u8>>) -> String {
        let mut cursor = Cursor::new(Vec::new());
        // Windows GDI 位图通常是倒置的，所以需要翻转
        let flipped_buffer = flip_vertical(&buffer);
        flipped_buffer.write_to(&mut cursor, ImageFormat::Png).unwrap();
        let encoded = general_purpose::STANDARD.encode(cursor.into_inner());
        format!("data:image/png;base64,{}", encoded)
    }
}

#[cfg(target_os = "windows")]
pub use win_icon::DEFAULT_ICON_SIZE;

/// 该路径的图标能否被其它文件复用（目录图标、按扩展名的类型图标），能则返回其通用缓存键。
#[cfg(target_os = "windows")]
pub fn shared_cache_key(path: &Path, size: u32) -> Option<String> {
    win_icon::shared_cache_key(path, size)
}

/// 非 Windows 平台没有原生图标，统一返回空串（前端显示占位符）。
#[cfg(not(target_os = "windows"))]
pub const DEFAULT_ICON_SIZE: u32 = 128;

/// 非 Windows 平台没有可复用的系统图标。
#[cfg(not(target_os = "windows"))]
pub fn shared_cache_key(_path: &Path, _size: u32) -> Option<String> {
    None
}

/// 取文件/目录的系统图标，返回 `data:image/png;base64,...`。
/// 同一目录、同扩展名的文件共用一份缓存，重复调用不会重复走 Shell。
#[cfg(target_os = "windows")]
pub fn get_file_icon(path: &Path, size: u32) -> Result<String, String> {
    win_icon::get_file_icon(path, size)
}

#[cfg(not(target_os = "windows"))]
pub fn get_file_icon(_path: &Path, _size: u32) -> Result<String, String> {
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "windows")]
    mod windows_tests {
        use super::super::win_icon::{cache_key, normalize_icon};
        use image::{ImageBuffer, Rgba};
        use std::path::Path;

        #[test]
        fn test_cache_key_groups_files_by_extension() {
            // 同一扩展名 + 同一尺寸必须落在同一个键上（这批文件共用一次 Shell 图标提取）
            let a = cache_key(Path::new("C:\\dir\\a.txt"), 32);
            let b = cache_key(Path::new("C:\\other\\b.TXT"), 32);
            assert_eq!(a, b, "同扩展名文件必须共用一个缓存键");

            // 尺寸不同必须分开缓存，否则网格视图会拿到列表尺寸的图标
            assert_ne!(a, cache_key(Path::new("C:\\dir\\a.txt"), 64));
        }

        #[test]
        fn test_cache_key_separates_per_file_icon_types() {
            // exe/lnk 等类型的图标来自文件内嵌资源，必须按路径区分，否则两个 exe 会显示同一个图标
            let one = cache_key(Path::new("C:\\dir\\one.exe"), 32);
            let two = cache_key(Path::new("C:\\dir\\two.exe"), 32);
            assert_ne!(one, two, "exe 必须按完整路径区分");

            // 目录与无扩展名文件不能混在一起
            assert_ne!(
                cache_key(Path::new("C:\\Windows"), 32),
                cache_key(Path::new("C:\\Windows\\hosts"), 32)
            );
        }

        #[test]
        fn test_cache_key_separates_apps_folder_apps() {
            let calc = cache_key(
                Path::new("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                32,
            );
            let photos = cache_key(
                Path::new("shell:AppsFolder\\Microsoft.Windows.Photos_8wekyb3d8bbwe!App"),
                32,
            );
            assert!(calc.starts_with("app:32:"), "AppsFolder 应用应按 AUMID 缓存: {calc}");
            assert_ne!(calc, photos, "不同 UWP 应用不能共用图标缓存键");
            assert_ne!(
                calc,
                cache_key(
                    Path::new("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
                    64
                ),
                "不同尺寸必须分开缓存"
            );
        }

        #[test]
        fn test_normalize_icon_scales_padded_icon_to_fill_canvas() {
            // 模拟 Shell 把原生 16x16 小图标居中放进 64x64 透明画布
            let mut canvas = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
            for y in 24..40 {
                for x in 24..40 {
                    canvas.put_pixel(x, y, Rgba([255, 128, 0, 255]));
                }
            }

            let normalized = normalize_icon(canvas, 32);
            assert_eq!((normalized.width(), normalized.height()), (32, 32));

            let xs = normalized
                .enumerate_pixels()
                .filter(|(_, _, p)| p[3] >= 128)
                .map(|(x, _, _)| x);
            let ys = normalized
                .enumerate_pixels()
                .filter(|(_, _, p)| p[3] >= 128)
                .map(|(_, y, _)| y);
            let w = xs.clone().max().unwrap() - xs.min().unwrap() + 1;
            let h = ys.clone().max().unwrap() - ys.min().unwrap() + 1;
            assert!(w >= 28 && h >= 28, "小图标应放大到铺满画布: {w}x{h}");
        }

        #[test]
        fn test_normalize_icon_preserves_aspect_ratio_and_full_bleed() {
            // 32x16 的宽图标按比例缩放并垂直居中，不应被拉伸成正方形
            let mut wide = ImageBuffer::from_pixel(64, 64, Rgba([0, 0, 0, 0]));
            for y in 24..40 {
                for x in 16..48 {
                    wide.put_pixel(x, y, Rgba([255, 255, 255, 255]));
                }
            }
            let normalized = normalize_icon(wide, 32);
            let xs = normalized
                .enumerate_pixels()
                .filter(|(_, _, p)| p[3] >= 128)
                .map(|(x, _, _)| x);
            let ys = normalized
                .enumerate_pixels()
                .filter(|(_, _, p)| p[3] >= 128)
                .map(|(_, y, _)| y);
            let w = xs.clone().max().unwrap() - xs.min().unwrap() + 1;
            let h = ys.clone().max().unwrap() - ys.min().unwrap() + 1;
            assert!((28..=32).contains(&w), "宽图标宽度应接近画布宽度: {w}");
            assert!((13..=18).contains(&h), "宽图标高度应保持约 16px: {h}");
            assert!((w as f32 / h as f32 - 2.0).abs() < 0.3, "宽高比应保持约 2:1: {w}x{h}");

            // 已经铺满目标画布的图标保持原始像素，不做多余重采样
            let full = ImageBuffer::from_pixel(32, 32, Rgba([1, 2, 3, 255]));
            assert_eq!(normalize_icon(full.clone(), 32), full);
        }

        #[test]
        fn test_get_file_icon_accepts_forward_slashes() {
            // 用户在地址栏输入 C:/Windows 时列出的路径会混用分隔符，
            // SHCreateItemFromParsingName 只认反斜杠，这里必须仍然取到图标
            let icon = crate::icon::get_file_icon(Path::new("C:/Windows"), 32);
            assert!(
                icon.as_ref().is_ok_and(|i| i.starts_with("data:image/png;base64,")),
                "C:/Windows 应能取到 PNG 图标: {:?}",
                icon.err()
            );
        }
    }
}
