use std::fs;
use std::path::Path;
use std::process::Command;

use crate::db::get_db_connection;
use crate::error::AppError;
use crate::icon::{get_file_icon, shared_cache_key, DEFAULT_ICON_SIZE};
use crate::models::{FileIcons, FileInfo};
use crate::utils::{apps_folder_app_id, resolve_shortcut, to_abs_path};
#[cfg(target_os = "windows")]
use crate::utils::{
    apps_folder_item_exists, apps_folder_path, create_apps_folder_item, ensure_com_ready,
};
use rusqlite::params;
use serde::{Deserialize, Serialize};

pub fn list_directory(app: &tauri::AppHandle, path: String) -> Result<Vec<FileInfo>, AppError> {
    let mut results = Vec::new();

    // Get cached folder sizes if possible
    let cached_sizes = if let Ok(conn) = get_db_connection(app) {
        let stmt = conn.prepare("SELECT path, size FROM folder_sizes").ok();
        stmt.and_then(|mut s| {
            s.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .ok()
            .map(|iter| {
                iter.filter_map(|r| r.ok())
                    .collect::<std::collections::HashMap<String, i64>>()
            })
        })
    } else {
        None
    };

    // 如果路径为空或为 "This PC"，列出 Windows 盘符
    if path.is_empty() || path == "This PC" || path == "此电脑" {
        #[cfg(target_os = "windows")]
        {
            use windows::Win32::Storage::FileSystem::GetLogicalDrives;
            let drives = unsafe { GetLogicalDrives() };
            for i in 0..26 {
                if (drives >> i) & 1 == 1 {
                    let drive_letter = (b'A' + i as u8) as char;
                    let drive_path = format!("{}:\\", drive_letter);
                    let icon = get_file_icon(Path::new(&drive_path), DEFAULT_ICON_SIZE).unwrap_or_default();

                    results.push(FileInfo {
                        id: format!("drive-{}", drive_letter),
                        name: drive_path.clone(),
                        display_name: format!("本地磁盘 ({}:)", drive_letter),
                        path: drive_path,
                        size: 0,
                        r#type: "directory".to_string(),
                        icon,
                        content: None,
                        args: None,
                        category: None,
                        open_count: None,
                        last_opened: None,
                        created_at: None,
                        modified_at: None,
                        notes: None,
                        is_pinned: Some(false),
                        dir_size_calculated: Some(false),
                        is_reparse_point: Some(false),
                    });
                }
            }
            return Ok(results);
        }
        #[cfg(not(target_os = "windows"))]
        {
            let p = Path::new("/");
            results.push(FileInfo {
                id: "root".to_string(),
                name: "/".to_string(),
                display_name: "根目录".to_string(),
                path: "/".to_string(),
                size: 0,
                r#type: "directory".to_string(),
                icon: get_file_icon(p, DEFAULT_ICON_SIZE).unwrap_or_default(),
                content: None,
                args: None,
                category: None,
                open_count: None,
                last_opened: None,
                created_at: None,
                modified_at: None,
                notes: None,
                is_pinned: Some(false),
                dir_size_calculated: Some(false),
                is_reparse_point: Some(false),
            });
            return Ok(results);
        }
    }

    let abs_path = to_abs_path(&path)?;
    let p = Path::new(&abs_path);
    if !p.is_dir() {
        return Err(AppError::NotFound(format!("Not a directory: {}", abs_path)));
    }

    for entry in fs::read_dir(p)? {
        let entry = entry?;
        let entry_path = entry.path();
        let name = entry_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        if name.starts_with('$') {
            continue;
        }

        let metadata = entry.metadata()?;
        let is_dir = metadata.is_dir();
        let is_reparse_point = metadata.file_type().is_symlink() || {
            #[cfg(target_os = "windows")]
            {
                use std::os::windows::fs::MetadataExt;
                (metadata.file_attributes() & 0x400) != 0 // FILE_ATTRIBUTE_REPARSE_POINT
            }
            #[cfg(not(target_os = "windows"))]
            {
                false
            }
        };

        let extension = if is_dir {
            "directory".to_string()
        } else {
            entry_path
                .extension()
                .map(|e| e.to_string_lossy().to_string())
                .unwrap_or_default()
        };

        // 移除图标同步获取，改为前端按需请求
        let icon = String::new();
        let path_str = entry_path.to_string_lossy().to_string();

        let (size, dir_size_calculated) = if is_dir {
            if let Some(&s) = cached_sizes.as_ref().and_then(|m| m.get(&path_str)) {
                (s as u64, Some(true))
            } else {
                (0, Some(false))
            }
        } else {
            (metadata.len(), Some(true))
        };

        results.push(FileInfo {
            id: generate_id(),
            name: name.clone(),
            display_name: name,
            path: path_str,
            size,
            r#type: extension,
            icon,
            content: None,
            args: None,
            category: None,
            open_count: None,
            last_opened: None,
            created_at: metadata
                .created()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            modified_at: metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64),
            notes: None,
            is_pinned: Some(false),
            dir_size_calculated,
            is_reparse_point: Some(is_reparse_point),
        });
    }

    // 排序：目录在前，名称排序
    results.sort_by(|a, b| {
        let a_is_dir = a.r#type == "directory";
        let b_is_dir = b.r#type == "directory";
        if a_is_dir != b_is_dir {
            return b_is_dir.cmp(&a_is_dir);
        }
        a.name.to_lowercase().cmp(&b.name.to_lowercase())
    });

    Ok(results)
}

pub fn scan_start_menu_programs(_app: &tauri::AppHandle) -> Result<Vec<FileInfo>, AppError> {
    collect_start_menu_programs()
}

