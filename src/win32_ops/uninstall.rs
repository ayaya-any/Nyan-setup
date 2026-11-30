use super::process::terminate_running_target_processes;
use super::registry_clean::clean_all_application_registry_residue;
use super::shell::{expand_env_strings, get_known_folder_path, quote_windows_arg, to_wide};
use crate::package::{
    extract_pure_stub_bytes, UninstallReceipt, UNINSTALL_DATA_FILE, UNINSTALL_EXE_FILE,
};
use std::fs;
use std::path::{Component, Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::UI::Shell::ShellExecuteW;

/// Metadata for registering an application under Windows Uninstall registry keys.
pub struct UninstallEntry<'a> {
    pub app_id: &'a str,
    pub app_name: &'a str,
    pub app_version: &'a str,
    pub publisher: &'a str,
    pub install_dir: &'a Path,
    pub main_exe_path: &'a Path,
    pub uninstaller_exe_path: &'a Path,
    pub estimated_size_kb: u32,
}

/// Register the application under `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<app_id>`.
pub fn register_uninstall_entry(entry: &UninstallEntry<'_>) -> Result<(), String> {
    let subkey = format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
        entry.app_id
    );
    let subkey_w = to_wide(&subkey);

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        if status.is_err() {
            return Err(format!("无法创建卸载注册表项: {:?}", status));
        }

        let set_sz = |name: &str, val: &str| {
            let name_w = to_wide(name);
            let val_w = to_wide(val);
            let bytes = std::slice::from_raw_parts(
                val_w.as_ptr() as *const u8,
                val_w.len() * std::mem::size_of::<u16>(),
            );
            let _ = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_SZ, Some(bytes));
        };

        let set_dword = |name: &str, val: u32| {
            let name_w = to_wide(name);
            let bytes = val.to_le_bytes();
            let _ = RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), 0, REG_DWORD, Some(&bytes));
        };

        let unins_exe_str = entry.uninstaller_exe_path.to_string_lossy();
        let install_dir_str = entry.install_dir.to_string_lossy();
        let uninstall_cmd = format!(
            "{} --uninstall {}",
            quote_windows_arg(&unins_exe_str),
            quote_windows_arg(&install_dir_str)
        );
        let quiet_uninstall_cmd = format!("{} --quiet", uninstall_cmd);

        set_sz("DisplayName", entry.app_name);
        set_sz("DisplayVersion", entry.app_version);
        set_sz("Publisher", entry.publisher);
        set_sz("InstallLocation", &install_dir_str);
        set_sz("DisplayIcon", &entry.main_exe_path.to_string_lossy());
        set_sz("UninstallString", &uninstall_cmd);
        set_sz("QuietUninstallString", &quiet_uninstall_cmd);
        set_dword("EstimatedSize", entry.estimated_size_kb.max(1));
        set_dword("NoModify", 1);
        set_dword("NoRepair", 1);

        let _ = RegCloseKey(hkey);
    }

    Ok(())
}

/// Information about a previously installed version of the application detected on the system.
#[derive(Debug, Clone)]
pub struct ExistingInstallInfo {
    pub installed_version: String,
    pub install_location: PathBuf,
}

