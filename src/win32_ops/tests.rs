use super::*;
use crate::package::{CheckOperator, PrereqCondition, RegArchView, RegHiveRoot, UninstallReceipt};
use std::fs;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteTreeW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows::Win32::System::Threading::GetCurrentProcessId;

struct RegKeyCleanupGuard(Vec<String>);

impl RegKeyCleanupGuard {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn track(&mut self, subkey: String) {
        self.0.push(subkey);
    }
}

impl Drop for RegKeyCleanupGuard {
    fn drop(&mut self) {
        for subkey in self.0.iter().rev() {
            let w = to_wide(subkey);
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(w.as_ptr()));
            }
        }
    }
}

#[test]
fn test_register_and_remove_uninstall() {
    let test_app_id = "test.nyan.cleanup.check";
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
        test_app_id
    ));
    let temp_dir = std::env::temp_dir().join("fake_nyan_install_test");
    let _ = fs::create_dir_all(&temp_dir);

    register_uninstall_entry(&UninstallEntry {
        app_id: test_app_id,
        app_name: "Test Nyan App",
        app_version: "1.0.0",
        publisher: "Test Publisher",
        install_dir: &temp_dir,
        main_exe_path: &temp_dir.join("app.exe"),
        uninstaller_exe_path: &temp_dir.join("unins000.exe"),
        estimated_size_kb: 1024,
    })
    .expect("register");

    let detected = detect_existing_installation(test_app_id, &temp_dir);
    println!("Detected before removal: {:?}", detected);
    assert!(detected.is_some());

    remove_uninstall_entry(test_app_id);

    let parent_w = to_wide("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall");
    let child_w = to_wide(test_app_id);
    let mut h_parent = HKEY::default();
    let open_parent = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(parent_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_parent,
        )
    };
    assert!(open_parent.is_ok());

    let mut h_child = HKEY::default();
    let open_child = unsafe {
        RegOpenKeyExW(
            h_parent,
            PCWSTR(child_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_child,
        )
    };
    unsafe {
        if open_child.is_ok() {
            let _ = RegCloseKey(h_child);
        }
        let _ = RegCloseKey(h_parent);
    }

    println!(
        "Open child key after remove_uninstall_entry: {:?}",
        open_child
    );
    assert!(open_child.is_err(), "Key still exists in registry!");
}

#[test]
fn test_deep_registry_cleanup() {
    let app_id = "test.nyan.deepclean.app";
    let app_name = "DeepCleanApp";
    let publisher = "TestNyanCorp";
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{}",
        app_id
    ));
    reg_guard.track(format!("Software\\{}\\{}", publisher, app_name));
    reg_guard.track(format!("Software\\{}", publisher));
    let temp_dir = std::env::temp_dir().join("fake_nyan_deepclean_dir");
    let _ = fs::create_dir_all(&temp_dir);

    // 1. Create Uninstall Entry
    register_uninstall_entry(&UninstallEntry {
        app_id,
        app_name,
        app_version: "1.2.3",
        publisher,
        install_dir: &temp_dir,
        main_exe_path: &temp_dir.join("app.exe"),
        uninstaller_exe_path: &temp_dir.join("unins000.exe"),
        estimated_size_kb: 2048,
    })
    .expect("register");

    // 2. Create HKCU\Software\TestNyanCorp\DeepCleanApp
    let pub_path = format!("Software\\{}\\{}", publisher, app_name);
    let pub_path_w = to_wide(&pub_path);
    unsafe {
        let mut h_created = HKEY::default();
        let _ = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(pub_path_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_created,
            None,
        );
        if h_created != HKEY::default() {
            let _ = RegCloseKey(h_created);
        }
    }

    // 3. Create dummy MuiCache value
    let mui_path_w =
        to_wide("Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\MuiCache");
    let fake_val_name = format!("{}\\app.exe.FriendlyAppName", temp_dir.to_string_lossy());
    let fake_val_w = to_wide(&fake_val_name);
    let fake_val_data = to_wide("DeepCleanApp");
    unsafe {
        let mut h_mui = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(mui_path_w.as_ptr()),
            0,
            KEY_WRITE,
            &mut h_mui,
        )
        .is_ok()
        {
            let _ = RegSetValueExW(
                h_mui,
                PCWSTR(fake_val_w.as_ptr()),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    fake_val_data.as_ptr() as *const u8,
                    fake_val_data.len() * 2,
                )),
            );
            let _ = RegCloseKey(h_mui);
        }
    }

    // 4. Create dummy Start Menu TileProperties nested key
    let tile_base = "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties";
    let temp_str = temp_dir.to_string_lossy().replace('/', "\\");
    let fake_tile_path = if let Some(colon_pos) = temp_str.find(':') {
        let drive = &temp_str[..colon_pos + 1];
        let rest = temp_str[colon_pos + 1..].trim_start_matches('\\');
        format!("{}\\W~{}\\{}\\app.exe", tile_base, drive, rest)
    } else {
        format!("{}\\W~{}\\app.exe", tile_base, temp_str)
    };
    let fake_tile_dir_path = if let Some(colon_pos) = temp_str.find(':') {
        let drive = &temp_str[..colon_pos + 1];
        let rest = temp_str[colon_pos + 1..].trim_start_matches('\\');
        format!("{}\\W~{}\\{}", tile_base, drive, rest)
    } else {
        format!("{}\\W~{}", tile_base, temp_str)
    };
    let fake_tile_path_w = to_wide(&fake_tile_path);
    let fake_tile_dir_w = to_wide(&fake_tile_dir_path);
    unsafe {
        let mut h_tile = HKEY::default();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(fake_tile_path_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_tile,
            None,
        );
        if res.is_ok() && h_tile != HKEY::default() {
            let cat_name = to_wide("Category");
            let cat_val: u32 = 4;
            let _ = RegSetValueExW(
                h_tile,
                PCWSTR(cat_name.as_ptr()),
                0,
                REG_DWORD,
                Some(std::slice::from_raw_parts(
                    &cat_val as *const u32 as *const u8,
                    std::mem::size_of::<u32>(),
                )),
            );
            let _ = RegCloseKey(h_tile);
        }
    }

    let receipt = UninstallReceipt {
        app_id: app_id.to_string(),
        app_name: app_name.to_string(),
        app_version: "1.2.3".to_string(),
        publisher: publisher.to_string(),
        install_dir: temp_dir.to_string_lossy().to_string(),
        installed_files: vec!["app.exe".to_string()],
        desktop_shortcut: None,
        start_menu_shortcut: None,
        registry_key_created: true,
        services: Vec::new(),
    };

    let logs = clean_all_application_registry_residue(&receipt);
    println!("Cleanup logs: {:?}", logs);

    // Verify uninstall key is gone
    let detected = detect_existing_installation(app_id, &temp_dir);
    assert!(detected.is_none(), "Uninstall entry should be gone!");

    // Verify HKCU\Software\TestNyanCorp\DeepCleanApp is gone
    unsafe {
        let mut h_check = HKEY::default();
        let open_res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(pub_path_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_check,
        );
        assert!(open_res.is_err(), "Vendor key should be deleted!");
    }

    // Verify MuiCache fake value is gone
    unsafe {
        let mut h_mui = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(mui_path_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_mui,
        )
        .is_ok()
        {
            let query_res =
                RegQueryValueExW(h_mui, PCWSTR(fake_val_w.as_ptr()), None, None, None, None);
            let _ = RegCloseKey(h_mui);
            assert!(query_res.is_err(), "MuiCache entry should be deleted!");
        }
    }

    // Verify TileProperties fake key and directory are completely gone
    unsafe {
        let mut h_tile_check = HKEY::default();
        let query_res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(fake_tile_path_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_tile_check,
        );
        if query_res.is_ok() {
            let _ = RegCloseKey(h_tile_check);
        }
        assert!(
            query_res.is_err(),
            "TileProperties app.exe entry should be deleted!"
        );

        let mut h_dir_check = HKEY::default();
        let query_dir_res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(fake_tile_dir_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_dir_check,
        );
        if query_dir_res.is_ok() {
            let _ = RegCloseKey(h_dir_check);
        }
        assert!(
            query_dir_res.is_err(),
            "TileProperties app directory entry should be deleted!"
        );
    }
}