fn collect_start_menu_programs() -> Result<Vec<FileInfo>, AppError> {
    let mut results = Vec::new();
    let mut seen_paths: std::collections::HashSet<String> = std::collections::HashSet::new();

    #[cfg(target_os = "windows")]
    {
        // 开始菜单包含全用户与当前用户两处，只扫 ProgramData 会漏掉仅为当前用户安装的程序
        let program_data =
            std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".to_string());
        let mut start_menu_dirs = vec![Path::new(&program_data)
            .join(r"Microsoft\Windows\Start Menu\Programs")];
        if let Ok(appdata) = std::env::var("APPDATA") {
            start_menu_dirs.push(
                Path::new(&appdata).join(r"Microsoft\Windows\Start Menu\Programs"),
            );
        }

        for start_menu_dir in start_menu_dirs {
            if start_menu_dir.is_dir() {
                if let Err(e) = scan_dir_recursive(&start_menu_dir, &mut results, &mut seen_paths) {
                    println!(
                        "Failed to scan start menu dir {}: {}",
                        start_menu_dir.display(),
                        e
                    );
                }
            }
        }

        // UWP/打包应用没有开始菜单 .lnk，需从 AppsFolder 单独枚举
        if let Err(e) = scan_uwp_apps(&mut results, &mut seen_paths) {
            println!("Failed to enumerate UWP apps: {}", e);
        }
    }

    Ok(results)
}

/// 判断 AppsFolder 的解析名是否是 UWP/MSIX 打包应用的 AUMID。
/// 形如 `<包族名>_<13位发布者哈希>!<应用ID>`，例如 `Microsoft.WindowsCalculator_8wekyb3d8bbwe!App`。
fn is_package_aumid(app_id: &str) -> bool {
    let Some((family, app)) = app_id.split_once('!') else {
        return false;
    };
    if app.is_empty() {
        return false;
    }
    let Some((_, hash)) = family.rsplit_once('_') else {
        return false;
    };
    hash.len() == 13 && hash.chars().all(|c| c.is_ascii_alphanumeric())
}

fn is_uninstall_entry(value: &str) -> bool {
    let lower = value.to_lowercase();
    lower.contains("uninstall") || lower.contains("卸载")
}

#[cfg(target_os = "windows")]
unsafe fn shell_display_name(
    item: &windows::Win32::UI::Shell::IShellItem,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;

    let ptr = item.GetDisplayName(sigdn).ok()?;
    if ptr.is_null() {
        return None;
    }
    let name = ptr.to_string().ok();
    CoTaskMemFree(Some(ptr.0 as *const _));
    name
}

#[cfg(target_os = "windows")]
fn file_info_from_apps_folder_item(
    item: &windows::Win32::UI::Shell::IShellItem,
    app_id: &str,
) -> FileInfo {
    use windows::Win32::UI::Shell::{SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};

    let display_name = unsafe { shell_display_name(item, SIGDN_NORMALDISPLAY) }
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| app_id.to_string());
    let resolved_id = unsafe { shell_display_name(item, SIGDN_PARENTRELATIVEPARSING) }
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| app_id.to_string());
    let path = apps_folder_path(&resolved_id);
    let icon = get_file_icon(Path::new(&path), DEFAULT_ICON_SIZE)
        .unwrap_or_else(|_| "📦".to_string());
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    FileInfo {
        id: generate_id(),
        name: display_name.clone(),
        display_name,
        path,
        size: 0,
        r#type: "exe".to_string(),
        icon,
        content: None,
        args: None,
        category: None,
        open_count: None,
        last_opened: None,
        created_at: Some(now_ms),
        modified_at: Some(now_ms),
        notes: None,
        is_pinned: Some(false),
        dir_size_calculated: Some(true),
        is_reparse_point: Some(false),
    }
}

#[cfg(target_os = "windows")]
fn scan_uwp_apps(
    results: &mut Vec<FileInfo>,
    seen_paths: &mut std::collections::HashSet<String>,
) -> Result<(), AppError> {
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem,
        SHCreateItemInKnownFolder, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };

    ensure_com_ready();

    unsafe {
        let apps_folder: IShellItem =
            SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, 0, PCWSTR::null())
                .map_err(|e| AppError::Platform(format!("无法打开开始菜单应用列表: {}", e)))?;
        let enumerator: IEnumShellItems = apps_folder
            .BindToHandler(None, &BHID_EnumItems)
            .map_err(|e| AppError::Platform(format!("无法枚举开始菜单应用: {}", e)))?;

        loop {
            let mut items: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            if enumerator.Next(&mut items, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let Some(item) = items[0].take() else {
                break;
            };

            let Some(app_id) = shell_display_name(&item, SIGDN_PARENTRELATIVEPARSING) else {
                continue;
            };
            // 只补充 UWP/打包应用：传统 Win32 应用已由开始菜单 .lnk 扫描覆盖（可保留启动参数）
            if !is_package_aumid(&app_id) {
                continue;
            }

            let display_name = shell_display_name(&item, SIGDN_NORMALDISPLAY).unwrap_or_default();
            if display_name.is_empty()
                || is_uninstall_entry(&display_name)
                || is_uninstall_entry(&app_id)
            {
                continue;
            }

            let path = apps_folder_path(&app_id);
            let seen_key = format!("{}\u{0}", path);
            if !seen_paths.insert(seen_key) {
                continue;
            }

            let mut file_info = file_info_from_apps_folder_item(&item, &app_id);
            file_info.category = Some("start_menu".to_string());
            file_info.open_count = Some(0);
            results.push(file_info);
        }
    }

    Ok(())
}