fn query_reg_sz(hkey: HKEY, value_name: &str) -> Option<String> {
    let name_w = to_wide(value_name);
    let mut buf = vec![0u16; 512];
    let mut byte_len = (buf.len() * 2) as u32;
    unsafe {
        if RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
        .is_ok()
        {
            let u16_len = (byte_len as usize / 2).min(buf.len());
            let slice = &buf[..u16_len];
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            let s = String::from_utf16_lossy(&slice[..end]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

/// Detect whether `app_id` is already installed on the machine (via Registry or `unins000.dat` in `candidate_dir`).
pub fn detect_existing_installation(
    app_id: &str,
    candidate_dir: &Path,
) -> Option<ExistingInstallInfo> {
    // 1. Check `unins000.dat` in `candidate_dir` first
    let dat_in_candidate = candidate_dir.join(UNINSTALL_DATA_FILE);
    if dat_in_candidate.exists() {
        if let Ok(bytes) = fs::read(&dat_in_candidate) {
            if let Ok(receipt) = serde_json::from_slice::<UninstallReceipt>(&bytes) {
                if receipt.app_id == app_id || app_id.is_empty() {
                    return Some(ExistingInstallInfo {
                        installed_version: receipt.app_version,
                        install_location: candidate_dir.to_path_buf(),
                    });
                }
            }
        }
    }

    // 2. Check HKCU Uninstall registry entry for `app_id`
    if !app_id.is_empty() {
        let subkey = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
            app_id
        );
        let subkey_w = to_wide(&subkey);
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
            {
                let loc_opt = query_reg_sz(hkey, "InstallLocation");
                let ver_opt = query_reg_sz(hkey, "DisplayVersion");
                let _ = RegCloseKey(hkey);

                if let Some(loc_str) = loc_opt {
                    let loc_path = PathBuf::from(&loc_str);
                    if loc_path.exists() {
                        return Some(ExistingInstallInfo {
                            installed_version: ver_opt.unwrap_or_else(|| "未知版本".to_string()),
                            install_location: loc_path,
                        });
                    }
                }
            }
        }
    }

    None
}

/// Remove the uninstall registry key for `app_id`.
pub fn remove_uninstall_entry(app_id: &str) {
    let dummy_receipt = UninstallReceipt {
        app_id: app_id.to_string(),
        app_name: app_id.to_string(),
        app_version: String::new(),
        publisher: String::new(),
        install_dir: String::new(),
        installed_files: Vec::new(),
        desktop_shortcut: None,
        start_menu_shortcut: None,
        registry_key_created: true,
        services: Vec::new(),
    };
    let _ = clean_all_application_registry_residue(&dummy_receipt);
}

/// Write `unins000.exe` (pure stub) and `unins000.dat` (receipt JSON) into `install_dir`.
pub fn write_uninstaller_files(
    current_installer_exe: &Path,
    install_dir: &Path,
    receipt: &UninstallReceipt,
) -> Result<PathBuf, String> {
    let stub_bytes = extract_pure_stub_bytes(current_installer_exe)
        .map_err(|e| format!("提取卸载程序二进制失败: {}", e))?;

    let unins_exe = install_dir.join(UNINSTALL_EXE_FILE);
    fs::write(&unins_exe, &stub_bytes)
        .map_err(|e| format!("写入卸载程序 {} 失败: {}", unins_exe.display(), e))?;

    let unins_dat = install_dir.join(UNINSTALL_DATA_FILE);
    let json =
        serde_json::to_vec_pretty(receipt).map_err(|e| format!("序列化卸载清单失败: {}", e))?;
    fs::write(&unins_dat, json)
        .map_err(|e| format!("写入卸载清单 {} 失败: {}", unins_dat.display(), e))?;

    Ok(unins_exe)
}

/// Recursively clean all empty subdirectories under `dir` (bottom-up traversal).
pub fn clean_empty_subdirectories(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                clean_empty_subdirectories(&path);
                let _ = fs::remove_dir(&path);
            }
        }
    }
}

/// Lexically normalize a Windows path (resolving `.` and `..`, stripping `\\?\`, lowercasing)
/// without requiring the target to exist on disk.
fn normalize_windows_path(path: &Path) -> Option<(String, Vec<String>)> {
    let raw = path.to_string_lossy().replace('/', "\\");
    let stripped = raw.trim().trim_start_matches("\\\\?\\");
    let p = Path::new(stripped);

    let mut drive: Option<String> = None;
    let mut has_root = false;
    let mut segments: Vec<String> = Vec::new();

    for comp in p.components() {
        match comp {
            Component::Prefix(pref) => {
                drive = Some(pref.as_os_str().to_string_lossy().to_ascii_lowercase());
            }
            Component::RootDir => {
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop()?;
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().to_lowercase();
                if !s.is_empty() {
                    segments.push(s);
                }
            }
        }
    }

    let drive_str = drive?;
    if !has_root {
        return None;
    }

    let full = if segments.is_empty() {
        format!("{}\\", drive_str)
    } else {
        format!("{}\\{}", drive_str, segments.join("\\"))
    };
    Some((full, segments))
}

