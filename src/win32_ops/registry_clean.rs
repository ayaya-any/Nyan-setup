use super::shell::{get_known_folder_path, to_wide};
use crate::package::UninstallReceipt;
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteKeyW, RegDeleteTreeW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WOW64_32KEY, KEY_WOW64_64KEY, KEY_WRITE, REG_SAM_FLAGS,
};

pub(crate) fn bytes_to_u16_vec(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .collect()
}

/// Decode a UTF-16LE registry byte slice into a Rust `String`, stopping at the first NUL terminator.
pub(crate) fn decode_reg_utf16(bytes: &[u8]) -> String {
    let u16s = bytes_to_u16_vec(bytes);
    let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
    String::from_utf16_lossy(&u16s[..end])
}

/// Check if `haystack_lower` contains `path_lower` at a path boundary (so `c:\app` won't match
/// `c:\appdata`, `c:\app.bak`, or `"c:\app other\..."`).
pub(crate) fn contains_path_with_boundary(haystack_lower: &str, path_lower: &str) -> bool {
    if path_lower.is_empty() {
        return false;
    }
    let bytes = haystack_lower.as_bytes();
    let starts_with_sep = path_lower.starts_with('\\') || path_lower.starts_with('/');
    let mut start = 0usize;
    while let Some(rel) = haystack_lower[start..].find(path_lower) {
        let pos = start + rel;
        let end = pos + path_lower.len();
        let before_ok = pos == 0
            || starts_with_sep
            || !haystack_lower[..pos]
                .chars()
                .next_back()
                .is_some_and(char::is_alphanumeric);
        let quoted_start = pos > 0 && matches!(bytes[pos - 1], b'"' | b'\'');
        let after_ok = if end == bytes.len() {
            true
        } else {
            match bytes[end] {
                b'\\' | b'/' | b'"' | b'\'' | b';' | b',' | b')' | b'%' | b'|' | b'\0' => true,
                b' ' if !quoted_start => {
                    let rest = &bytes[end..];
                    matches!(
                        rest.iter().copied().find(|&b| b != b' ' && b != b'\t'),
                        None | Some(b'-') | Some(b'/')
                    )
                }
                _ => false,
            }
        };
        if before_ok && after_ok {
            return true;
        }
        let step = haystack_lower[pos..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        start = pos + step;
    }
    false
}

/// Common runtime/tool executable names that must never be deleted globally by bare basename alone.
fn is_generic_exe_basename(exe_lower: &str) -> bool {
    matches!(
        exe_lower,
        "app.exe"
            | "main.exe"
            | "setup.exe"
            | "install.exe"
            | "installer.exe"
            | "uninstall.exe"
            | "unins000.exe"
            | "updater.exe"
            | "update.exe"
            | "helper.exe"
            | "launcher.exe"
            | "service.exe"
            | "worker.exe"
            | "python.exe"
            | "pythonw.exe"
            | "node.exe"
            | "java.exe"
            | "javaw.exe"
            | "ffmpeg.exe"
            | "ffprobe.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "curl.exe"
            | "git.exe"
            | "crashpad_handler.exe"
            | "nssm.exe"
    )
}

fn is_protected_software_key(name_lower: &str) -> bool {
    name_lower.len() < 3
        || matches!(
            name_lower,
            "microsoft"
                | "windows"
                | "windows nt"
                | "classes"
                | "policies"
                | "clients"
                | "registeredapplications"
                | "wow6432node"
                | "app"
                | "tools"
                | "test"
                | "system"
        )
}

fn query_default_or_path_value(hkey: HKEY, val_name: Option<&str>) -> Option<String> {
    let name_w = val_name.map(to_wide);
    let name_ptr = name_w
        .as_ref()
        .map(|w| PCWSTR(w.as_ptr()))
        .unwrap_or(PCWSTR::null());
    let mut buf = vec![0u8; 1024];
    let mut len = buf.len() as u32;
    let mut status = unsafe {
        RegQueryValueExW(
            hkey,
            name_ptr,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
    };
    if status == ERROR_MORE_DATA && len > 0 && len <= 1024 * 1024 {
        buf.resize(len as usize, 0);
        status = unsafe {
            RegQueryValueExW(
                hkey,
                name_ptr,
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut len),
            )
        };
    }
    if status.is_ok() && len >= 2 {
        let s = decode_reg_utf16(&buf[..(len as usize).min(buf.len())]);
        if !s.trim().is_empty() {
            return Some(s);
        }
    }
    None
}

fn key_references_install_dir(
    root: HKEY,
    key_path: &str,
    install_dir_norm: &str,
    wow64_view: REG_SAM_FLAGS,
) -> bool {
    if install_dir_norm.is_empty() {
        return false;
    }
    let key_w = to_wide(key_path);
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(key_w.as_ptr()),
            0,
            KEY_READ | wow64_view,
            &mut hkey,
        )
    }
    .is_err()
    {
        return false;
    }
    let mut matched = false;
    for val in [None, Some("Path")] {
        if let Some(s) = query_default_or_path_value(hkey, val) {
            let norm = s.replace('/', "\\").to_lowercase();
            if contains_path_with_boundary(&norm, install_dir_norm) {
                matched = true;
                break;
            }
        }
    }
    if !matched {
        let cmd_sub_w = to_wide("shell\\open\\command");
        let mut h_cmd = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                hkey,
                PCWSTR(cmd_sub_w.as_ptr()),
                0,
                KEY_READ | wow64_view,
                &mut h_cmd,
            )
        }
        .is_ok()
        {
            if let Some(s) = query_default_or_path_value(h_cmd, None) {
                let norm = s.replace('/', "\\").to_lowercase();
                if contains_path_with_boundary(&norm, install_dir_norm) {
                    matched = true;
                }
            }
            unsafe {
                let _ = RegCloseKey(h_cmd);
            }
        }
    }
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    matched
}