#[cfg(target_os = "windows")]
fn scan_dir_recursive(
    dir: &Path,
    results: &mut Vec<FileInfo>,
    seen_paths: &mut std::collections::HashSet<String>,
) -> Result<(), AppError> {
    if !dir.is_dir() {
        return Ok(());
    }

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.is_dir() {
            scan_dir_recursive(&path, results, seen_paths)?;
        } else if let Some(ext) = path.extension() {
            if ext.to_string_lossy().to_lowercase() == "lnk" {
                let path_str = path.to_string_lossy().to_string();

                // 过滤包含 uninstall 或 卸载 的文件
                let lower_path = path_str.to_lowercase();
                if lower_path.contains("uninstall") || lower_path.contains("卸载") {
                    continue;
                }

                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();

                // 再次解析快捷方式以获取显示名称、目标和启动参数
                let (target_path, shortcut_args) = resolve_shortcut(&path_str);

                // 如果目标路径为空，或者是空的快捷方式，跳过
                if target_path.is_empty() {
                    continue;
                }

                // 检查目标是否存在且是文件
                let target_p = Path::new(&target_path);
                if !target_p.exists() || !target_p.is_file() {
                    continue;
                }

                // 同一 exe 可能靠不同参数启动不同功能（如腾讯应用宝），
                // 因此去重键必须包含参数，否则只会保留其中一个快捷方式。
                let seen_key = format!(
                    "{}\u{0}{}",
                    target_path,
                    shortcut_args.as_deref().unwrap_or("")
                );
                if seen_paths.contains(&seen_key) {
                    continue;
                }
                seen_paths.insert(seen_key);

                let display_name = if let Some(last_dot_idx) = name.rfind('.') {
                    name[..last_dot_idx].to_string()
                } else {
                    name.clone()
                };

                // 获取基础信息和图标，避免使用 get_file_info 以免触发重型操作（如读取文本内容）
                let target_p = Path::new(&target_path);
                let icon = match get_file_icon(target_p, DEFAULT_ICON_SIZE) {
                    Ok(icon) => icon,
                    Err(_) => "📦".to_string(), // 失败回退到 emoji
                };
                let size = fs::metadata(target_p).map(|m| m.len()).unwrap_or(0);

                results.push(FileInfo {
                    id: generate_id(),
                    name: name.clone(),
                    display_name,
                    path: target_path,
                    size,
                    r#type: "exe".to_string(),
                    icon,
                    content: None,
                    args: shortcut_args,
                    category: Some("start_menu".to_string()),
                    open_count: Some(0),
                    last_opened: None,
                    created_at: None,
                    modified_at: None,
                    notes: None,
                    is_pinned: Some(false),
                    dir_size_calculated: Some(true),
                    is_reparse_point: Some(false),
                });
            }
        }
    }
    Ok(())
}

fn generate_id() -> String {
    use std::time::SystemTime;
    let now = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:x}", now)
}

pub fn save_files(app: &tauri::AppHandle, files: Vec<FileInfo>) -> Result<(), AppError> {
    let mut conn = get_db_connection(app)?;
    let tx = conn.transaction()?;

    tx.execute("DELETE FROM files", [])?;

    let mut stmt = tx.prepare(
        "INSERT OR REPLACE INTO files (id, name, display_name, path, size, type, icon, content, args, category, open_count, last_opened, created_at, modified_at, notes, is_pinned) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )?;

    for file in &files {
        let path = file.path.trim().to_string();
        if path.is_empty() {
            println!("Skipping file with empty path: {}", file.name);
            continue;
        }

        let category_id = file.category.as_deref().unwrap_or("main");
        let created_at = file.created_at.unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64
        });
        let modified_at = file.modified_at.unwrap_or(created_at);

        stmt.execute(params![
            &file.id,
            &file.name,
            &file.display_name,
            &path,
            file.size as i64,
            &file.r#type,
            &file.icon,
            &file.content,
            file.args.as_deref().unwrap_or(""),
            category_id,
            file.open_count.unwrap_or(0) as i64,
            file.last_opened,
            created_at,
            modified_at,
            &file.notes,
            if file.is_pinned.unwrap_or(false) {
                1
            } else {
                0
            }
        ])
        .map_err(|e| {
            println!("Failed to save file {} to DB: {}", file.name, e);
            AppError::Database(format!("Failed to save file {}: {}", file.name, e))
        })?;
    }

    drop(stmt);
    tx.commit()?;

    // 将 WAL 中已提交的页合并回主库，确保 oopslauncher.db 是自包含的，
    // 退出/拷贝时不会因遗漏 -wal/-shm 伴随文件而丢失最近写入。
    conn.execute("PRAGMA wal_checkpoint(TRUNCATE)", []).ok();

    // Sync open_count from files to favorites
    conn.execute(
        "UPDATE favorites SET open_count = (SELECT open_count FROM files WHERE files.path = favorites.path)",
        [],
    )
    .ok();

    println!("Successfully saved {} files to database.", files.len());
    Ok(())
}

pub fn load_files(app: &tauri::AppHandle) -> Result<Vec<FileInfo>, AppError> {
    let conn = get_db_connection(app)?;

    let mut stmt = conn
        .prepare(
            "SELECT id, name, display_name, path, size, type, icon, content, args, category, open_count, last_opened, created_at, modified_at, notes, is_pinned FROM files ORDER BY open_count DESC",
        )?;

    let files_iter = stmt.query_map([], |row| {
        let file_type = row.get::<_, String>(5).unwrap_or_default();
        Ok(FileInfo {
            id: row.get(0)?,
            name: row.get(1)?,
            display_name: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            path: row.get(3)?,
            size: row.get::<_, i64>(4).unwrap_or(0) as u64,
            r#type: file_type.clone(),
            icon: row.get::<_, String>(6).unwrap_or_default(),
            content: row.get::<_, Option<String>>(7).unwrap_or(None),
            args: row
                .get::<_, Option<String>>(8)
                .unwrap_or(None)
                .filter(|a| !a.is_empty()),
            category: row.get::<_, Option<String>>(9).unwrap_or(None),
            open_count: Some(row.get::<_, i64>(10).unwrap_or(0) as u64),
            last_opened: row.get::<_, Option<i64>>(11).unwrap_or(None),
            created_at: row.get::<_, Option<i64>>(12).unwrap_or(None),
            modified_at: row.get::<_, Option<i64>>(13).unwrap_or(None),
            notes: row.get::<_, Option<String>>(14).unwrap_or(None),
            is_pinned: Some(row.get::<_, i64>(15).unwrap_or(0) != 0),
            dir_size_calculated: Some(file_type != "directory"),
            is_reparse_point: Some(false),
        })
    })?;

    let mut files = Vec::new();
    for file_result in files_iter {
        match file_result {
            Ok(file) => files.push(file),
            Err(e) => println!("Error mapping file row: {}", e),
        }
    }

    println!("Successfully loaded {} files from database.", files.len());
    Ok(files)
}