#[test]
fn test_tileproperties_exact_user_path_cleaned() {
    let fake_dir = std::env::temp_dir().join(format!("NyanTileCleanTest_{}", unsafe {
        GetCurrentProcessId()
    }));
    let install_dir = fake_dir.to_string_lossy().replace('/', "\\");
    let (tile_dir, tile_path) = if let Some(colon_pos) = install_dir.find(':') {
        let drive = &install_dir[..colon_pos + 1];
        let rest = install_dir[colon_pos + 1..].trim_start_matches('\\');
        (
            format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties\\W~{}\\{}",
                drive, rest
            ),
            format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties\\W~{}\\{}\\NyanApp.exe",
                drive, rest
            ),
        )
    } else {
        (
            format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties\\W~{}",
                install_dir
            ),
            format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Start\\TileProperties\\W~{}\\NyanApp.exe",
                install_dir
            ),
        )
    };
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(tile_path.clone());
    reg_guard.track(tile_dir.clone());
    let tile_path_w = to_wide(&tile_path);
    let tile_dir_w = to_wide(&tile_dir);

    // 1. Create key with a value
    unsafe {
        let mut h_tile = HKEY::default();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(tile_path_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_tile,
            None,
        );
        assert!(res.is_ok());
        let cat_name = to_wide("Category");
        let cat_val: u32 = 4;
        let _ = RegSetValueExW(
            h_tile,
            PCWSTR(cat_name.as_ptr()),
            0,
            REG_DWORD,
            Some(std::slice::from_raw_parts(
                &cat_val as *const u32 as *const u8,
                std::mem::size_of::<u32>(),
            )),
        );
        let _ = RegCloseKey(h_tile);
    }

    // 2. Execute deep registry cleanup
    let receipt = UninstallReceipt {
        app_id: "NyanApp".to_string(),
        app_name: "Nyan Studio App".to_string(),
        app_version: "1.0.0".to_string(),
        publisher: "Nyan Studio Team".to_string(),
        install_dir: install_dir.to_string(),
        installed_files: vec!["NyanApp.exe".to_string()],
        desktop_shortcut: None,
        start_menu_shortcut: None,
        registry_key_created: false,
        services: Vec::new(),
    };

    let logs = clean_all_application_registry_residue(&receipt);
    assert!(logs.iter().any(|l| l.contains("TileProperties")));

    // 3. Verify that both the app directory key and the exe key are completely gone
    unsafe {
        let mut h_check = HKEY::default();
        let res_exe = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(tile_path_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_check,
        );
        if res_exe.is_ok() {
            let _ = RegCloseKey(h_check);
        }
        assert!(
            res_exe.is_err(),
            "TileProperties NyanApp.exe key must be deleted!"
        );

        let mut h_dir_check = HKEY::default();
        let res_dir = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(tile_dir_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_dir_check,
        );
        if res_dir.is_ok() {
            let _ = RegCloseKey(h_dir_check);
        }
        assert!(
            res_dir.is_err(),
            "TileProperties Nyan Studio App folder key must be deleted!"
        );
    }
}

