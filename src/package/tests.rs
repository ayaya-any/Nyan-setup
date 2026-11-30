use super::*;
use std::fs;
use std::path::PathBuf;

#[test]
fn test_bcj_and_solid_lzma2_roundtrip() {
    let mut sample_pe = b"MZ\x90\x00".to_vec();
    for i in 0..5000u32 {
        sample_pe.push(0xE8);
        let rel = (0x1000u32).wrapping_sub(i * 5);
        sample_pe.extend_from_slice(&rel.to_le_bytes());
    }
    let original = sample_pe.clone();
    bcj_x86_encode(&mut sample_pe);
    assert_ne!(sample_pe, original);
    bcj_x86_decode(&mut sample_pe);
    assert_eq!(sample_pe, original);

    let (compressed, dict) = lzma2_compress_bytes(&original, 6).expect("compress");
    let decompressed = lzma2_decompress_bytes(&compressed, dict).expect("decompress");
    assert_eq!(decompressed, original);
}

#[test]
fn test_streaming_package_build_and_extraction_roundtrip() {
    let current_exe = std::env::current_exe().expect("current exe");
    let temp_dir = std::env::temp_dir().join(format!("nyan_test_stream_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let src_dir = temp_dir.join("src");
    fs::create_dir_all(src_dir.join("assets")).unwrap();

    // Include both a PE-like file (BCJ path) and a larger non-BCJ binary (> 512 KiB streaming path)
    let mut mock_pe = b"MZ\x90\x00".to_vec();
    for i in 0..2000u32 {
        mock_pe.push(0xE8);
        mock_pe.extend_from_slice(&(0x800u32.wrapping_sub(i * 5)).to_le_bytes());
    }
    fs::write(src_dir.join("demo.exe"), &mock_pe).unwrap();

    let large_asset: Vec<u8> = (0..(600 * 1024)).map(|i| (i % 251) as u8).collect();
    fs::write(src_dir.join("assets").join("blob.pak"), &large_asset).unwrap();

    let out_installer = temp_dir.join("StreamSetup.exe");
    let cfg = PackageConfig {
        main_exe: "demo.exe".to_string(),
        compression_level: 1,
        ..Default::default()
    };

    let (count, raw_bytes, _) =
        build_installer_package(&current_exe, &src_dir, &out_installer, &cfg, None)
            .expect("build streaming installer");
    assert_eq!(count, 2);
    assert_eq!(raw_bytes, (mock_pe.len() + large_asset.len()) as u64);

    let (footer, manifest) = read_package_from_exe(&out_installer)
        .expect("read_package_from_exe IO")
        .expect("valid NYANPK02 footer");

    let out_dir = temp_dir.join("extracted");
    let extracted = extract_package_files_with_context(
        &out_installer,
        &manifest,
        &out_dir,
        false,
        None,
        Some(footer),
        Vec::new(),
    )
    .expect("extract_package_files_with_context");
    assert_eq!(extracted.len(), 2);
    assert_eq!(fs::read(out_dir.join("demo.exe")).unwrap(), mock_pe);
    assert_eq!(
        fs::read(out_dir.join("assets").join("blob.pak")).unwrap(),
        large_asset
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_path_traversal_and_corrupt_footer_guards() {
    assert!(sanitize_relative_path(r"C:\Windows\System32\evil.dll").is_err());
    assert!(sanitize_relative_path(r"C:/evil.dll").is_err());
    assert!(sanitize_relative_path(r"..\escape.txt").is_err());
    assert!(sanitize_relative_path(r"sub\..\..\escape.txt").is_err());
    assert!(sanitize_relative_path(r"\root\evil.dll").is_err());
    assert!(sanitize_relative_path("").is_err());
    assert!(sanitize_relative_path(".").is_err());
    assert_eq!(
        sanitize_relative_path("assets/icons/logo.png").unwrap(),
        PathBuf::from(r"assets\icons\logo.png")
    );

    // Crafted footer with overflowing manifest_offset + manifest_size must return Ok(None), never panic.
    let tmp = std::env::temp_dir().join(format!("nyan_bad_footer_{}.bin", std::process::id()));
    let mut bad_blob = vec![0u8; 2048];
    let bad_footer = NyanFooter {
        stub_size: 1024,
        data_offset: 1024,
        manifest_offset: u64::MAX - 10,
        manifest_size: 100,
    };
    bad_blob.extend_from_slice(&bad_footer.to_bytes());
    fs::write(&tmp, &bad_blob).unwrap();
    let res = read_package_from_exe(&tmp).expect("must not error on overflow footer");
    assert!(res.is_none());
    let _ = fs::remove_file(&tmp);
}

#[test]
fn test_custom_installer_and_uninstaller_icon() {
    let current_exe = std::env::current_exe().expect("current exe");
    let temp_dir =
        std::env::temp_dir().join(format!("nyan_test_custom_ico_{}", std::process::id()));
    let _ = fs::create_dir_all(&temp_dir);

    let src_dir = temp_dir.join("src");
    let _ = fs::create_dir_all(&src_dir);
    fs::write(src_dir.join("app.txt"), b"Hello Nyan World!").unwrap();

    // Create a custom 16x16 red icon
    let custom_ico = crate::icon::tests::make_test_ico(0, 0, 255);
    let custom_ico_path = temp_dir.join("custom.ico");
    fs::write(&custom_ico_path, &custom_ico).unwrap();

    let out_installer = temp_dir.join("MyCustomSetup.exe");
    let cfg = PackageConfig {
        installer_icon: Some(custom_ico_path.to_string_lossy().to_string()),
        main_exe: "app.txt".to_string(),
        ..Default::default()
    };

    let res = build_installer_package(&current_exe, &src_dir, &out_installer, &cfg, None);
    assert!(
        res.is_ok(),
        "build_installer_package with custom icon failed: {:?}",
        res
    );

    // 1. Verify installer PE has the custom icon in its resources
    let (group_inst, first_inst, _) = crate::icon::tests::read_icon_resources(&out_installer);
    let custom_frames = crate::icon::parse_ico(&custom_ico).unwrap();
    assert_eq!(
        u16::from_le_bytes([group_inst[4], group_inst[5]]),
        1,
        "installer has 1 icon frame in group"
    );
    assert_eq!(
        first_inst, custom_frames[0].data,
        "installer RT_ICON equals custom icon frame"
    );

    // 2. Simulate install: generate uninstaller using extract_pure_stub_bytes
    let unins_exe = temp_dir.join("unins000.exe");
    let stub_bytes =
        extract_pure_stub_bytes(&out_installer).expect("extract stub from custom installer");
    fs::write(&unins_exe, &stub_bytes).unwrap();

    // 3. Verify uninstaller PE has the exact same custom icon in its resources
    let (group_unins, first_unins, _) = crate::icon::tests::read_icon_resources(&unins_exe);
    assert_eq!(
        u16::from_le_bytes([group_unins[4], group_unins[5]]),
        1,
        "uninstaller has 1 icon frame in group"
    );
    assert_eq!(
        first_unins, custom_frames[0].data,
        "uninstaller RT_ICON equals custom icon frame"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_bundled_prerequisite_packaging_and_conditional_execution() {
    let current_exe = std::env::current_exe().expect("current exe");
    let temp_dir = std::env::temp_dir().join(format!("nyan_test_prereq_{}", std::process::id()));
    let _ = fs::create_dir_all(&temp_dir);

    let src_dir = temp_dir.join("src");
    let _ = fs::create_dir_all(&src_dir);
    fs::write(src_dir.join("app.txt"), b"Main Application Payload").unwrap();

    let sys_cmd = PathBuf::from(
        std::env::var("COMSPEC").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_string()),
    );
    let mock_redist = temp_dir.join("mock_vc_redist.exe");
    fs::copy(&sys_cmd, &mock_redist).expect("copy cmd.exe as mock_vc_redist.exe");

    let out_installer = temp_dir.join("PrereqSetup.exe");
    let mut cfg = PackageConfig {
        main_exe: "app.txt".to_string(),
        ..Default::default()
    };

    let satisfied_marker = temp_dir.join("should_not_exist.txt");
    cfg.prerequisites.push(PrerequisiteRule {
        name: "Satisfied Rule".to_string(),
        enabled: true,
        condition: PrereqCondition::File {
            path: "%SystemRoot%\\System32\\kernel32.dll".to_string(),
            operator: CheckOperator::Exists,
            expected_version: String::new(),
        },
        action: PrereqAction::RunBundledExe {
            source_file: mock_redist.to_string_lossy().to_string(),
            bundled_rel_path: String::new(),
            args: format!("/C echo skip > \"{}\"", satisfied_marker.display()),
            elevate: false,
            wait: true,
            success_exit_codes: vec![0],
        },
    });

    let unsatisfied_marker = temp_dir.join("prereq_executed_ok.txt");
    cfg.prerequisites.push(PrerequisiteRule {
        name: "Unsatisfied VC Runtime Mock".to_string(),
        enabled: true,
        condition: PrereqCondition::Registry {
            root: RegHiveRoot::Hkcu,
            subkey: "Software\\NyanNonExistentRuntimeKey_99999".to_string(),
            value_name: "Installed".to_string(),
            arch_view: RegArchView::Default,
            operator: CheckOperator::Equals,
            expected: "1".to_string(),
        },
        action: PrereqAction::RunBundledExe {
            source_file: mock_redist.to_string_lossy().to_string(),
            bundled_rel_path: String::new(),
            args: format!("/C echo installed > \"{}\"", unsatisfied_marker.display()),
            elevate: false,
            wait: true,
            success_exit_codes: vec![0],
        },
    });

    build_installer_package(&current_exe, &src_dir, &out_installer, &cfg, None)
        .expect("build installer with bundled prerequisites");

    let (_footer, manifest) = read_package_from_exe(&out_installer)
        .expect("read io")
        .expect("manifest");
    assert_eq!(manifest.files.len(), 3);

    let install_target = temp_dir.join("installed_app");
    let installed_files =
        extract_package_files(&out_installer, &manifest, &install_target, false, None)
            .expect("extract and run prereqs");

    assert_eq!(installed_files, vec!["app.txt".to_string()]);
    assert!(install_target.join("app.txt").exists());
    assert!(
        !satisfied_marker.exists(),
        "Satisfied prerequisite should be skipped!"
    );
    assert!(
        unsatisfied_marker.exists(),
        "Unsatisfied bundled prerequisite should have executed!"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn test_corrupt_stream_cleans_up_partial_output_file() {
    let current_exe = std::env::current_exe().expect("current exe");
    let temp_dir = std::env::temp_dir().join(format!("nyan_test_corrupt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let src_dir = temp_dir.join("src");
    fs::create_dir_all(&src_dir).unwrap();

    // Non-BCJ binary larger than STREAM_BUF_SIZE so streaming writes chunks before hitting corruption
    let payload: Vec<u8> = (0..(400 * 1024)).map(|i| ((i * 31) % 251) as u8).collect();
    fs::write(src_dir.join("data.bin"), &payload).unwrap();

    let out_installer = temp_dir.join("CorruptSetup.exe");
    let cfg = PackageConfig {
        main_exe: "data.bin".to_string(),
        compression_level: 1,
        ..Default::default()
    };
    build_installer_package(&current_exe, &src_dir, &out_installer, &cfg, None)
        .expect("build installer");

    let (footer, mut manifest) = read_package_from_exe(&out_installer)
        .expect("read io")
        .expect("footer");

    // Simulate a truncated compressed stream so lzma_reader.read_exact fails mid-file
    manifest.total_compressed_bytes = manifest.total_compressed_bytes.min(64);
    let out_dir = temp_dir.join("extracted");
    let res = extract_package_files_with_context(
        &out_installer,
        &manifest,
        &out_dir,
        false,
        None,
        Some(footer),
        Vec::new(),
    );
    assert!(res.is_err(), "Truncated stream must fail extraction");
    assert!(
        !out_dir.join("data.bin").exists(),
        "Partial file must be removed on stream read error"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}