pub fn check_paths_exist(paths: Vec<String>) -> Result<Vec<bool>, AppError> {
    let mut results = Vec::new();
    for path in paths {
        if let Some(app_id) = apps_folder_app_id(&path) {
            #[cfg(target_os = "windows")]
            results.push(apps_folder_item_exists(app_id));
            #[cfg(not(target_os = "windows"))]
            results.push(false);
            continue;
        }
        let abs_path = to_abs_path(&path).unwrap_or(path.clone());
        results.push(Path::new(&abs_path).exists());
    }
    Ok(results)
}

/// 批量取文件/目录图标，供资源管理器一次取当前可见项的图标（避免每个文件一次 IPC）。
///
/// - `icons`：入参 path -> `data:image/png;base64,...`；某个路径取不到图标时对应空串。
/// - `generic`：可跨文件复用的通用图标（目录、按扩展名的类型），键即后端缓存键。
///   前端拿到后按同规则直接命中，不用等每个文件各自的图标返回（否则每进一个目录
///   文件夹图标都要先显示占位符再替换，看起来就是闪一下）。
///
/// 同目录/同扩展名共用后端图标缓存，批量调用通常只触发一两次 Shell 调用。
pub fn get_file_icons(paths: Vec<String>, size: u32) -> Result<FileIcons, AppError> {
    let mut icons = std::collections::HashMap::with_capacity(paths.len());
    let mut generic = std::collections::HashMap::new();
    for path in paths {
        let file_path = Path::new(&path);
        let icon = get_file_icon(file_path, size).unwrap_or_default();
        // 只下发能复用的通用图标，且取到图标才有意义
        if !icon.is_empty() {
            if let Some(key) = shared_cache_key(file_path, size) {
                generic.insert(key, icon.clone());
            }
        }
        icons.insert(path, icon);
    }
    Ok(FileIcons { icons, generic })
}

pub fn get_file_info(path: String) -> Result<FileInfo, AppError> {
    #[cfg(target_os = "windows")]
    if let Some(app_id) = apps_folder_app_id(&path) {
        ensure_com_ready();
        let item = create_apps_folder_item(app_id)
            .map_err(|e| AppError::NotFound(format!("App not found: {} ({})", app_id, e)))?;
        return Ok(file_info_from_apps_folder_item(&item, app_id));
    }

    let abs_path = to_abs_path(&path)?;
    let original_p = Path::new(&abs_path);
    let original_name = original_p
        .file_name()
        .ok_or_else(|| AppError::NotFound("Invalid file name".into()))?
        .to_string_lossy()
        .to_string();

    let (target_path, shortcut_args) = resolve_shortcut(&abs_path);
    let is_shortcut = target_path != abs_path;
    let p = Path::new(&target_path);

    if !p.exists() {
        return Err(AppError::NotFound(format!(
            "File not found: {}",
            target_path
        )));
    }

    let metadata = fs::metadata(p)?;
    let name = p
        .file_name()
        .ok_or_else(|| AppError::NotFound("Invalid file name".into()))?
        .to_string_lossy()
        .to_string();

    let extension = p
        .extension()
        .map(|e| e.to_string_lossy().to_string())
        .unwrap_or_default();

    let icon = match get_file_icon(p, DEFAULT_ICON_SIZE) {
        Ok(icon) => icon,
        Err(e) => {
            println!("Failed to get icon: {}", e);
            String::new()
        }
    };

    let mut content = None;
    if metadata.is_file() && metadata.len() < 1024 * 1024 {
        let text_extensions = [
            "txt", "md", "json", "js", "ts", "html", "css", "py", "rs", "c", "cpp", "h", "hpp",
            "go", "sql", "yml", "yaml", "toml", "xml",
        ];
        if text_extensions.contains(&extension.to_lowercase().as_str()) {
            if let Ok(c) = fs::read_to_string(p) {
                content = Some(c);
            }
        }
    }

    let display_name_source = if is_shortcut { &original_name } else { &name };

    let display_name = if let Some(last_dot_idx) = display_name_source.rfind('.') {
        let ext = &display_name_source[last_dot_idx + 1..].to_lowercase();
        let common_extensions = [
            "exe", "lnk", "js", "ts", "html", "css", "py", "rs", "c", "cpp", "h", "hpp", "go",
            "sql", "yml", "yaml", "toml", "xml", "txt", "md", "json",
        ];
        if common_extensions.contains(&ext.as_str()) {
            display_name_source[..last_dot_idx].to_string()
        } else {
            display_name_source.clone()
        }
    } else {
        display_name_source.clone()
    };

    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    let modified_at = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(created_at);

    let is_reparse_point = metadata.file_type().is_symlink() || {
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::MetadataExt;
            (metadata.file_attributes() & 0x400) != 0 // FILE_ATTRIBUTE_REPARSE_POINT
        }
        #[cfg(not(target_os = "windows"))]
        {
            false
        }
    };

    Ok(FileInfo {
        id: String::new(),
        name,
        display_name,
        path: target_path,
        size: metadata.len(),
        r#type: extension,
        icon,
        content,
        args: shortcut_args,
        category: None,
        open_count: None,
        last_opened: None,
        created_at: Some(created_at),
        modified_at: Some(modified_at),
        notes: None,
        is_pinned: Some(false),
        dir_size_calculated: Some(metadata.is_file()),
        is_reparse_point: Some(is_reparse_point),
    })
}

/// 使用 ShellExecuteW 以管理员权限（runas 动词）启动可执行文件，触发 UAC 提权。
/// 用于启动那些清单中声明 requireAdministrator 的程序（CreateProcess 会返回 error 740）。
#[cfg(target_os = "windows")]
fn launch_exe_elevated(
    file: &str,
    dir: Option<&str>,
    args: Option<&str>,
) -> Result<(), AppError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let verb = to_wide("runas");
    let file_w = to_wide(file);
    let dir_w = dir.map(to_wide);
    let params_w = args.filter(|a| !a.trim().is_empty()).map(to_wide);

    let ret = unsafe {
        ShellExecuteW(
            HWND(0),
            PCWSTR(verb.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            params_w
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            dir_w
                .as_ref()
                .map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            SW_SHOWNORMAL,
        )
    };

    // ShellExecuteW 返回值 <= 32 表示失败（如用户在 UAC 对话框点了“否”会返回 SE_ERR_ACCESSDENIED）。
    let code = ret.0 as isize;
    if code <= 32 {
        return Err(AppError::Platform(format!(
            "提权启动失败 (ShellExecute code {})",
            code
        )));
    }
    Ok(())
}