#[test]
fn test_safe_application_folder_guards() {
    assert!(!is_safe_application_folder(Path::new("C:\\")));
    assert!(!is_safe_application_folder(Path::new("D:\\")));
    assert!(!is_safe_application_folder(Path::new("C:\\Windows")));
    assert!(!is_safe_application_folder(Path::new("D:\\Windows")));
    assert!(!is_safe_application_folder(Path::new(
        "C:\\Windows\\System32"
    )));
    assert!(!is_safe_application_folder(Path::new(
        "D:\\Windows\\System32"
    )));
    assert!(!is_safe_application_folder(Path::new("C:\\Program Files")));
    assert!(!is_safe_application_folder(Path::new("D:\\Program Files")));
    assert!(!is_safe_application_folder(Path::new(
        "C:\\Program Files (x86)"
    )));
    assert!(!is_safe_application_folder(Path::new("C:\\ProgramData")));
    assert!(!is_safe_application_folder(Path::new("C:\\Users")));
    assert!(!is_safe_application_folder(Path::new("C:\\Games")));
    assert!(!is_safe_application_folder(Path::new("D:\\Tools")));
    assert!(!is_safe_application_folder(Path::new("C:\\Temp")));
    assert!(!is_safe_application_folder(Path::new(
        r"C:\Users\admin\..\Windows"
    )));
    assert!(!is_safe_application_folder(Path::new(r"relative\dir\app")));

    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        let up = PathBuf::from(userprofile);
        assert!(!is_safe_application_folder(&up));
        assert!(!is_safe_application_folder(&up.join("Desktop")));
        assert!(!is_safe_application_folder(&up.join("Documents")));
        assert!(!is_safe_application_folder(&up.join("Downloads")));
        assert!(!is_safe_application_folder(&up.join("AppData\\Local")));
        assert!(!is_safe_application_folder(
            &up.join("AppData\\Local\\Programs")
        ));
        assert!(is_safe_application_folder(
            &up.join("AppData\\Local\\Programs\\Nyan Studio App")
        ));
    }

    assert!(is_safe_application_folder(Path::new(
        r"C:\Program Files\Nyan Studio App"
    )));
    assert!(is_safe_application_folder(Path::new(r"D:\Tools\MyApp")));
    // Dedicated single-level app folders (such as picking `D:\` in Browse dialog) must be allowed
    assert!(is_safe_application_folder(Path::new(r"D:\Nyan Studio App")));
    assert!(is_safe_application_folder(Path::new(r"C:\MyApp")));
    assert!(is_safe_application_folder(Path::new(r"C:\Games\MyGame")));

    let cmd_single_level = uninstall::build_self_delete_cmd_args(
        Path::new(r"D:\Nyan Studio App\unins000.exe"),
        Path::new(r"D:\Nyan Studio App"),
    )
    .expect("single-level app folder should build self-delete cmd");
    assert!(cmd_single_level.ends_with(r#")) & rmdir "D:\Nyan Studio App" 2>nul"#));
}

#[test]
fn test_windows_quoting_url_guard_and_env_expansion() {
    // Trailing backslash must be doubled before closing quote per CommandLineToArgvW
    assert_eq!(quote_windows_arg(r"C:\My App\"), r#""C:\My App\\""#);
    assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
    assert_eq!(sanitize_filename(r#"My:App/Name*?"#), "My_App_Name__");

    assert!(is_safe_http_url("https://example.com/download.exe"));
    assert!(is_safe_http_url("HTTP://example.com/setup"));
    assert!(!is_safe_http_url("file:///C:/Windows/System32/cmd.exe"));
    assert!(!is_safe_http_url("cmd.exe"));
    assert!(!is_safe_http_url("mshta:javascript:alert(1)"));
    assert!(!is_safe_http_url("https://example.com/a b"));

    // Non-ASCII prefix (German ß whose uppercase expands to SS) + self-referential %INSTALL_DIR% must never panic or loop
    let expanded = expand_env_and_install_vars(
        "Straße\\%INSTALL_DIR%\\bin",
        Some(Path::new(r"C:\Dir\%INSTALL_DIR%\App")),
    );
    assert_eq!(expanded, r"Straße\C:\Dir\%INSTALL_DIR%\App\bin");
}

#[test]
fn test_clean_empty_subdirectories() {
    let temp_dir = std::env::temp_dir().join("test_clean_empty_subdirs_dir");
    let nested = temp_dir.join("level1").join("level2").join("level3");
    let _ = fs::create_dir_all(&nested);
    assert!(nested.exists());

    clean_empty_subdirectories(&temp_dir);
    assert!(
        !temp_dir.join("level1").exists(),
        "Empty subdirectories should be pruned!"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_audio_policy_config_cleanup() {
    let base_path =
        "Software\\Microsoft\\Internet Explorer\\LowRegistry\\Audio\\PolicyConfig\\PropertyStore";
    let fake_key_name = "test_nyan_audio_sub_mock";
    let fake_key_full = format!("{}\\{}", base_path, fake_key_name);
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(fake_key_full.clone());
    let fake_key_w = to_wide(&fake_key_full);

    unsafe {
        let mut h_sub = HKEY::default();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(fake_key_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_sub,
            None,
        );
        assert!(res.is_ok());

        let val_data =
            to_wide(r"|\Device\HarddiskVolume1\MockNyanAudioApp\MockAudio.exe%b{00000000}");
        let _ = RegSetValueExW(
            h_sub,
            PCWSTR::null(),
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                val_data.as_ptr() as *const u8,
                val_data.len() * 2,
            )),
        );
        let _ = RegCloseKey(h_sub);
    }

    let cleaned = clean_audio_policy_config(r"mocknyanaudioapp", &["mockaudio.exe".to_string()]);
    assert!(cleaned >= 1, "Audio policy key should be cleaned!");

    unsafe {
        let mut h_check = HKEY::default();
        let res = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(fake_key_w.as_ptr()),
            0,
            KEY_READ,
            &mut h_check,
        );
        if res.is_ok() {
            let _ = RegCloseKey(h_check);
        }
        assert!(res.is_err(), "Mock audio policy key should be deleted!");
    }
}

#[test]
fn test_compare_version_or_number() {
    use std::cmp::Ordering;
    assert_eq!(
        compare_version_or_number("14.38.0.0", "14.38"),
        Ordering::Equal
    );
    assert_eq!(
        compare_version_or_number("14.40.33810.0", "14.38.33135.0"),
        Ordering::Greater
    );
    assert_eq!(
        compare_version_or_number("14.29.30133", "14.38.0"),
        Ordering::Less
    );
    assert_eq!(compare_version_or_number("1", "1"), Ordering::Equal);
    assert_eq!(compare_version_or_number("2", "1"), Ordering::Greater);
    assert_eq!(compare_version_or_number("0", "1"), Ordering::Less);
}

#[test]
fn test_evaluate_prereq_file_and_pe_version() {
    let k32_ver = get_pe_file_version(&PathBuf::from(expand_env_and_install_vars(
        "%SystemRoot%\\System32\\kernel32.dll",
        None,
    )));
    println!("kernel32.dll PE FileVersion: {:?}", k32_ver);
    assert!(k32_ver.is_some());

    let cond_exists = PrereqCondition::File {
        path: "%SystemRoot%\\System32\\kernel32.dll".to_string(),
        operator: CheckOperator::GreaterOrEqual,
        expected_version: "6.0.0.0".to_string(),
    };
    assert!(
        evaluate_prereq_condition(&cond_exists, None),
        "kernel32.dll should exist and have PE version >= 6.0.0.0 (actual: {:?})",
        k32_ver
    );

    let cond_too_high = PrereqCondition::File {
        path: "%SystemRoot%\\System32\\kernel32.dll".to_string(),
        operator: CheckOperator::GreaterOrEqual,
        expected_version: "999.0.0.0".to_string(),
    };
    assert!(
        !evaluate_prereq_condition(&cond_too_high, None),
        "kernel32.dll PE version should not be >= 999.0.0.0"
    );

    let cond_missing = PrereqCondition::File {
        path: "%SystemRoot%\\System32\\non_existent_nyan_test_12345.dll".to_string(),
        operator: CheckOperator::Exists,
        expected_version: String::new(),
    };
    assert!(!evaluate_prereq_condition(&cond_missing, None));
}

#[test]
fn test_evaluate_prereq_registry_condition() {
    let test_key = "Software\\NyanPrereqUnitTestKey";
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(test_key.to_string());
    let test_key_w = to_wide(test_key);

    unsafe {
        let mut hkey = HKEY::default();
        let res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(test_key_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        );
        assert!(res.is_ok());

        let v_installed = to_wide("Installed");
        let val_dword: u32 = 1;
        let _ = RegSetValueExW(
            hkey,
            PCWSTR(v_installed.as_ptr()),
            0,
            REG_DWORD,
            Some(std::slice::from_raw_parts(
                &val_dword as *const u32 as *const u8,
                4,
            )),
        );

        let v_ver = to_wide("Version");
        let ver_data = to_wide("14.40.33810.0");
        let _ = RegSetValueExW(
            hkey,
            PCWSTR(v_ver.as_ptr()),
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                ver_data.as_ptr() as *const u8,
                ver_data.len() * 2,
            )),
        );
        let _ = RegCloseKey(hkey);
    }

    let cond_dword = PrereqCondition::Registry {
        root: RegHiveRoot::Hkcu,
        subkey: test_key.to_string(),
        value_name: "Installed".to_string(),
        arch_view: RegArchView::Default,
        operator: CheckOperator::GreaterOrEqual,
        expected: "1".to_string(),
    };
    assert!(evaluate_prereq_condition(&cond_dword, None));

    let cond_ver_ok = PrereqCondition::Registry {
        root: RegHiveRoot::Hkcu,
        subkey: test_key.to_string(),
        value_name: "Version".to_string(),
        arch_view: RegArchView::Default,
        operator: CheckOperator::GreaterOrEqual,
        expected: "14.38.0.0".to_string(),
    };
    assert!(evaluate_prereq_condition(&cond_ver_ok, None));

    let cond_ver_fail = PrereqCondition::Registry {
        root: RegHiveRoot::Hkcu,
        subkey: test_key.to_string(),
        value_name: "Version".to_string(),
        arch_view: RegArchView::Default,
        operator: CheckOperator::GreaterOrEqual,
        expected: "15.0.0.0".to_string(),
    };
    assert!(!evaluate_prereq_condition(&cond_ver_fail, None));

    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(test_key_w.as_ptr()));
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(test_key_w.as_ptr()));
    }
}