fn clean_matching_values_in_key(
    root: HKEY,
    key_path: &str,
    matcher: impl Fn(&str, &[u8]) -> bool,
) -> usize {
    let path_w = to_wide(key_path);
    let mut hkey = HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(path_w.as_ptr()),
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return 0;
    }

    let mut to_delete = Vec::new();
    let mut index = 0u32;
    let mut name_buf = vec![0u16; 1024];
    let mut data_buf = vec![0u8; 4096];
    loop {
        let mut name_len = name_buf.len() as u32;
        let mut val_type = 0u32;
        let mut data_len = data_buf.len() as u32;

        let mut status = unsafe {
            RegEnumValueW(
                hkey,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                Some(&mut val_type),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };

        if status == ERROR_MORE_DATA {
            let data_too_small = (data_len as usize) > data_buf.len();
            if data_too_small && data_len <= 16 * 1024 * 1024 {
                data_buf.resize(data_len as usize, 0);
            }
            if (!data_too_small || (name_len as usize) >= name_buf.len()) && name_buf.len() < 16384
            {
                name_buf.resize(16384, 0);
            }
            name_len = name_buf.len() as u32;
            data_len = data_buf.len() as u32;
            status = unsafe {
                RegEnumValueW(
                    hkey,
                    index,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut val_type),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
        }

        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if status.is_err() {
            // Skip unexpectedly oversized/unreadable single entries instead of aborting the whole key scan.
            index += 1;
            continue;
        }

        let name_str =
            String::from_utf16_lossy(&name_buf[..(name_len as usize).min(name_buf.len())]);
        let data_slice = &data_buf[..(data_len as usize).min(data_buf.len())];

        if matcher(&name_str, data_slice) {
            to_delete.push(name_str);
        }

        index += 1;
    }

    let mut count = 0usize;
    for del_name in to_delete {
        let del_w = to_wide(&del_name);
        unsafe {
            if RegDeleteValueW(hkey, PCWSTR(del_w.as_ptr())).is_ok() {
                count += 1;
            }
        }
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    count
}

fn clean_matching_subkeys_in_key(
    root: HKEY,
    key_path: &str,
    matcher: impl Fn(&str) -> bool,
) -> usize {
    let path_w = to_wide(key_path);
    let mut hkey = HKEY::default();
    let open_res = unsafe {
        RegOpenKeyExW(
            root,
            PCWSTR(path_w.as_ptr()),
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return 0;
    }

    let mut to_delete = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = vec![0u16; 512];
        let mut name_len = name_buf.len() as u32;

        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };

        if status.is_err() {
            break;
        }

        let name_str = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if matcher(&name_str) {
            to_delete.push(name_str);
        }
        index += 1;
    }

    let count = to_delete.len();
    for sub in to_delete {
        let sub_w = to_wide(&sub);
        unsafe {
            let _ = RegDeleteTreeW(hkey, PCWSTR(sub_w.as_ptr()));
            let _ = RegDeleteKeyW(hkey, PCWSTR(sub_w.as_ptr()));
        }
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    count
}

/// Recursively scan and clean subtrees under Start Menu `TileProperties` (e.g. KnownFolder GUIDs or drive trees).
fn clean_matching_recursive_subkeys(
    current_key_path: &str,
    app_id: &str,
    app_name: &str,
    install_dir_norm: &str,
    excluded_dirs: &[&str],
    depth: usize,
) -> usize {
    if depth > 10 {
        return 0;
    }

    let path_w = to_wide(current_key_path);
    let mut hkey = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(path_w.as_ptr()),
            0,
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
        .is_err()
        {
            return 0;
        }
    }

    let mut subkeys = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 512];
        let mut name_len = name_buf.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                hkey,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status.is_err() {
            break;
        }
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        subkeys.push(name);
        index += 1;
    }

    unsafe {
        let _ = RegCloseKey(hkey);
    }

    let mut deleted = 0;
    for sub in subkeys {
        let lower = sub.to_lowercase();
        let sub_full_path = format!("{}\\{}", current_key_path, sub);

        let is_excluded = excluded_dirs.iter().any(|&e| e == lower);
        let sub_full_lower = sub_full_path.to_lowercase();
        let dir_ends_ok = !install_dir_norm.is_empty()
            && sub_full_lower.ends_with(install_dir_norm)
            && sub_full_lower
                .len()
                .checked_sub(install_dir_norm.len())
                .map(|prefix_len| {
                    prefix_len == 0
                        || matches!(sub_full_lower.as_bytes()[prefix_len - 1], b'\\' | b'~')
                })
                .unwrap_or(false);
        let matches_app = !is_excluded
            && ((!app_name.is_empty() && app_name.len() >= 3 && lower == app_name.to_lowercase())
                || (!app_id.is_empty() && app_id.len() >= 3 && lower == app_id.to_lowercase())
                || dir_ends_ok);

        if matches_app {
            let full_w = to_wide(&sub_full_path);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(full_w.as_ptr()));
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(full_w.as_ptr()));
            }
            deleted += 1;
        } else {
            deleted += clean_matching_recursive_subkeys(
                &sub_full_path,
                app_id,
                app_name,
                install_dir_norm,
                excluded_dirs,
                depth + 1,
            );
        }
    }

    deleted
}