pub fn open_path(path: String, args: Option<String>) -> Result<(), AppError> {
    let path = path.trim().to_string();
    if path.is_empty() {
        return Err(AppError::Other("path is empty".into()));
    }

    #[cfg(target_os = "windows")]
    if let Some(app_id) = apps_folder_app_id(&path) {
        // UWP/打包应用通过 AppsFolder 启动，不能当文件系统路径处理
        Command::new("explorer.exe")
            .arg(apps_folder_path(app_id))
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    let path = to_abs_path(&path)?;
    let p = Path::new(&path);
    if !p.exists() {
        return Err(AppError::NotFound(format!("path does not exist: {}", path)));
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let p = Path::new(&path);
        // 如果是可执行文件，设置工作目录为其所在文件夹并直接启动
        if p.is_file()
            && p.extension()
                .map_or(false, |ext| ext.to_string_lossy().to_lowercase() == "exe")
        {
            if let Some(parent) = p.parent() {
                let parent_str = parent.to_string_lossy().to_string();
                let args = args.filter(|a| !a.trim().is_empty());
                let mut command = Command::new(&path);
                command.current_dir(parent);
                // raw_arg 原样拼接命令行参数，避免二次解析破坏引号（如 "com.kuaishou.nebula"）
                if let Some(args) = &args {
                    command.raw_arg(args);
                }
                match command.spawn() {
                    Ok(_) => return Ok(()),
                    Err(e) => {
                        // error 740 = ERROR_ELEVATION_REQUIRED：目标程序要求管理员权限，
                        // CreateProcess 无法提权，回退到 ShellExecute 的 runas 动词触发 UAC。
                        if e.raw_os_error() == Some(740) {
                            return launch_exe_elevated(&path, Some(&parent_str), args.as_deref());
                        }
                        return Err(AppError::Platform(format!("Failed to launch exe: {}", e)));
                    }
                }
            }
        }

        // 其他情况（文件夹、文档等）使用 explorer.exe 打开
        Command::new("explorer.exe")
            .arg(&path)
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let _ = args;
        Command::new("open")
            .arg(&path)
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = args;
        Command::new("xdg-open")
            .arg(&path)
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }
}

pub fn open_file_location(path: String) -> Result<(), AppError> {
    let path = path.trim().to_string();
    if path.is_empty() {
        return Err(AppError::Other("path is empty".into()));
    }

    #[cfg(target_os = "windows")]
    if apps_folder_app_id(&path).is_some() {
        // UWP/打包应用不在文件系统中，打开 AppsFolder 作为位置
        Command::new("explorer.exe")
            .arg("shell:AppsFolder")
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    let path = to_abs_path(&path)?;
    let p = Path::new(&path);
    if !p.exists() {
        return Err(AppError::NotFound(format!("path does not exist: {}", path)));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("explorer.exe")
            .args(["/select,", &path])
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .args(["-R", &path])
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(parent) = p.parent() {
            Command::new("xdg-open")
                .arg(parent)
                .spawn()
                .map_err(|e| AppError::Platform(e.to_string()))?;
        } else {
            Command::new("xdg-open")
                .arg(&path)
                .spawn()
                .map_err(|e| AppError::Platform(e.to_string()))?;
        }
        return Ok(());
    }
}

pub fn open_with_dialog(path: String) -> Result<(), AppError> {
    let path = path.trim().to_string();
    if path.is_empty() {
        return Err(AppError::Other("path is empty".into()));
    }

    let path = to_abs_path(&path)?;
    let p = Path::new(&path);
    if !p.exists() {
        return Err(AppError::NotFound(format!("path does not exist: {}", path)));
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("rundll32.exe")
            .args(["shell32.dll,OpenAs_RunDLL", &path])
            .spawn()
            .map_err(|e| AppError::Platform(e.to_string()))?;
        return Ok(());
    }

    #[cfg(not(target_os = "windows"))]
    {
        return Err(AppError::Platform(
            "当前平台暂不支持【打开方式】对话框".into(),
        ));
    }
}

pub fn open_terminal(path: String) -> Result<(), AppError> {
    let path = path.trim().to_string();
    if path.is_empty() {
        return Err(AppError::Other("path is empty".into()));
    }

    let path = to_abs_path(&path)?;
    let (resolved_path, _) = resolve_shortcut(&path);
    let p = Path::new(&resolved_path);

    if !p.exists() {
        return Err(AppError::NotFound(format!(
            "path does not exist: {}",
            resolved_path
        )));
    }

    let target_dir = if p.is_dir() {
        p.to_path_buf()
    } else {
        p.parent()
            .ok_or_else(|| {
                AppError::NotFound(format!(
                    "cannot resolve parent directory: {}",
                    resolved_path
                ))
            })?
            .to_path_buf()
    };

    #[cfg(target_os = "windows")]
    {
        let target_str = target_dir.to_string_lossy();
        let escaped_path = target_str.replace('\'', "''");
        let ps_command = format!("Set-Location -LiteralPath '{}'", escaped_path);

        Command::new("cmd")
            .args([
                "/c",
                "start",
                "powershell",
                "-NoExit",
                "-Command",
                &ps_command,
            ])
            .current_dir(&target_dir)
            .spawn()
            .map_err(|e| AppError::Platform(format!("无法启动终端窗口: {}", e)))?;

        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .args(["-a", "Terminal", target_dir.to_string_lossy().as_ref()])
            .current_dir(&target_dir)
            .spawn()
            .map_err(|e| AppError::Platform(format!("无法启动终端: {}", e)))?;
        return Ok(());
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = target_dir.to_string_lossy().to_string();
        let candidates: [(&str, Vec<&str>); 4] = [
            ("x-terminal-emulator", vec!["--working-directory", &dir]),
            ("gnome-terminal", vec!["--working-directory", &dir]),
            ("konsole", vec!["--workdir", &dir]),
            ("xfce4-terminal", vec!["--working-directory", &dir]),
        ];

        for (cmd, args) in &candidates {
            if Command::new(cmd)
                .args(args)
                .current_dir(&target_dir)
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        return Err(AppError::Platform("未找到可用终端程序".into()));
    }
}

pub fn increment_open_count(app: &tauri::AppHandle, path: String) -> Result<(), AppError> {
    let conn = get_db_connection(app).map_err(|e| AppError::Database(e.to_string()))?;
    let path = path.trim().to_string();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // Increment in files table
    conn.execute(
        "UPDATE files SET open_count = open_count + 1, last_opened = ?2 WHERE path = ?1",
        params![path, now_ms],
    )
    .map_err(|e| AppError::Database(e.to_string()))?;

    // Increment in favorites table
    conn.execute(
        "UPDATE favorites SET open_count = open_count + 1, last_opened = ?2 WHERE path = ?1",
        params![path, now_ms],
    )
    .map_err(|e| AppError::Database(e.to_string()))?;

    Ok(())
}

pub fn delete_to_trash(path: String) -> Result<(), AppError> {
    let path = to_abs_path(&path)?;
    trash::delete(&path).map_err(|e| AppError::Other(format!("Failed to move to trash: {}", e)))?;
    Ok(())
}

pub fn copy_file_or_dir(src: String, dst_dir: String) -> Result<(), AppError> {
    let src_path = Path::new(&src);
    let dst_parent = Path::new(&dst_dir);

    if !src_path.exists() {
        return Err(AppError::NotFound(format!(
            "Source path does not exist: {}",
            src
        )));
    }

    if src_path.is_dir() {
        let mut options = fs_extra::dir::CopyOptions::new();
        options.overwrite = true;
        options.copy_inside = true;
        fs_extra::dir::copy(src_path, dst_parent, &options)
            .map_err(|e| AppError::Other(format!("Failed to copy directory: {}", e)))?;
    } else {
        let file_name = src_path
            .file_name()
            .ok_or_else(|| AppError::Other("Invalid source file name".into()))?;
        let dest_path = dst_parent.join(file_name);
        fs::copy(src_path, dest_path)
            .map_err(|e| AppError::Other(format!("Failed to copy file: {}", e)))?;
    }
    Ok(())
}

pub fn move_file_or_dir(src: String, dst_dir: String) -> Result<(), AppError> {
    let src_path = Path::new(&src);
    let dst_parent = Path::new(&dst_dir);

    if !src_path.exists() {
        return Err(AppError::NotFound(format!(
            "Source path does not exist: {}",
            src
        )));
    }

    let file_name = src_path
        .file_name()
        .ok_or_else(|| AppError::Other("Invalid source name".into()))?;
    let dest_path = dst_parent.join(file_name);

    // Try rename first (fastest, but fails across partitions)
    if fs::rename(src_path, &dest_path).is_ok() {
        return Ok(());
    }

    // Fallback to copy and delete if rename fails
    if src_path.is_dir() {
        let mut options = fs_extra::dir::CopyOptions::new();
        options.overwrite = true;
        options.copy_inside = true;
        fs_extra::dir::move_dir(src_path, dst_parent, &options)
            .map_err(|e| AppError::Other(format!("Failed to move directory: {}", e)))?;
    } else {
        let mut options = fs_extra::file::CopyOptions::new();
        options.overwrite = true;
        fs_extra::file::move_file(src_path, dest_path, &options)
            .map_err(|e| AppError::Other(format!("Failed to move file: {}", e)))?;
    }
    Ok(())
}

pub fn get_dir_size(path: &Path) -> u64 {
    let mut total_size = 0;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let metadata = entry.metadata().ok();
            if let Some(meta) = metadata {
                if meta.is_dir() {
                    total_size += get_dir_size(&entry.path());
                } else {
                    total_size += meta.len();
                }
            }
        }
    }
    total_size
}

pub fn calculate_dir_sizes(
    paths: Vec<String>,
) -> Result<std::collections::HashMap<String, u64>, AppError> {
    let mut results = std::collections::HashMap::new();
    for path_str in paths {
        let path = Path::new(&path_str);
        if path.is_dir() {
            let size = get_dir_size(path);
            results.insert(path_str, size);
        }
    }
    Ok(results)
}

pub fn calculate_dir_size_single(path: String) -> Result<u64, AppError> {
    let path_buf = Path::new(&path);
    if !path_buf.is_dir() {
        return Err(AppError::NotFound(format!("Not a directory: {}", path)));
    }
    Ok(get_dir_size(path_buf))
}

pub fn create_file(parent_dir: String, file_name: String) -> Result<String, AppError> {
    let parent = Path::new(&parent_dir);
    if !parent.is_dir() {
        return Err(AppError::NotFound(format!(
            "Parent directory does not exist: {}",
            parent_dir
        )));
    }

    let file_path = parent.join(&file_name);
    if file_path.exists() {
        return Err(AppError::Other(format!(
            "File already exists: {}",
            file_path.display()
        )));
    }

    fs::File::create(&file_path)
        .map_err(|e| AppError::Other(format!("Failed to create file: {}", e)))?;

    Ok(file_path.to_string_lossy().to_string())
}

pub fn create_folder(parent_dir: String, folder_name: String) -> Result<String, AppError> {
    let parent = Path::new(&parent_dir);
    if !parent.is_dir() {
        return Err(AppError::NotFound(format!(
            "Parent directory does not exist: {}",
            parent_dir
        )));
    }

    let folder_path = parent.join(&folder_name);
    if folder_path.exists() {
        return Err(AppError::Other(format!(
            "Folder already exists: {}",
            folder_path.display()
        )));
    }

    fs::create_dir(&folder_path)
        .map_err(|e| AppError::Other(format!("Failed to create folder: {}", e)))?;

    Ok(folder_path.to_string_lossy().to_string())
}

/// Windows 文件名中不允许出现的字符
const INVALID_NAME_CHARS: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

/// Windows 保留设备名（不区分大小写，含扩展名时同样无效）
const RESERVED_DEVICE_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// 校验重命名后的名称。纯函数，便于单测。
fn validate_new_name(name: &str) -> Result<(), AppError> {
    if name.is_empty() {
        return Err(AppError::Other("名称不能为空".into()));
    }

    if let Some(bad) = name
        .chars()
        .find(|c| INVALID_NAME_CHARS.contains(c) || (*c as u32) < 32)
    {
        return Err(AppError::Other(format!("名称不能包含字符「{}」", bad)));
    }

    // Windows 会静默丢弃结尾的点和空格，导致实际名称与输入不一致，直接拒绝
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(AppError::Other("名称不能以点或空格结尾".into()));
    }

    let stem = name.split('.').next().unwrap_or(name).to_uppercase();
    if RESERVED_DEVICE_NAMES.contains(&stem.as_str()) {
        return Err(AppError::Other(format!("「{}」是系统保留名称", stem)));
    }

    Ok(())
}