#[test]
fn test_process_conflict_detection_no_false_positive_and_restart_manager_lock() {
    let temp_root = std::env::temp_dir().join(format!("nyan_proc_lock_test_{}", unsafe {
        GetCurrentProcessId()
    }));
    let _ = fs::remove_dir_all(&temp_root);

    // 1. Fresh install directory (does not exist yet): must NEVER false-match running system processes by basename
    let fake_candidates = vec![
        "explorer.exe".to_string(),
        "svchost.exe".to_string(),
        "cmd.exe".to_string(),
    ];
    let fresh_found = find_running_target_processes(&temp_root, &fake_candidates);
    assert!(
        fresh_found.is_empty(),
        "Non-existent install dir must not report false-positive same-named processes: {:?}",
        fresh_found
    );

    // 2. Existing install directory with unlocked files: must also return empty even if same-named processes run elsewhere
    fs::create_dir_all(&temp_root).unwrap();
    let dummy_exe = temp_root.join("explorer.exe");
    let dummy_dll = temp_root.join("plugin.dll");
    fs::write(&dummy_exe, b"unlocked dummy exe").unwrap();
    fs::write(&dummy_dll, b"unlocked dummy dll").unwrap();

    let unlocked_found = find_running_target_processes(&temp_root, &fake_candidates);
    assert!(
        unlocked_found.is_empty(),
        "Unlocked files in target dir must not trigger false positives from other directories: {:?}",
        unlocked_found
    );

    // 3. Lock `plugin.dll` and verify both `is_file_locked` and Restart Manager detect it!
    {
        use std::os::windows::fs::OpenOptionsExt;
        let locked_handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&dummy_dll)
            .unwrap();
        assert!(
            is_file_locked(&dummy_dll),
            "Exclusively opened DLL/file must be detected as locked"
        );
        let rm_procs = query_restart_manager_locking_processes(std::slice::from_ref(&dummy_dll), 0);
        let our_pid = unsafe { GetCurrentProcessId() };
        assert!(
            rm_procs.iter().any(|(pid, _)| *pid == our_pid),
            "Windows Restart Manager must identify the process locking plugin.dll, got: {:?}",
            rm_procs
        );
        drop(locked_handle);
    }

    assert!(
        !is_file_locked(&dummy_dll),
        "Once handle is closed, file must no longer be reported locked"
    );
    let _ = fs::remove_dir_all(&temp_root);
}