/// Well-known Windows OS, hardware vendor, or shared top-level category folder names
/// that must never be treated as a dedicated single-application folder at `<Drive>:\<Name>`.
fn is_reserved_top_level_dir(seg_lower: &str) -> bool {
    matches!(
        seg_lower,
        "windows"
            | "program files"
            | "program files (x86)"
            | "programdata"
            | "users"
            | "documents and settings"
            | "perflogs"
            | "recovery"
            | "system volume information"
            | "$recycle.bin"
            | "boot"
            | "efi"
            | "msocache"
            | "temp"
            | "tmp"
            | "inetpub"
            | "drivers"
            | "intel"
            | "amd"
            | "nvidia"
            | "games"
            | "programs"
            | "tools"
    )
}

/// Verify if `path` is a safe dedicated application folder (never a drive root, Windows system
/// subtree, reserved OS/shared top-level directory, or well-known user profile root).
/// Dedicated single-level application folders such as `D:\MyApp` are allowed.
pub fn is_safe_application_folder(path: &Path) -> bool {
    // Reject any path containing `..` parent traversal segments outright.
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }

    let Some((norm, segments)) = normalize_windows_path(path) else {
        return false;
    };

    // Never allow a drive root (`C:\`, `D:\`, ...).
    if segments.is_empty() {
        return false;
    }

    // Never allow any path inside a `Windows` root tree (e.g. `C:\Windows\System32`, `D:\Windows\...`).
    if segments.first().map(|s| s.as_str()) == Some("windows") {
        return false;
    }

    // Block reserved OS / system / shared category top-level directories on any drive
    // (e.g. `D:\Program Files`, `C:\Users`, `C:\Games`, `D:\Tools`), while allowing
    // dedicated single-level app folders such as `D:\Nyan Studio App` or `C:\MyApp`.
    if segments.len() == 1 && is_reserved_top_level_dir(&segments[0]) {
        return false;
    }

    // Block exact matches against OS environment roots regardless of drive letter.
    for env_var in [
        "SYSTEMROOT",
        "WINDIR",
        "PROGRAMFILES",
        "PROGRAMFILES(X86)",
        "PROGRAMDATA",
        "PUBLIC",
        "TEMP",
        "TMP",
    ] {
        if let Ok(val) = std::env::var(env_var) {
            if let Some((env_norm, _)) = normalize_windows_path(Path::new(&val)) {
                if norm == env_norm {
                    return false;
                }
                if matches!(env_var, "SYSTEMROOT" | "WINDIR")
                    && norm.starts_with(&format!("{}\\", env_norm))
                {
                    return false;
                }
            }
        }
    }

    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        if let Some((up_norm, _)) = normalize_windows_path(Path::new(&userprofile)) {
            if norm == up_norm {
                return false;
            }
            let user_roots = [
                format!("{}\\desktop", up_norm),
                format!("{}\\documents", up_norm),
                format!("{}\\downloads", up_norm),
                format!("{}\\pictures", up_norm),
                format!("{}\\music", up_norm),
                format!("{}\\videos", up_norm),
                format!("{}\\onedrive", up_norm),
                format!("{}\\appdata", up_norm),
                format!("{}\\appdata\\local", up_norm),
                format!("{}\\appdata\\locallow", up_norm),
                format!("{}\\appdata\\roaming", up_norm),
                format!("{}\\appdata\\local\\programs", up_norm),
            ];
            if user_roots.contains(&norm) {
                return false;
            }
        }
    }

    true
}