/// 重命名文件或文件夹（同目录内改名），返回新路径。
pub fn rename_path(path: String, new_name: String) -> Result<String, AppError> {
    let new_name = new_name.trim();
    validate_new_name(new_name)?;

    let src_path = Path::new(&path);
    if !src_path.exists() {
        return Err(AppError::NotFound(format!(
            "Path does not exist: {}",
            path
        )));
    }

    // 根目录（如 C:\）没有父目录，无法重命名
    let parent = src_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| AppError::Other("无法重命名该位置".into()))?;

    let dest_path = parent.join(new_name);
    let same_path = src_path
        .to_string_lossy()
        .eq_ignore_ascii_case(&dest_path.to_string_lossy());

    // 仅大小写不同时同名文件也会 exists()，允许这类改名
    if dest_path.exists() && !same_path {
        return Err(AppError::Other(format!("「{}」已存在", new_name)));
    }

    fs::rename(src_path, &dest_path)
        .map_err(|e| AppError::Other(format!("重命名失败: {}", e)))?;

    Ok(dest_path.to_string_lossy().to_string())
}

pub fn search_windows_index(query: String) -> Result<Vec<FileInfo>, AppError> {
    let mut results = Vec::new();

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;

        let escaped_query = query.replace('\'', "''");
        // 使用 PowerShell 通过 Search.CollatorDSO 查询 Windows Index
        // 限制只搜索 .exe 和 .lnk
        let sql = format!(
            "SELECT TOP 50 System.ItemNameDisplay, System.ItemPathDisplay, System.ItemUrl FROM SystemIndex WHERE SCOPE='file:' AND (System.FileExtension = '.exe' OR System.FileExtension = '.lnk') AND (System.ItemNameDisplay LIKE '%{}%' OR System.ItemPathDisplay LIKE '%{}%')",
            escaped_query, escaped_query
        );

        let ps_script = format!(
            "$conn = New-Object -ComObject ADODB.Connection; \
             $conn.Open(\"Provider=Search.CollatorDSO;Extended Properties='Application=Windows';\"); \
             $rs = New-Object -ComObject ADODB.Recordset; \
             $rs.Open(\"{}\", $conn); \
             if (!$rs.EOF) {{ \
                 while (!$rs.EOF) {{ \
                     $name = $rs.Fields.Item(\"System.ItemNameDisplay\").Value; \
                     $path = $rs.Fields.Item(\"System.ItemPathDisplay\").Value; \
                     if ($path) {{ Write-Output \"$name|$path\" }}; \
                     $rs.MoveNext(); \
                 }} \
             }}; \
             $rs.Close(); $conn.Close();",
            sql
        );

        let output = Command::new("powershell")
            .args(["-NoProfile", "-Command", &ps_script])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .output()?;

        if output.status.success() {
            let stdout = String::from_utf8_lossy(&output.stdout);
            for line in stdout.lines() {
                let parts: Vec<&str> = line.split('|').collect();
                if parts.len() >= 2 {
                    let path = parts[1].to_string();

                    // 获取文件信息
                    if let Ok(info) = get_file_info(path) {
                        results.push(info);
                    }
                }
            }
        }
    }

    Ok(results)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Favorite {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub sort_order: i32,
    pub open_count: i64,
}