#[test]
fn test_service_discovery_and_image_path_matching() {
    let dir_norm = r"c:\program files\nyan studio app";
    let dir_prefix = r"c:\program files\nyan studio app\";

    assert!(image_path_matches_install_dir(
        r#""C:\Program Files\Nyan Studio App\bin\NyanSvc.exe" --service"#,
        dir_norm,
        dir_prefix
    ));
    assert!(image_path_matches_install_dir(
        r"C:\Program Files\Nyan Studio App\NyanSvc.exe",
        dir_norm,
        dir_prefix
    ));
    assert!(image_path_matches_install_dir(
        r#""C:\Tools\nssm.exe" "C:\Program Files\Nyan Studio App\worker.exe""#,
        dir_norm,
        dir_prefix
    ));
    assert!(!image_path_matches_install_dir(
        r#""C:\Program Files\Nyan Studio App Other\NyanSvc.exe""#,
        dir_norm,
        dir_prefix
    ));
    assert!(!image_path_matches_install_dir(
        r"C:\Windows\System32\svchost.exe -k netsvcs",
        dir_norm,
        dir_prefix
    ));
    // External unrelated service referencing our directory in a CLI argument must NOT be matched
    assert!(!image_path_matches_install_dir(
        r#""C:\OtherVendor\monitor.exe" --watch "C:\Program Files\Nyan Studio App\logs""#,
        dir_norm,
        dir_prefix
    ));

    // Create a mock Services registry tree under HKCU to verify `scan_services_in_registry_key`
    let mock_services_base = format!("Software\\NyanSetupMockServices_{}", unsafe {
        GetCurrentProcessId()
    });
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(mock_services_base.clone());
    let app_install_dir = Path::new(r"C:\Program Files\Nyan Studio App");

    let create_mock_service =
        |svc_name: &str, svc_type: u32, image_path: &str, nssm_app: Option<&str>| {
            let key_path = format!("{}\\{}", mock_services_base, svc_name);
            let key_w = to_wide(&key_path);
            unsafe {
                let mut h_svc = HKEY::default();
                let res = RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key_w.as_ptr()),
                    0,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut h_svc,
                    None,
                );
                assert!(res.is_ok());

                let type_name = to_wide("Type");
                let _ = RegSetValueExW(
                    h_svc,
                    PCWSTR(type_name.as_ptr()),
                    0,
                    REG_DWORD,
                    Some(&svc_type.to_le_bytes()),
                );

                let img_name = to_wide("ImagePath");
                let img_w = to_wide(image_path);
                let _ = RegSetValueExW(
                    h_svc,
                    PCWSTR(img_name.as_ptr()),
                    0,
                    REG_SZ,
                    Some(std::slice::from_raw_parts(
                        img_w.as_ptr() as *const u8,
                        img_w.len() * 2,
                    )),
                );

                if let Some(app_str) = nssm_app {
                    let param_w = to_wide("Parameters");
                    let mut h_param = HKEY::default();
                    if RegCreateKeyExW(
                        h_svc,
                        PCWSTR(param_w.as_ptr()),
                        0,
                        PCWSTR::null(),
                        REG_OPTION_NON_VOLATILE,
                        KEY_WRITE,
                        None,
                        &mut h_param,
                        None,
                    )
                    .is_ok()
                    {
                        let app_val_name = to_wide("Application");
                        let app_val_w = to_wide(app_str);
                        let _ = RegSetValueExW(
                            h_param,
                            PCWSTR(app_val_name.as_ptr()),
                            0,
                            REG_SZ,
                            Some(std::slice::from_raw_parts(
                                app_val_w.as_ptr() as *const u8,
                                app_val_w.len() * 2,
                            )),
                        );
                        let _ = RegCloseKey(h_param);
                    }
                }

                let _ = RegCloseKey(h_svc);
            }
        };

    // 1. Direct Win32 service (Type 0x10) inside install_dir
    create_mock_service(
        "NyanMainSvc",
        0x10,
        r#""C:\Program Files\Nyan Studio App\NyanSvc.exe" --run"#,
        None,
    );
    // 2. NSSM wrapped service (Type 0x10) with Parameters\Application inside install_dir
    create_mock_service(
        "NyanNssmWrapperSvc",
        0x10,
        r"C:\Tools\nssm\nssm.exe",
        Some(r"C:\Program Files\Nyan Studio App\bin\worker.exe"),
    );
    // 3. Kernel driver (Type 0x01) -> should be ignored by Win32 service filter
    create_mock_service(
        "NyanKernelDrv",
        0x01,
        r"\??\C:\Program Files\Nyan Studio App\drv.sys",
        None,
    );
    // 4. Unrelated service in another folder
    create_mock_service(
        "OtherVendorSvc",
        0x20,
        r#""C:\Program Files\OtherApp\svc.exe""#,
        None,
    );

    let found_svcs =
        scan_services_in_registry_key(HKEY_CURRENT_USER, &mock_services_base, app_install_dir);
    assert!(
        found_svcs.contains(&"NyanMainSvc".to_string()),
        "Should detect direct Win32 service in install_dir: {:?}",
        found_svcs
    );
    assert!(
        found_svcs.contains(&"NyanNssmWrapperSvc".to_string()),
        "Should detect NSSM wrapper service in install_dir: {:?}",
        found_svcs
    );
    assert!(
        !found_svcs.contains(&"NyanKernelDrv".to_string()),
        "Should ignore kernel driver Type=0x01: {:?}",
        found_svcs
    );
    assert!(
        !found_svcs.contains(&"OtherVendorSvc".to_string()),
        "Should not match unrelated service: {:?}",
        found_svcs
    );

    // Unsafe root directory must never return any matched services
    let unsafe_found = scan_services_in_registry_key(
        HKEY_CURRENT_USER,
        &mock_services_base,
        Path::new(r"C:\Program Files"),
    );
    assert!(
        unsafe_found.is_empty(),
        "Unsafe root directory must never auto-match services"
    );

    unsafe {
        let base_w = to_wide(&mock_services_base);
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(base_w.as_ptr()));
        let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(base_w.as_ptr()));
    }
}