/// Clean Windows Audio PolicyConfig (`PropertyStore`) registry keys matching the application.
pub(crate) fn clean_audio_policy_config(install_dir_norm: &str, exe_names: &[String]) -> usize {
    if install_dir_norm.is_empty() && exe_names.is_empty() {
        return 0;
    }
    // Device paths inside Audio PolicyConfig look like `\Device\HarddiskVolume1\Users\...\App\Foo.exe`.
    // Strip the drive letter prefix (`c:`) from `install_dir_norm` so volume-relative matching works too.
    let dir_without_drive = install_dir_norm
        .find(':')
        .map(|pos| &install_dir_norm[pos + 1..])
        .unwrap_or(install_dir_norm);
    let safe_exe_names: Vec<&str> = exe_names
        .iter()
        .map(String::as_str)
        .filter(|e| !is_generic_exe_basename(e))
        .collect();

    let base_path =
        "Software\\Microsoft\\Internet Explorer\\LowRegistry\\Audio\\PolicyConfig\\PropertyStore";
    let base_w = to_wide(base_path);
    let mut h_base = HKEY::default();
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(base_w.as_ptr()),
            0,
            KEY_READ | KEY_WRITE,
            &mut h_base,
        )
        .is_err()
        {
            return 0;
        }
    }

    let mut to_delete = Vec::new();
    let mut index = 0u32;
    let mut val_name_buf = vec![0u16; 512];
    let mut data_buf = vec![0u8; 2048];
    loop {
        let mut name_buf = [0u16; 512];
        let mut name_len = name_buf.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                h_base,
                index,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status.is_err() {
            break;
        }
        let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let sub_w = to_wide(&sub_name);

        unsafe {
            let mut h_sub = HKEY::default();
            if RegOpenKeyExW(h_base, PCWSTR(sub_w.as_ptr()), 0, KEY_READ, &mut h_sub).is_ok() {
                let mut v_idx = 0u32;
                let mut matches = false;
                loop {
                    let mut val_name_len = val_name_buf.len() as u32;
                    let mut val_type = 0u32;
                    let mut data_len = data_buf.len() as u32;

                    let mut v_stat = RegEnumValueW(
                        h_sub,
                        v_idx,
                        PWSTR(val_name_buf.as_mut_ptr()),
                        &mut val_name_len,
                        None,
                        Some(&mut val_type),
                        Some(data_buf.as_mut_ptr()),
                        Some(&mut data_len),
                    );
                    if v_stat == ERROR_MORE_DATA {
                        let data_too_small = (data_len as usize) > data_buf.len();
                        if data_too_small && data_len <= 1024 * 1024 {
                            data_buf.resize(data_len as usize, 0);
                        }
                        if (!data_too_small || (val_name_len as usize) >= val_name_buf.len())
                            && val_name_buf.len() < 16384
                        {
                            val_name_buf.resize(16384, 0);
                        }
                        val_name_len = val_name_buf.len() as u32;
                        data_len = data_buf.len() as u32;
                        v_stat = RegEnumValueW(
                            h_sub,
                            v_idx,
                            PWSTR(val_name_buf.as_mut_ptr()),
                            &mut val_name_len,
                            None,
                            Some(&mut val_type),
                            Some(data_buf.as_mut_ptr()),
                            Some(&mut data_len),
                        );
                    }
                    if v_stat == ERROR_NO_MORE_ITEMS {
                        break;
                    }
                    if v_stat.is_err() {
                        v_idx += 1;
                        continue;
                    }

                    let data_str =
                        decode_reg_utf16(&data_buf[..(data_len as usize).min(data_buf.len())])
                            .to_lowercase();
                    let dir_matched = (!install_dir_norm.is_empty()
                        && contains_path_with_boundary(&data_str, install_dir_norm))
                        || (!dir_without_drive.is_empty()
                            && contains_path_with_boundary(&data_str, dir_without_drive));
                    let exe_matched = dir_matched
                        || (install_dir_norm.is_empty()
                            && safe_exe_names
                                .iter()
                                .any(|e| contains_path_with_boundary(&data_str, e)));
                    if dir_matched || exe_matched {
                        matches = true;
                        break;
                    }
                    v_idx += 1;
                }
                let _ = RegCloseKey(h_sub);
                if matches {
                    to_delete.push(sub_name);
                }
            }
        }
        index += 1;
    }

    let count = to_delete.len();
    for sub in to_delete {
        let sub_w = to_wide(&sub);
        unsafe {
            let _ = RegDeleteTreeW(h_base, PCWSTR(sub_w.as_ptr()));
            let _ = RegDeleteKeyW(h_base, PCWSTR(sub_w.as_ptr()));
        }
    }

    unsafe {
        let _ = RegCloseKey(h_base);
    }
    count
}

