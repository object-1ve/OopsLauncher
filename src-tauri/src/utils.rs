use std::env;
use std::path::{Path, PathBuf};

#[cfg(target_os = "windows")]
use windows::{
    core::{HSTRING, PCWSTR, ComInterface},
    Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, IPersistFile, STGM},
    Win32::UI::Shell::{FOLDERID_AppsFolder, IShellItem, IShellLinkW, SHCreateItemInKnownFolder, ShellLink},
    Win32::Foundation::MAX_PATH,
};

/// 开始菜单 AppsFolder 中 UWP/打包应用的路径前缀。
/// 这类应用没有文件系统路径，启动、取图标和存在性检查都要走 Shell AppsFolder。
pub const APPS_FOLDER_PREFIX: &str = "shell:AppsFolder\\";

/// 若 `path` 是 `shell:AppsFolder\<AUMID>` 形式，返回其中的 AUMID。
pub fn apps_folder_app_id(path: &str) -> Option<&str> {
    let path = path.trim();
    let prefix = APPS_FOLDER_PREFIX;
    if path.get(..prefix.len())?.eq_ignore_ascii_case(prefix) {
        let app_id = &path[prefix.len()..];
        if !app_id.is_empty() {
            return Some(app_id);
        }
    }
    None
}

/// 拼接 AppsFolder 路径。
pub fn apps_folder_path(app_id: &str) -> String {
    format!("{}{}", APPS_FOLDER_PREFIX, app_id)
}

/// 每个线程只初始化一次 COM（STA）。不调用 CoUninitialize：Shell 图标/AppsFolder
/// 等调用可能在同一线程反复发生，保持套间存活更稳妥。
#[cfg(target_os = "windows")]
pub fn ensure_com_ready() {
    use std::cell::Cell;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};

    thread_local! {
        static COM_READY: Cell<bool> = const { Cell::new(false) };
    }

    COM_READY.with(|ready| {
        if !ready.get() {
            // 线程已按其它模式初始化（返回 RPC_E_CHANGED_MODE）也无妨，Shell API 在 STA/MTA 下都可用
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            ready.set(true);
        }
    });
}

/// 创建 AppsFolder 下指定 AUMID 的 Shell 项。调用前需确保当前线程已初始化 COM。
#[cfg(target_os = "windows")]
pub fn create_apps_folder_item(app_id: &str) -> windows::core::Result<IShellItem> {
    let h_app = HSTRING::from(app_id);
    unsafe { SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, 0, PCWSTR(h_app.as_ptr())) }
}

/// 判断 AppsFolder 中是否仍存在该 AUMID 对应的应用。
#[cfg(target_os = "windows")]
pub fn apps_folder_item_exists(app_id: &str) -> bool {
    ensure_com_ready();
    create_apps_folder_item(app_id).is_ok()
}

/// 解析 .lnk，返回 (目标路径, 命令行参数)。
///
/// 不是快捷方式、解析失败或目标不存在时原样返回 `path`，参数为 `None`。
pub fn resolve_shortcut(path: &str) -> (String, Option<String>) {
    #[cfg(target_os = "windows")]
    {
        if path.to_lowercase().ends_with(".lnk") {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let result = (|| -> windows::core::Result<(String, Option<String>)> {
                    let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                    let persist_file: IPersistFile = shell_link.cast()?;
                    let h_path = HSTRING::from(path);
                    persist_file.Load(PCWSTR(h_path.as_ptr()), STGM(0))?;

                    let mut buffer = [0u16; MAX_PATH as usize];
                    shell_link.GetPath(&mut buffer, std::ptr::null_mut(), 0)?;
                    let target = String::from_utf16_lossy(&buffer);
                    let target = target.trim_matches(char::from(0)).to_string();

                    let mut args_buffer = [0u16; 4096];
                    shell_link.GetArguments(&mut args_buffer)?;
                    let args = String::from_utf16_lossy(&args_buffer);
                    let args = args.trim_matches(char::from(0)).to_string();

                    Ok((target, if args.is_empty() { None } else { Some(args) }))
                })();
                CoUninitialize();
                if let Ok((target, args)) = result {
                    if !target.is_empty() && Path::new(&target).exists() {
                        return (target, args);
                    }
                }
            }
        }
    }
    (path.to_string(), None)
}