#[test]
fn test_audio_policy_config_with_drive_letter_device_volume_path() {
    let base_path =
        "Software\\Microsoft\\Internet Explorer\\LowRegistry\\Audio\\PolicyConfig\\PropertyStore";
    let pid = unsafe { GetCurrentProcessId() };
    let key_match = format!("test_nyan_audio_drv_match_{}", pid);
    let key_sibling = format!("test_nyan_audio_drv_sibling_{}", pid);
    let full_match = format!("{}\\{}", base_path, key_match);
    let full_sibling = format!("{}\\{}", base_path, key_sibling);

    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(full_match.clone());
    reg_guard.track(full_sibling.clone());

    let create_entry = |full_key: &str, value_str: &str| {
        let key_w = to_wide(full_key);
        let val_w = to_wide(value_str);
        unsafe {
            let mut h_sub = HKEY::default();
            let res = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut h_sub,
                None,
            );
            assert!(res.is_ok());
            let _ = RegSetValueExW(
                h_sub,
                PCWSTR::null(),
                0,
                REG_SZ,
                Some(std::slice::from_raw_parts(
                    val_w.as_ptr() as *const u8,
                    val_w.len() * 2,
                )),
            );
            let _ = RegCloseKey(h_sub);
        }
    };

    create_entry(
        &full_match,
        r"{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}|\Device\HarddiskVolume3\Users\admin\AppData\Local\Programs\NyanAudioDrvApp\AudioApp.exe%b{00000000}",
    );
    create_entry(
        &full_sibling,
        r"{0.0.0.00000000}.{11111111-2222-3333-4444-555555555555}|\Device\HarddiskVolume3\Users\admin\AppData\Local\Programs\NyanAudioDrvAppOther\AudioApp.exe%b{00000000}",
    );

    let cleaned = clean_audio_policy_config(
        r"c:\users\admin\appdata\local\programs\nyanaudiodrvapp",
        &["audioapp.exe".to_string()],
    );
    assert_eq!(
        cleaned, 1,
        "Exact drive-stripped device volume path must match once"
    );

    let key_exists = |full_key: &str| {
        let key_w = to_wide(full_key);
        unsafe {
            let mut h = HKEY::default();
            let ok = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(key_w.as_ptr()),
                0,
                KEY_READ,
                &mut h,
            )
            .is_ok();
            if ok {
                let _ = RegCloseKey(h);
            }
            ok
        }
    };

    assert!(
        !key_exists(&full_match),
        "Matching Audio Policy key must be deleted"
    );
    assert!(
        key_exists(&full_sibling),
        "Sibling prefix directory Audio Policy key must NOT be deleted"
    );
}