pub fn add_favorite(app: &tauri::AppHandle, path: String, name: String) -> Result<Favorite, AppError> {
    let conn = get_db_connection(app).map_err(|e| AppError::Database(e))?;

    let name = if name.trim().is_empty() {
        Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Favorite".to_string())
    } else {
        name.trim().to_string()
    };

    let max_order: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM favorites",
            [],
            |row| row.get(0),
        )
        .unwrap_or(-1);

    conn.execute(
        "INSERT OR IGNORE INTO favorites (name, path, sort_order, open_count)
         SELECT ?1, ?2, ?3, COALESCE((SELECT open_count FROM files WHERE files.path = ?2), 0)",
        params![name, path, max_order + 1],
    )
    .map_err(|e| AppError::Database(e.to_string()))?;

    let id = conn.last_insert_rowid();

    let open_count: i64 = conn
        .query_row(
            "SELECT open_count FROM favorites WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap_or(0);

    Ok(Favorite {
        id,
        name,
        path,
        sort_order: max_order + 1,
        open_count,
    })
}

pub fn remove_favorite(app: &tauri::AppHandle, path: String) -> Result<(), AppError> {
    let conn = get_db_connection(app).map_err(|e| AppError::Database(e))?;
    conn.execute("DELETE FROM favorites WHERE path = ?1", params![path])
        .map_err(|e| AppError::Database(e.to_string()))?;
    Ok(())
}

pub fn get_favorites(app: &tauri::AppHandle) -> Result<Vec<Favorite>, AppError> {
    let conn = get_db_connection(app).map_err(|e| AppError::Database(e))?;
    let mut stmt = conn
        .prepare("SELECT id, name, path, sort_order, open_count FROM favorites ORDER BY open_count DESC")
        .map_err(|e| AppError::Database(e.to_string()))?;

    let favorites = stmt
        .query_map([], |row| {
            Ok(Favorite {
                id: row.get(0)?,
                name: row.get(1)?,
                path: row.get(2)?,
                sort_order: row.get(3)?,
                open_count: row.get(4)?,
            })
        })
        .map_err(|e| AppError::Database(e.to_string()))?
        .filter_map(|r| r.ok())
        .collect();

    Ok(favorites)
}