pub fn to_abs_path(path: &str) -> Result<String, String> {
    let path = path.trim();
    let p = Path::new(path);
    if path.is_empty() {
        return env::current_dir()
            .map(|d| d.to_string_lossy().to_string())
            .map_err(|e| format!("current_dir error: {}", e));
    }
    let abs: PathBuf = if p.is_absolute() {
        p.to_path_buf()
    } else {
        env::current_dir()
            .map_err(|e| e.to_string())?
            .join(p)
    };

    let abs = abs.canonicalize().unwrap_or(abs);
    
    // 在Windows上移除 \\?\ 前缀
    #[cfg(target_os = "windows")]
    let abs_str = {
        let s = abs.to_string_lossy().to_string();
        if s.starts_with(r"\\?\") {
            s[4..].to_string()
        } else {
            s
        }
    };

    #[cfg(not(target_os = "windows"))]
    let abs_str = abs.to_string_lossy().to_string();

    Ok(abs_str)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_to_abs_path_absolute() {
        #[cfg(target_os = "windows")]
        let path = "C:\\";
        #[cfg(not(target_os = "windows"))]
        let path = "/tmp";
        let result = to_abs_path(path);
        assert!(result.is_ok(), "to_abs_path('{}') should not error: {:?}", path, result.err());
        let p = result.unwrap();
        assert!(!p.is_empty(), "path should not be empty");
    }

    #[test]
    fn test_to_abs_path_trim_whitespace() {
        #[cfg(target_os = "windows")]
        let input = "  C:\\  ";
        #[cfg(not(target_os = "windows"))]
        let input = "  /tmp  ";
        let result = to_abs_path(input);
        assert!(result.is_ok(), "to_abs_path('{}') should not error: {:?}", input, result.err());
    }

    #[test]
    fn test_to_abs_path_empty() {
        let result = to_abs_path("");
        assert!(result.is_ok(), "to_abs_path('') should not error: {:?}", result.err());
    }

    #[test]
    fn test_apps_folder_app_id_parses_prefix_case_insensitively() {
        assert_eq!(
            apps_folder_app_id("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
            Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        );
        assert_eq!(
            apps_folder_app_id("  SHELL:APPSFOLDER\\Foo_1234567890abc!Bar  "),
            Some("Foo_1234567890abc!Bar")
        );
        assert_eq!(apps_folder_app_id("shell:AppsFolder\\"), None);
        assert_eq!(apps_folder_app_id("C:\\Windows\\System32\\notepad.exe"), None);
        assert_eq!(apps_folder_app_id("shell:AppsFolder"), None);
    }

    #[test]
    fn test_to_abs_path_dot() {
        let result = to_abs_path(".");
        assert!(result.is_ok(), "to_abs_path('.') should not error: {:?}", result.err());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn test_resolve_shortcut_preserves_arguments() {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        let dir = std::env::temp_dir().join(format!(
            "oopslauncher_shortcut_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lnk_path = dir.join("test.lnk");
        let target = std::env::current_exe().unwrap();
        let args = "--from \"2\" --launch-pkg-name \"com.kuaishou.nebula\"";

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let shell_link: IShellLinkW =
                CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            shell_link
                .SetPath(PCWSTR(HSTRING::from(target.to_string_lossy().as_ref()).as_ptr()))
                .unwrap();
            shell_link
                .SetArguments(PCWSTR(HSTRING::from(args).as_ptr()))
                .unwrap();
            let persist_file: IPersistFile = shell_link.cast().unwrap();
            persist_file
                .Save(
                    PCWSTR(HSTRING::from(lnk_path.to_string_lossy().as_ref()).as_ptr()),
                    true,
                )
                .unwrap();
            CoUninitialize();
        }

        let (resolved_target, resolved_args) =
            resolve_shortcut(lnk_path.to_string_lossy().as_ref());
        assert_eq!(resolved_target, target.to_string_lossy());
        assert_eq!(resolved_args.as_deref(), Some(args));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