#[test]
fn test_protected_process_shared_service_and_nssm_app_parameters() {
    assert!(process::is_protected_system_process("explorer.exe"));
    assert!(process::is_protected_system_process(
        r"C:\Windows\System32\svchost.exe"
    ));
    assert!(process::is_protected_system_process(
        "svchost.exe [服务: Winmgmt]"
    ));
    assert!(process::is_protected_system_process("csrss.exe"));
    assert!(process::is_protected_system_process("dwm.exe"));
    assert!(process::is_protected_system_process(
        "custom.exe [系统关键进程]"
    ));
    assert!(process::is_protected_system_process(
        "shell.exe [Windows Explorer]"
    ));
    assert!(!process::is_protected_system_process("NyanApp.exe"));
    assert!(!process::is_protected_system_process(
        r"C:\Program Files\Nyan Studio App\worker.exe"
    ));

    // Only dedicated own-process services (0x10) may be force-killed on stop timeout
    assert!(service::is_killable_own_process_service(0x10));
    assert!(!service::is_killable_own_process_service(0x20));
    assert!(!service::is_killable_own_process_service(0x30));
    assert!(!service::is_killable_own_process_service(0x00));

    // NSSM Parameters\AppParameters with leading flags must match install_dir with boundary safety
    let dir_norm = r"c:\program files\nyan studio app";
    assert!(service::service_parameters_match_install_dir(
        r#"--config "C:\Program Files\Nyan Studio App\config.toml" worker.py"#,
        dir_norm
    ));
    assert!(!service::service_parameters_match_install_dir(
        r#"--config "C:\Program Files\Nyan Studio App Other\config.toml""#,
        dir_norm
    ));

    // Verify scan_services_in_registry_key discovers NSSM service matched only via Parameters\AppParameters
    let mock_base = format!("Software\\NyanSetupMockNssmParams_{}", unsafe {
        GetCurrentProcessId()
    });
    let mut reg_guard = RegKeyCleanupGuard::new();
    reg_guard.track(mock_base.clone());

    let svc_key = format!("{}\\NyanPythonNssmSvc", mock_base);
    let param_key = format!("{}\\Parameters", svc_key);
    unsafe {
        let mut h_svc = HKEY::default();
        let svc_w = to_wide(&svc_key);
        assert!(RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(svc_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_svc,
            None,
        )
        .is_ok());
        let type_w = to_wide("Type");
        let _ = RegSetValueExW(
            h_svc,
            PCWSTR(type_w.as_ptr()),
            0,
            REG_DWORD,
            Some(&0x10u32.to_le_bytes()),
        );
        let img_w = to_wide("ImagePath");
        let img_val = to_wide(r"C:\Tools\nssm.exe");
        let _ = RegSetValueExW(
            h_svc,
            PCWSTR(img_w.as_ptr()),
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                img_val.as_ptr() as *const u8,
                img_val.len() * 2,
            )),
        );
        let _ = RegCloseKey(h_svc);

        let mut h_param = HKEY::default();
        let param_w = to_wide(&param_key);
        assert!(RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(param_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h_param,
            None,
        )
        .is_ok());
        let app_w = to_wide("Application");
        let app_val = to_wide(r"C:\Python311\python.exe");
        let _ = RegSetValueExW(
            h_param,
            PCWSTR(app_w.as_ptr()),
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                app_val.as_ptr() as *const u8,
                app_val.len() * 2,
            )),
        );
        let args_w = to_wide("AppParameters");
        let args_val = to_wide(r#"-u "C:\Program Files\Nyan Studio App\server.py""#);
        let _ = RegSetValueExW(
            h_param,
            PCWSTR(args_w.as_ptr()),
            0,
            REG_SZ,
            Some(std::slice::from_raw_parts(
                args_val.as_ptr() as *const u8,
                args_val.len() * 2,
            )),
        );
        let _ = RegCloseKey(h_param);
    }

    let found = scan_services_in_registry_key(
        HKEY_CURRENT_USER,
        &mock_base,
        Path::new(r"C:\Program Files\Nyan Studio App"),
    );
    assert!(
        found.contains(&"NyanPythonNssmSvc".to_string()),
        "NSSM service referencing install_dir in AppParameters must be discovered: {:?}",
        found
    );
}