fn is_safe_shortcut_to_remove(shortcut_path: &Path, is_desktop: bool) -> bool {
    if shortcut_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let is_lnk = shortcut_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false);
    if !is_lnk {
        return false;
    }
    let Some((sc_norm, _)) = normalize_windows_path(shortcut_path) else {
        return false;
    };
    if let Some(known_dir) = get_known_folder_path(is_desktop) {
        if let Some((dir_norm, _)) = normalize_windows_path(&known_dir) {
            return sc_norm.starts_with(&format!("{}\\", dir_norm));
        }
    }
    true
}

/// Perform uninstallation based on `UninstallReceipt`.
pub fn execute_uninstall_steps(receipt: &UninstallReceipt) -> Vec<String> {
    let mut logs = Vec::new();
    let install_dir = PathBuf::from(&receipt.install_dir);
    let safe_install_dir = is_safe_application_folder(&install_dir);

    if safe_install_dir {
        // 0.a Stop and delete any associated Windows Services (auto-discovered in `install_dir` + explicit `receipt.services`)
        let svc_logs = super::service::stop_and_delete_application_services(
            &install_dir,
            &receipt.installed_files,
            &receipt.services,
        );
        for l in svc_logs {
            logs.push(l);
        }

        // 0.b Terminate any running application processes in `install_dir` so `.exe`/`.dll` files are not locked
        let exe_files: Vec<String> = receipt
            .installed_files
            .iter()
            .filter(|f| f.to_ascii_lowercase().ends_with(".exe"))
            .cloned()
            .collect();
        let killed_logs = terminate_running_target_processes(&install_dir, &exe_files);
        for l in killed_logs {
            logs.push(l);
        }

        // 1. Delete installed files & directories (strictly validated against unsafe root & path traversal)
        for rel in receipt.installed_files.iter().rev() {
            let Ok(clean_rel) = crate::package::sanitize_relative_path(rel) else {
                logs.push(format!("已跳过不安全的卸载清单路径: {}", rel));
                continue;
            };
            let target = install_dir.join(&clean_rel);
            if target.exists() {
                if target.is_dir() {
                    let _ = fs::remove_dir(&target);
                } else if fs::remove_file(&target).is_ok() {
                    logs.push(format!("已移除文件: {}", rel));
                }
            }
            // Try removing empty parent subdirectories
            if let Some(parent) = target.parent() {
                if parent != install_dir {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
        // Clean any empty nested subdirectories left behind
        clean_empty_subdirectories(&install_dir);
    } else {
        logs.push(format!(
            "已跳过不安全的安装根目录清理: {}",
            receipt.install_dir
        ));
    }

    // 2. Delete shortcuts & Start Menu application folder
    if let Some(ref desk) = receipt.desktop_shortcut {
        let p = PathBuf::from(desk);
        if is_safe_shortcut_to_remove(&p, true) && p.exists() && fs::remove_file(&p).is_ok() {
            logs.push(format!("已清理桌面快捷方式: {}", p.display()));
        }
    }
    if let Some(ref menu) = receipt.start_menu_shortcut {
        let p = PathBuf::from(menu);
        if is_safe_shortcut_to_remove(&p, false) {
            if p.exists() && fs::remove_file(&p).is_ok() {
                logs.push(format!("已清理开始菜单快捷方式: {}", p.display()));
            }
            if let Some(parent) = p.parent() {
                if let Some(prog_dir) = get_known_folder_path(false) {
                    let is_dedicated_subfolder = match (
                        normalize_windows_path(parent),
                        normalize_windows_path(&prog_dir),
                    ) {
                        (Some((parent_norm, _)), Some((prog_norm, _))) => {
                            parent_norm != prog_norm
                                && parent_norm.starts_with(&format!("{}\\", prog_norm))
                        }
                        _ => false,
                    };
                    if is_dedicated_subfolder {
                        // Only remove lingering `.lnk` files in this dedicated app folder; never delete arbitrary files.
                        if let Ok(entries) = fs::read_dir(parent) {
                            for entry in entries.flatten() {
                                let ep = entry.path();
                                let is_lnk = ep
                                    .extension()
                                    .and_then(|e| e.to_str())
                                    .map(|e| e.eq_ignore_ascii_case("lnk"))
                                    .unwrap_or(false);
                                if ep.is_file() && is_lnk {
                                    let _ = fs::remove_file(&ep);
                                }
                            }
                        }
                        if fs::remove_dir(parent).is_ok() {
                            logs.push(format!("已清理开始菜单程序组目录: {}", parent.display()));
                        }
                    }
                } else {
                    let _ = fs::remove_dir(parent);
                }
            }
        }
    }

    // 3. Deep Registry Cleanup (Uninstall keys, App Paths, HKCU Software, MuiCache, UFH\SHC, AppCompatFlags, Explorer, Start Tiles, Notifications, etc.)
    let reg_logs = clean_all_application_registry_residue(receipt);
    for r_log in reg_logs {
        logs.push(r_log);
    }

    // 4. Delete unins000.dat
    if safe_install_dir {
        let dat_path = install_dir.join(UNINSTALL_DATA_FILE);
        if dat_path.exists() {
            let _ = fs::remove_file(&dat_path);
        }
    }

    logs.push("卸载清理操作已完成。".to_string());
    logs
}

/// Build the `cmd.exe` command-line arguments for delayed self-deletion, or return `None` if
/// either path contains characters (`"`, `%`, or control chars) that could alter `cmd.exe` parsing.
pub(crate) fn build_self_delete_cmd_args(unins_exe: &Path, install_dir: &Path) -> Option<String> {
    let unins_str = unins_exe.to_string_lossy();
    let dir_str = install_dir.to_string_lossy();

    // Reject quotes, control chars, and `%` (cmd.exe still expands `%VAR%` inside double quotes).
    let is_cmd_safe = |s: &str| !s.chars().any(|c| c == '"' || c == '%' || c.is_control());
    if !is_cmd_safe(&unins_str) || !is_cmd_safe(&dir_str) {
        return None;
    }

    let rmdir_part = if is_safe_application_folder(install_dir) {
        format!(" & rmdir \"{}\" 2>nul", dir_str)
    } else {
        String::new()
    };

    // Parenthesize the FOR loop so `& rmdir` runs once AFTER the retry loop finishes,
    // instead of being parsed as part of the FOR `do` body.
    Some(format!(
        "/V:OFF /C (for /L %i in (1,1,10) do @(if exist \"{}\" (del /F /Q \"{}\" 2>nul & if exist \"{}\" ping 127.0.0.1 -n 2 >nul))){}",
        unins_str, unins_str, unins_str, rmdir_part
    ))
}

/// Schedule self-deletion of `unins000.exe` and (only if empty) `install_dir` after the uninstaller exits.
/// Never runs `rmdir /S /Q` so untracked user data inside `install_dir` is never destroyed.
pub fn schedule_self_delete(unins_exe: &Path, install_dir: &Path) {
    let unins_str = unins_exe.to_string_lossy();

    // Register a reboot-time deletion fallback for `unins000.exe` in case AV/OS locks delay removal
    // or the path contains `%` / unsafe cmd.exe characters.
    let unins_w = to_wide(&unins_str);
    unsafe {
        let _ = MoveFileExW(
            PCWSTR(unins_w.as_ptr()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        );
    }

    let Some(cmd_args) = build_self_delete_cmd_args(unins_exe, install_dir) else {
        return;
    };

    let cmd_exe = std::env::var("ComSpec")
        .ok()
        .filter(|p| Path::new(p).is_file())
        .unwrap_or_else(|| expand_env_strings("%SystemRoot%\\System32\\cmd.exe"));

    let op_w = to_wide("open");
    let file_w = to_wide(&cmd_exe);
    let args_w = to_wide(&cmd_args);
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            PCWSTR(op_w.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(args_w.as_ptr()),
            PCWSTR::null(),
            windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
        );
    }
}