/// Helper to clean Start Menu TileProperties registry keys for Win32 apps and UWP packages.
fn clean_start_menu_tile_properties(
    receipt: &UninstallReceipt,
    app_id: &str,
    app_name: &str,
    install_dir_norm: &str,
) -> usize {
    let mut total_cleaned = 0;
    let base_key_str = "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties";

    // 1. Target drive-based nested paths (e.g. W~C:\Users\admin\AppData\Local\Programs\Nyan Studio App)
    let mut targets_to_delete = Vec::new();

    let clean_install_dir = receipt
        .install_dir
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string();

    if !install_dir_norm.is_empty() && !clean_install_dir.is_empty() {
        if let Some(colon_pos) = clean_install_dir.find(':') {
            let drive = &clean_install_dir[..colon_pos + 1];
            let rest = clean_install_dir[colon_pos + 1..].trim_start_matches('\\');
            targets_to_delete.push(format!("{}\\W~{}\\{}", base_key_str, drive, rest));
        } else {
            targets_to_delete.push(format!("{}\\W~{}", base_key_str, clean_install_dir));
        }

        for file in &receipt.installed_files {
            if file.to_ascii_lowercase().ends_with(".exe") {
                let full_exe = Path::new(&clean_install_dir).join(file);
                let exe_str = full_exe.to_string_lossy().replace('/', "\\");
                if let Some(colon_pos) = exe_str.find(':') {
                    let drive = &exe_str[..colon_pos + 1];
                    let rest = exe_str[colon_pos + 1..].trim_start_matches('\\');
                    targets_to_delete.push(format!("{}\\W~{}\\{}", base_key_str, drive, rest));
                }
            }
        }
    }

    // Check start menu shortcut if recorded in receipt
    if let Some(ref menu_sc) = receipt.start_menu_shortcut {
        let sc_clean = menu_sc.replace('/', "\\");
        if let Some(colon_pos) = sc_clean.find(':') {
            let drive = &sc_clean[..colon_pos + 1];
            let rest = sc_clean[colon_pos + 1..].trim_start_matches('\\');
            targets_to_delete.push(format!("{}\\W~{}\\{}", base_key_str, drive, rest));
        }
        if let Some(parent) = Path::new(&sc_clean).parent() {
            // Only remove the parent TileProperties entry when it is a dedicated app subfolder
            // strictly inside Start Menu\Programs (never Start Menu\Programs itself).
            let is_dedicated_subfolder = get_known_folder_path(false)
                .map(|prog_dir| parent != prog_dir && parent.starts_with(&prog_dir))
                .unwrap_or(false);
            if is_dedicated_subfolder {
                let p_str = parent.to_string_lossy().replace('/', "\\");
                if let Some(colon_pos) = p_str.find(':') {
                    let drive = &p_str[..colon_pos + 1];
                    let rest = p_str[colon_pos + 1..].trim_start_matches('\\');
                    targets_to_delete.push(format!("{}\\W~{}\\{}", base_key_str, drive, rest));
                }
            }
        }
    }

    // Direct AUMID / AppId / AppName entries under TileProperties
    if !app_id.is_empty() {
        targets_to_delete.push(format!("{}\\W~{}", base_key_str, app_id));
        targets_to_delete.push(format!("{}\\P~{}", base_key_str, app_id));
    }
    if !app_name.is_empty() && app_name != app_id {
        targets_to_delete.push(format!("{}\\W~{}", base_key_str, app_name));
        targets_to_delete.push(format!("{}\\P~{}", base_key_str, app_name));
    }

    // Delete all targeted keys
    for target in targets_to_delete {
        let target_w = to_wide(&target);
        unsafe {
            let mut h_check = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(target_w.as_ptr()),
                0,
                KEY_READ,
                &mut h_check,
            )
            .is_ok()
            {
                let _ = RegCloseKey(h_check);
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(target_w.as_ptr()));
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(target_w.as_ptr()));
                total_cleaned += 1;
            }
        }
    }

    // 2. Scan KnownFolder GUID keys and subtrees under TileProperties (e.g. W~{GUID}\AppName)
    let base_w = to_wide(base_key_str);
    let mut h_base = HKEY::default();
    let opened_base = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(base_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_base,
        )
        .is_ok()
    };

    if opened_base {
        let mut top_subkeys = Vec::new();
        let mut index = 0u32;
        loop {
            let mut name_buf = [0u16; 512];
            let mut name_len = name_buf.len() as u32;
            let status = unsafe {
                RegEnumKeyExW(
                    h_base,
                    index,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if status.is_err() {
                break;
            }
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            top_subkeys.push(name);
            index += 1;
        }
        unsafe {
            let _ = RegCloseKey(h_base);
        }

        let excluded_dirs = [
            "users",
            "appdata",
            "local",
            "locallow",
            "roaming",
            "programs",
            "program files",
            "program files (x86)",
            "windows",
            "system32",
            "syswow64",
            "microsoft",
            "start menu",
        ];

        for top in top_subkeys {
            if top.starts_with("W~{")
                || (top.starts_with("W~") && top.len() >= 4 && top.as_bytes()[3] == b':')
            {
                let full_top_path = format!("{}\\{}", base_key_str, top);
                total_cleaned += clean_matching_recursive_subkeys(
                    &full_top_path,
                    app_id,
                    app_name,
                    install_dir_norm,
                    &excluded_dirs,
                    0,
                );
            }
        }
    }

    total_cleaned
}

/// Comprehensive deep cleaning of all registry entries associated with the application.
pub fn clean_all_application_registry_residue(receipt: &UninstallReceipt) -> Vec<String> {
    let mut logs = Vec::new();
    let app_id = receipt.app_id.trim();
    let app_name = receipt.app_name.trim();
    let publisher = receipt.publisher.trim();
    let install_dir_norm =
        if super::uninstall::is_safe_application_folder(Path::new(&receipt.install_dir)) {
            receipt
                .install_dir
                .to_lowercase()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_string()
        } else {
            String::new()
        };

    let hives = [(HKEY_CURRENT_USER, "HKCU"), (HKEY_LOCAL_MACHINE, "HKLM")];
    let access_views = [
        KEY_WRITE | KEY_READ,
        KEY_WRITE | KEY_READ | KEY_WOW64_64KEY,
        KEY_WRITE | KEY_READ | KEY_WOW64_32KEY,
    ];

    // 1. Uninstall registry keys (HKCU & HKLM, 64-bit & 32-bit views)
    let mut targets = Vec::new();
    if !app_id.is_empty() {
        targets.push(app_id.to_string());
    }
    if !app_name.is_empty() && app_name != app_id {
        targets.push(app_name.to_string());
    }

    let uninstall_base = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall";
    let uninstall_base_w = to_wide(uninstall_base);
    let mut uninstall_deleted = 0usize;

    for (root, _hive_name) in hives {
        for access in access_views {
            unsafe {
                let mut h_base = HKEY::default();
                if RegOpenKeyExW(
                    root,
                    PCWSTR(uninstall_base_w.as_ptr()),
                    0,
                    access,
                    &mut h_base,
                )
                .is_ok()
                {
                    for target in &targets {
                        let target_w = to_wide(target);
                        let tree_ok = RegDeleteTreeW(h_base, PCWSTR(target_w.as_ptr())).is_ok();
                        let key_ok = RegDeleteKeyW(h_base, PCWSTR(target_w.as_ptr())).is_ok();
                        if tree_ok || key_ok {
                            uninstall_deleted += 1;
                        }
                    }
                    let _ = RegCloseKey(h_base);
                }
            }
        }
    }
    if uninstall_deleted > 0 {
        logs.push(format!(
            "已彻底移除 Windows 应用卸载项 (Uninstall\\{})",
            app_id
        ));
    }

    // 2. App Paths (HKCU & HKLM) — only delete entries confirmed to reference `install_dir`
    if !install_dir_norm.is_empty() {
        for exe_rel in receipt
            .installed_files
            .iter()
            .filter(|f| f.to_lowercase().ends_with(".exe"))
        {
            if let Some(file_name) = Path::new(exe_rel).file_name().and_then(|f| f.to_str()) {
                let app_paths_base = "Software\\Microsoft\\Windows\\CurrentVersion\\App Paths";
                let full_entry = format!("{}\\{}", app_paths_base, file_name);
                let app_paths_base_w = to_wide(app_paths_base);
                let file_name_w = to_wide(file_name);
                let wow64_views = [REG_SAM_FLAGS(0), KEY_WOW64_64KEY, KEY_WOW64_32KEY];
                for (root, _) in hives {
                    for wow64 in wow64_views {
                        if !key_references_install_dir(root, &full_entry, &install_dir_norm, wow64)
                        {
                            continue;
                        }
                        unsafe {
                            let mut h_paths = HKEY::default();
                            if RegOpenKeyExW(
                                root,
                                PCWSTR(app_paths_base_w.as_ptr()),
                                0,
                                KEY_WRITE | KEY_READ | wow64,
                                &mut h_paths,
                            )
                            .is_ok()
                            {
                                let _ = RegDeleteTreeW(h_paths, PCWSTR(file_name_w.as_ptr()));
                                let _ = RegDeleteKeyW(h_paths, PCWSTR(file_name_w.as_ptr()));
                                let _ = RegCloseKey(h_paths);
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. User configuration keys under HKCU\Software & HKLM\Software
    let app_name_lower = app_name.to_lowercase();
    let app_id_lower = app_id.to_lowercase();
    let publisher_lower = publisher.to_lowercase();
    if !is_protected_software_key(&app_name_lower) {
        let soft_w = to_wide("Software");
        let mut vendor_deleted = 0usize;
        for (root, _) in hives {
            unsafe {
                let mut h_soft = HKEY::default();
                if RegOpenKeyExW(
                    root,
                    PCWSTR(soft_w.as_ptr()),
                    0,
                    KEY_READ | KEY_WRITE,
                    &mut h_soft,
                )
                .is_ok()
                {
                    if !is_protected_software_key(&publisher_lower) {
                        let pub_w = to_wide(publisher);
                        let mut h_pub = HKEY::default();
                        if RegOpenKeyExW(
                            h_soft,
                            PCWSTR(pub_w.as_ptr()),
                            0,
                            KEY_READ | KEY_WRITE,
                            &mut h_pub,
                        )
                        .is_ok()
                        {
                            let app_w = to_wide(app_name);
                            let t = RegDeleteTreeW(h_pub, PCWSTR(app_w.as_ptr())).is_ok();
                            let k = RegDeleteKeyW(h_pub, PCWSTR(app_w.as_ptr())).is_ok();
                            if t || k {
                                vendor_deleted += 1;
                            }
                            let _ = RegCloseKey(h_pub);
                        }
                        // Only deletes publisher key if it is now empty.
                        let _ = RegDeleteKeyW(h_soft, PCWSTR(pub_w.as_ptr()));
                    }
                    let app_w = to_wide(app_name);
                    if RegDeleteTreeW(h_soft, PCWSTR(app_w.as_ptr())).is_ok()
                        || RegDeleteKeyW(h_soft, PCWSTR(app_w.as_ptr())).is_ok()
                    {
                        vendor_deleted += 1;
                    }
                    if !is_protected_software_key(&app_id_lower) && app_id != app_name {
                        let id_w = to_wide(app_id);
                        if RegDeleteTreeW(h_soft, PCWSTR(id_w.as_ptr())).is_ok()
                            || RegDeleteKeyW(h_soft, PCWSTR(id_w.as_ptr())).is_ok()
                        {
                            vendor_deleted += 1;
                        }
                    }
                    let _ = RegCloseKey(h_soft);
                }
            }
        }
        if vendor_deleted > 0 {
            logs.push("已清理用户与厂商配置项 (Software\\Publisher\\App)".to_string());
        }
    }

    // 4. Windows Shell MuiCache
    if !install_dir_norm.is_empty() {
        let mui_count = clean_matching_values_in_key(
            HKEY_CURRENT_USER,
            "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\MuiCache",
            |name, _| {
                let lower = name.replace('/', "\\").to_lowercase();
                contains_path_with_boundary(&lower, &install_dir_norm)
            },
        );
        if mui_count > 0 {
            logs.push(format!(
                "已清理 Windows MuiCache 资源缓存 ({} 条)",
                mui_count
            ));
        }
    }

    // 5. Windows Shell Shortcut History (`UFH\SHC`)
    if !install_dir_norm.is_empty() {
        let shc_count = clean_matching_values_in_key(
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\Windows\\CurrentVersion\\UFH\\SHC",
            |name, data| {
                let lower_name = name.replace('/', "\\").to_lowercase();
                let data_str = decode_reg_utf16(data).replace('/', "\\").to_lowercase();
                contains_path_with_boundary(&lower_name, &install_dir_norm)
                    || contains_path_with_boundary(&data_str, &install_dir_norm)
            },
        );
        if shc_count > 0 {
            logs.push(format!(
                "已清理开始菜单快捷方式运行历史 (UFH\\SHC, {} 条)",
                shc_count
            ));
        }
    }

    // 6. AppCompatFlags Compatibility Assistant Store & Persisted
    if !install_dir_norm.is_empty() {
        let mut compat_count = 0;
        for sub in ["Store", "Persisted"] {
            compat_count += clean_matching_values_in_key(
                HKEY_CURRENT_USER,
                &format!(
                    "Software\\Microsoft\\Windows NT\\CurrentVersion\\AppCompatFlags\\Compatibility Assistant\\{}",
                    sub
                ),
                |name, _| {
                    let lower = name.replace('/', "\\").to_lowercase();
                    contains_path_with_boundary(&lower, &install_dir_norm)
                },
            );
        }
        if compat_count > 0 {
            logs.push(format!(
                "已清理应用程序兼容性助手缓存 (AppCompatFlags, {} 条)",
                compat_count
            ));
        }
    }

    // 7. Explorer FeatureUsage
    if !install_dir_norm.is_empty() {
        let feat_base = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FeatureUsage";
        let feat_w = to_wide(feat_base);
        let mut feat_count = 0;
        unsafe {
            let mut h_feat = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(feat_w.as_ptr()),
                0,
                KEY_READ,
                &mut h_feat,
            )
            .is_ok()
            {
                let mut feat_subs = Vec::new();
                let mut idx = 0u32;
                loop {
                    let mut name_buf = [0u16; 256];
                    let mut name_len = name_buf.len() as u32;
                    let stat = RegEnumKeyExW(
                        h_feat,
                        idx,
                        PWSTR(name_buf.as_mut_ptr()),
                        &mut name_len,
                        None,
                        PWSTR::null(),
                        None,
                        None,
                    );
                    if stat.is_err() {
                        break;
                    }
                    feat_subs.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
                    idx += 1;
                }
                let _ = RegCloseKey(h_feat);

                for sub in feat_subs {
                    feat_count += clean_matching_values_in_key(
                        HKEY_CURRENT_USER,
                        &format!("{}\\{}", feat_base, sub),
                        |name, _| {
                            let lower = name.replace('/', "\\").to_lowercase();
                            contains_path_with_boundary(&lower, &install_dir_norm)
                        },
                    );
                }
            }
        }
        if feat_count > 0 {
            logs.push(format!(
                "已清理系统运行与切换记录 (FeatureUsage, {} 条)",
                feat_count
            ));
        }
    }

    // 8. Start Menu TileProperties
    let tile_count = clean_start_menu_tile_properties(receipt, app_id, app_name, &install_dir_norm);
    if tile_count > 0 {
        logs.push(format!(
            "已清理开始菜单磁贴属性项 (TileProperties, {} 处)",
            tile_count
        ));
    }

    // 9. Startup Run and RunOnce entries (HKCU & HKLM)
    let mut run_count = 0;
    for (root, _) in hives {
        for run_key in ["Run", "RunOnce"] {
            run_count += clean_matching_values_in_key(
                root,
                &format!("Software\\Microsoft\\Windows\\CurrentVersion\\{}", run_key),
                |name, data| {
                    let lower_name = name.to_lowercase();
                    let data_str = decode_reg_utf16(data).replace('/', "\\").to_lowercase();
                    (!app_name_lower.is_empty() && lower_name == app_name_lower)
                        || (!app_id_lower.is_empty() && lower_name == app_id_lower)
                        || (!install_dir_norm.is_empty()
                            && contains_path_with_boundary(&data_str, &install_dir_norm))
                },
            );
        }
    }
    if run_count > 0 {
        logs.push(format!(
            "已清理自启动注册项 (Run/RunOnce, {} 条)",
            run_count
        ));
    }

    // 10. StartupApproved entries (HKCU & HKLM)
    let mut startup_appr_count = 0;
    for (root, _) in hives {
        for sub in ["Run", "Run32", "StartupFolder"] {
            startup_appr_count += clean_matching_values_in_key(
                root,
                &format!(
                    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\{}",
                    sub
                ),
                |name, data| {
                    let lower_name = name.replace('/', "\\").to_lowercase();
                    let data_str = decode_reg_utf16(data).replace('/', "\\").to_lowercase();
                    (!app_name_lower.is_empty() && lower_name == app_name_lower)
                        || (!app_id_lower.is_empty() && lower_name == app_id_lower)
                        || (!install_dir_norm.is_empty()
                            && (contains_path_with_boundary(&lower_name, &install_dir_norm)
                                || contains_path_with_boundary(&data_str, &install_dir_norm)))
                },
            );
        }
    }
    if startup_appr_count > 0 {
        logs.push(format!(
            "已清理启动任务状态项 (StartupApproved, {} 条)",
            startup_appr_count
        ));
    }

    // 11. AppCompatFlags Layers
    if !install_dir_norm.is_empty() {
        for (root, _) in hives {
            clean_matching_values_in_key(
                root,
                "Software\\Microsoft\\Windows NT\\CurrentVersion\\AppCompatFlags\\Layers",
                |name, _| {
                    let lower = name.replace('/', "\\").to_lowercase();
                    contains_path_with_boundary(&lower, &install_dir_norm)
                },
            );
        }
    }

    // 12. Notification Toast Settings
    if !app_id_lower.is_empty() || app_name_lower.len() >= 4 || !install_dir_norm.is_empty() {
        let mut notif_count = 0;
        for (root, _) in hives {
            notif_count += clean_matching_subkeys_in_key(
                root,
                "Software\\Microsoft\\Windows\\CurrentVersion\\Notifications\\Settings",
                |sub| {
                    let lower = sub.replace('/', "\\").to_lowercase();
                    (!app_id_lower.is_empty() && lower == app_id_lower)
                        || (app_name_lower.len() >= 4 && lower == app_name_lower)
                        || (!install_dir_norm.is_empty()
                            && contains_path_with_boundary(&lower, &install_dir_norm))
                },
            );
        }
        if notif_count > 0 {
            logs.push(format!("已清理系统通知设置项 ({} 条)", notif_count));
        }
    }

    // 13. Classes Applications entries — only remove entries referencing `install_dir`
    if !install_dir_norm.is_empty() {
        for exe_rel in receipt
            .installed_files
            .iter()
            .filter(|f| f.to_lowercase().ends_with(".exe"))
        {
            if let Some(file_name) = Path::new(exe_rel).file_name().and_then(|f| f.to_str()) {
                let class_app = format!("Software\\Classes\\Applications\\{}", file_name);
                let class_app_w = to_wide(&class_app);
                for (root, _) in hives {
                    if !key_references_install_dir(
                        root,
                        &class_app,
                        &install_dir_norm,
                        REG_SAM_FLAGS(0),
                    ) {
                        continue;
                    }
                    unsafe {
                        let _ = RegDeleteTreeW(root, PCWSTR(class_app_w.as_ptr()));
                        let _ = RegDeleteKeyW(root, PCWSTR(class_app_w.as_ptr()));
                    }
                }
            }
        }
    }

    // 14. Windows Audio PolicyConfig (PropertyStore)
    let exe_lowers: Vec<String> = receipt
        .installed_files
        .iter()
        .filter(|f| f.to_lowercase().ends_with(".exe"))
        .filter_map(|f| Path::new(f).file_name().and_then(|n| n.to_str()))
        .map(|s| s.to_lowercase())
        .collect();
    let audio_count = clean_audio_policy_config(&install_dir_norm, &exe_lowers);
    if audio_count > 0 {
        logs.push(format!(
            "已清理系统音频配置缓存 (Audio Policy, {} 处)",
            audio_count
        ));
    }

    // 15. DirectX UserGpuPreferences
    if !install_dir_norm.is_empty() {
        let gpu_count = clean_matching_values_in_key(
            HKEY_CURRENT_USER,
            "Software\\Microsoft\\DirectX\\UserGpuPreferences",
            |name, _| {
                let lower = name.replace('/', "\\").to_lowercase();
                contains_path_with_boundary(&lower, &install_dir_norm)
            },
        );
        if gpu_count > 0 {
            logs.push(format!(
                "已清理显卡首选项缓存 (DirectX GPU, {} 条)",
                gpu_count
            ));
        }
    }

    // 16. Windows Defender Firewall Rules (HKLM)
    if !install_dir_norm.is_empty() {
        let fw_count = clean_matching_values_in_key(
            HKEY_LOCAL_MACHINE,
            "SYSTEM\\CurrentControlSet\\Services\\SharedAccess\\Parameters\\FirewallPolicy\\FirewallRules",
            |_, data| {
                let data_str = decode_reg_utf16(data).replace('/', "\\").to_lowercase();
                contains_path_with_boundary(&data_str, &install_dir_norm)
            },
        );
        if fw_count > 0 {
            logs.push(format!(
                "已清理系统防火墙规则 (FirewallRules, {} 条)",
                fw_count
            ));
        }
    }

    // 17. Explorer FileExts OpenWithList (only non-generic app executables)
    let unique_exe_lowers: Vec<String> = exe_lowers
        .into_iter()
        .filter(|e| !is_generic_exe_basename(e))
        .collect();
    if !unique_exe_lowers.is_empty() {
        let file_exts_base = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts";
        let file_exts_w = to_wide(file_exts_base);
        unsafe {
            let mut h_exts = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(file_exts_w.as_ptr()),
                0,
                KEY_READ,
                &mut h_exts,
            )
            .is_ok()
            {
                let mut ext_subs = Vec::new();
                let mut e_idx = 0u32;
                loop {
                    let mut name_buf = [0u16; 128];
                    let mut name_len = name_buf.len() as u32;
                    if RegEnumKeyExW(
                        h_exts,
                        e_idx,
                        PWSTR(name_buf.as_mut_ptr()),
                        &mut name_len,
                        None,
                        PWSTR::null(),
                        None,
                        None,
                    )
                    .is_err()
                    {
                        break;
                    }
                    ext_subs.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
                    e_idx += 1;
                }
                let _ = RegCloseKey(h_exts);

                for ext in ext_subs {
                    let open_with_key = format!("{}\\{}\\OpenWithList", file_exts_base, ext);
                    clean_matching_values_in_key(HKEY_CURRENT_USER, &open_with_key, |_, data| {
                        let data_str = decode_reg_utf16(data).trim().to_lowercase();
                        unique_exe_lowers.contains(&data_str)
                    });
                }
            }
        }
    }

    logs
}