pub fn is_favorite(app: &tauri::AppHandle, path: String) -> Result<bool, AppError> {
    let conn = get_db_connection(app).map_err(|e| AppError::Database(e))?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM favorites WHERE path = ?1",
            params![path],
            |row| row.get(0),
        )
        .map_err(|e| AppError::Database(e.to_string()))?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oopslauncher_rename_test_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_check_paths_exist_handles_apps_folder_path() {
        assert!(!check_paths_exist(vec![
            "shell:AppsFolder\\NotExist_1234567890abc!App".to_string()
        ])
        .unwrap()[0]);
    }

    #[test]
    fn test_is_package_aumid_matches_uwp_and_packaged_apps() {
        assert!(is_package_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
        assert!(is_package_aumid("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"));
        assert!(is_package_aumid("windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"));
        assert!(!is_package_aumid("Chrome"));
        assert!(!is_package_aumid("Microsoft.AutoGenerated.{5E8FC15D-96C5-8C7D-B1AF-2757B67E4C6D}"));
        assert!(!is_package_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe!"));
        assert!(!is_package_aumid("Microsoft.WindowsCalculator_short!App"));
        assert!(!is_package_aumid("Microsoft.WindowsCalculator_8wekyb3d8bbwe"));
        assert!(!is_package_aumid("{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\cmd.exe"));
    }

    #[test]
    fn test_is_uninstall_entry_filters_uninstallers() {
        assert!(is_uninstall_entry("Uninstall nvm"));
        assert!(is_uninstall_entry("卸载微信输入法"));
        assert!(!is_uninstall_entry("计算器"));
        assert!(!is_uninstall_entry("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"));
    }

    #[test]
    fn test_validate_new_name_accepts_common_names() {
        assert!(validate_new_name("报告 v2.txt").is_ok());
        assert!(validate_new_name("folder.name").is_ok());
        assert!(validate_new_name("新建文件夹 (2)").is_ok());
    }

    #[test]
    fn test_validate_new_name_rejects_invalid() {
        assert!(validate_new_name("").is_err());
        assert!(validate_new_name("a/b.txt").is_err());
        assert!(validate_new_name("a\\b.txt").is_err());
        assert!(validate_new_name("a:b.txt").is_err());
        assert!(validate_new_name("a?b.txt").is_err());
        assert!(validate_new_name("trailing.").is_err());
        assert!(validate_new_name("trailing ").is_err());
        assert!(validate_new_name("con.txt").is_err());
        assert!(validate_new_name("COM1").is_err());
    }

    #[cfg(target_os = "windows")]
    fn create_test_shortcut(lnk: &Path, target: &Path, args: &str) {
        use windows::core::{ComInterface, HSTRING, PCWSTR};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            shell_link
                .SetPath(PCWSTR(
                    HSTRING::from(target.to_string_lossy().as_ref()).as_ptr(),
                ))
                .unwrap();
            shell_link
                .SetArguments(PCWSTR(HSTRING::from(args).as_ptr()))
                .unwrap();
            let persist_file: IPersistFile = shell_link.cast().unwrap();
            persist_file
                .Save(
                    PCWSTR(HSTRING::from(lnk.to_string_lossy().as_ref()).as_ptr()),
                    true,
                )
                .unwrap();
            CoUninitialize();
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_scan_keeps_same_target_with_different_args() {
        let dir = unique_temp_dir("scan_args");
        let target = std::env::current_exe().unwrap();
        create_test_shortcut(
            &dir.join("store.lnk"),
            &target,
            "--from \"2\" --launch-proc-name \"AndrowsStore.exe\"",
        );
        create_test_shortcut(
            &dir.join("app.lnk"),
            &target,
            "--from \"2\" --launch-pkg-name \"com.kuaishou.nebula\"",
        );

        let mut results = Vec::new();
        let mut seen_paths = std::collections::HashSet::new();
        scan_dir_recursive(&dir, &mut results, &mut seen_paths).unwrap();

        assert_eq!(results.len(), 2, "两个不同参数的快捷方式都应保留");
        assert!(results
            .iter()
            .any(|f| f.args.as_deref() == Some("--from \"2\" --launch-proc-name \"AndrowsStore.exe\"")));
        assert!(results.iter().any(|f| f.args.as_deref()
            == Some("--from \"2\" --launch-pkg-name \"com.kuaishou.nebula\"")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_open_path_passes_arguments_to_executable() {
        let dir = unique_temp_dir("launch_args");
        let marker = dir.join("marker.txt");
        let comspec = std::env::var("COMSPEC")
            .unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_string());
        let args = format!("/c echo launched> \"{}\"", marker.display());

        open_path(comspec, Some(args)).unwrap();

        let mut content = String::new();
        for _ in 0..100 {
            if let Ok(value) = fs::read_to_string(&marker) {
                content = value;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(content.trim(), "launched");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_rename_path_renames_file_and_returns_new_path() {
        let dir = unique_temp_dir("file");
        let src = dir.join("old.txt");
        fs::write(&src, b"hello").unwrap();

        let new_path = rename_path(src.to_string_lossy().to_string(), "new.txt".into()).unwrap();

        assert!(!src.exists());
        assert_eq!(fs::read_to_string(&new_path).unwrap(), "hello");
        assert_eq!(Path::new(&new_path).file_name().unwrap(), "new.txt");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_rename_path_rejects_existing_target_and_missing_source() {
        let dir = unique_temp_dir("conflict");
        let src = dir.join("a.txt");
        let occupied = dir.join("b.txt");
        fs::write(&src, b"a").unwrap();
        fs::write(&occupied, b"b").unwrap();

        assert!(rename_path(src.to_string_lossy().to_string(), "b.txt".into()).is_err());
        assert!(rename_path(src.to_string_lossy().to_string(), "bad/name.txt".into()).is_err());
        assert!(rename_path(
            dir.join("missing.txt").to_string_lossy().to_string(),
            "x.txt".into()
        )
        .is_err());
        // 失败后原文件仍在
        assert!(src.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}