#[test]
fn test_self_delete_cmd_args_and_uninstall_traversal_guard() {
    // 1. Safe app folder produces parenthesized FOR loop followed by single rmdir
    let cmd_ok = uninstall::build_self_delete_cmd_args(
        Path::new(r"D:\Tools\MyApp\unins000.exe"),
        Path::new(r"D:\Tools\MyApp"),
    )
    .expect("safe paths must build cmd args");
    assert!(cmd_ok.starts_with("/V:OFF /C (for /L %i in (1,1,10) do @("));
    assert!(cmd_ok.ends_with(r#")) & rmdir "D:\Tools\MyApp" 2>nul"#));

    // 2. Unsafe root dir omits rmdir completely
    let cmd_unsafe_dir = uninstall::build_self_delete_cmd_args(
        Path::new(r"C:\Windows\unins000.exe"),
        Path::new(r"C:\Windows"),
    )
    .expect("file deletion without rmdir");
    assert!(!cmd_unsafe_dir.contains("rmdir"));

    // 3. Paths containing `%` or `"` are rejected to avoid cmd.exe env expansion / quote breaking
    assert!(uninstall::build_self_delete_cmd_args(
        Path::new(r"D:\Tools\100%App\unins000.exe"),
        Path::new(r"D:\Tools\100%App"),
    )
    .is_none());
    assert!(uninstall::build_self_delete_cmd_args(
        Path::new("D:\\Tools\\Bad\"App\\unins000.exe"),
        Path::new("D:\\Tools\\Bad\"App"),
    )
    .is_none());

    // 4. execute_uninstall_steps must reject path traversal entries in unins000.dat
    let temp_root = std::env::temp_dir().join(format!("nyan_unins_trav_test_{}", unsafe {
        GetCurrentProcessId()
    }));
    let _ = fs::remove_dir_all(&temp_root);
    let install_dir = temp_root.join("AppDir");
    fs::create_dir_all(&install_dir).unwrap();
    let outside_secret = temp_root.join("keep_me.txt");
    let inside_file = install_dir.join("app.txt");
    fs::write(&outside_secret, b"do not delete").unwrap();
    fs::write(&inside_file, b"delete me").unwrap();

    let receipt = UninstallReceipt {
        app_id: String::new(),
        app_name: String::new(),
        app_version: "1.0.0".to_string(),
        publisher: String::new(),
        install_dir: install_dir.to_string_lossy().to_string(),
        installed_files: vec![
            "app.txt".to_string(),
            "..\\keep_me.txt".to_string(),
            outside_secret.to_string_lossy().to_string(),
        ],
        desktop_shortcut: Some(outside_secret.to_string_lossy().to_string()),
        start_menu_shortcut: None,
        registry_key_created: false,
        services: Vec::new(),
    };

    let logs = execute_uninstall_steps(&receipt);
    assert!(
        outside_secret.exists(),
        "Traversal/non-lnk paths in UninstallReceipt must NEVER delete outside files!"
    );
    assert!(
        !inside_file.exists(),
        "Valid installed file must be deleted"
    );
    assert!(
        logs.iter()
            .any(|l| l.contains("已跳过不安全的卸载清单路径")),
        "Should log skipped unsafe receipt entry: {:?}",
        logs
    );

    let _ = fs::remove_dir_all(&temp_root);
}

#[test]
fn test_contains_path_with_boundary_utf8_and_unsafe_install_dir_uninstall() {
    // 1. Non-ASCII prefix/suffix must never panic on UTF-8 char boundaries
    assert!(!registry_clean::contains_path_with_boundary(
        r"中文应用其他\app.exe",
        "中文应用"
    ));
    assert!(!registry_clean::contains_path_with_boundary(
        r"我的中文应用\app.exe",
        "中文应用"
    ));
    assert!(registry_clean::contains_path_with_boundary(
        r"c:\工具\中文应用\app.exe",
        "中文应用"
    ));
    assert!(registry_clean::contains_path_with_boundary(
        r"中文应用其他\中文应用\app.exe",
        "中文应用"
    ));
    assert!(!registry_clean::contains_path_with_boundary(
        r"c:\tools\myapp.bak\app.exe",
        r"c:\tools\myapp"
    ));

    // 2. Service process tagged both with service name and RM_CRITICAL remains protected
    assert!(process::is_protected_system_process(
        "critical_svc.exe [服务: CriticalSvc] [系统关键进程]"
    ));

    // 3. execute_uninstall_steps must refuse to delete files when install_dir is empty/unsafe
    for unsafe_dir in ["", ".", r"C:\Windows", r"C:\Windows\System32"] {
        let receipt = UninstallReceipt {
            app_id: String::new(),
            app_name: String::new(),
            app_version: "1.0.0".to_string(),
            publisher: String::new(),
            install_dir: unsafe_dir.to_string(),
            installed_files: vec!["Cargo.toml".to_string(), "kernel32.dll".to_string()],
            desktop_shortcut: None,
            start_menu_shortcut: None,
            registry_key_created: false,
            services: Vec::new(),
        };
        let logs = execute_uninstall_steps(&receipt);
        assert!(
            logs.iter()
                .any(|l| l.contains("已跳过不安全的安装根目录清理")),
            "Unsafe install_dir `{}` must be skipped: {:?}",
            unsafe_dir,
            logs
        );
    }
    // Verify workspace Cargo.toml was untouched even when `install_dir` was "" or "."
    assert!(Path::new("Cargo.toml").exists());
}
