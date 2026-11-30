use super::*;

#[test]
fn test_draw_titlebar_header_renders() {
    let mut d2d = D2DRenderer::new().expect("D2D Init");
    d2d.resize(800, 46, 96);
    let pal = MaterialPalette::dark();
    unsafe {
        d2d.rt().BeginDraw();
        d2d.rt().Clear(Some(&pal.bg));
        d2d.draw_window_header(
            800.0,
            "Nyan Studio App v1.0.0 安装向导",
            "",
            &pal,
            false,
            false,
            false,
        );
        let _ = d2d.rt().EndDraw(None, None);
    }
    let out_dir = std::path::Path::new("target");
    let out_bmp = out_dir.join("test_titlebar.bmp");
    let _ = d2d.save_bmp(&out_bmp);
    assert!(out_bmp.exists());
}

#[test]
fn test_text_input_selection_and_editing() {
    let mut s = "Hello 世界".to_string();
    let mut st = TextInputState::default();
    st.select_all(&s);
    assert!(st.has_selection());
    assert_eq!(st.selected_text(&s), Some("Hello 世界"));

    st.insert_str(&mut s, "Nyan");
    assert_eq!(s, "Nyan");
    assert!(!st.has_selection());
    assert_eq!(st.caret_pos, 4);

    st.move_left(&s, true);
    st.move_left(&s, true);
    assert_eq!(st.selected_text(&s), Some("an"));

    st.backspace(&mut s);
    assert_eq!(s, "Ny");
}

#[test]
fn test_material_icons_svg_geometry_renders_all() {
    let mut d2d = D2DRenderer::new().expect("D2D Init");
    d2d.resize(512, 64, 96);
    let pal = MaterialPalette::light();
    let all_icons = [
        VectorIcon::Info,
        VectorIcon::Folder,
        VectorIcon::Document,
        VectorIcon::Rocket,
        VectorIcon::Check,
        VectorIcon::Shield,
        VectorIcon::HardDrive,
        VectorIcon::Trash,
        VectorIcon::Sun,
        VectorIcon::Moon,
        VectorIcon::Minimize,
        VectorIcon::Close,
        VectorIcon::Sparkles,
        VectorIcon::Play,
        VectorIcon::ChevronDown,
        VectorIcon::ChevronUp,
    ];
    assert_eq!(all_icons.len(), VECTOR_ICON_COUNT);
    unsafe {
        d2d.rt().BeginDraw();
        d2d.rt().Clear(Some(&pal.surface));
        for (i, icon) in all_icons.iter().enumerate() {
            assert_eq!(icon.index(), i);
            assert!(!icon.material_name().is_empty());
            let geom = build_material_icon_geometry(
                &d2d.d2d_factory,
                icon.material_svg_path(),
                20.0 + (i as f32) * 30.0,
                32.0,
                20.0,
            );
            assert!(geom.is_ok(), "Failed to build MaterialIcon {:?}", icon);
            d2d.draw_icon(*icon, 20.0 + (i as f32) * 30.0, 32.0, 20.0, pal.primary);
        }
        let _ = d2d.rt().EndDraw(None, None);
    }
}

#[test]
fn test_studio_build_logs_cache_invalidates_on_same_length_rebuild() {
    let d2d = D2DRenderer::new().expect("D2D Init");
    let mut studio = crate::gui_studio::StudioWindowState::new(d2d);
    studio.active_tab = crate::gui_studio::StudioTab::BuildAndTest;
    assert_eq!(studio.build_logs.len(), 2);

    // First draw populates cache for initial 2 log lines
    studio.draw();
    let initial_first = studio.wrapped_build_logs_cache.borrow().2[0].1.clone();
    assert!(initial_first.contains("Nyan Setup Studio"));

    // Clear and push 2 DIFFERENT log lines (same len == 2): revision counter must bust cache
    studio.clear_build_logs();
    studio.push_build_log("[开始构建] Rebuild #2".to_string());
    studio.push_build_log("[配置] LZMA2 Lv.6".to_string());
    assert_eq!(studio.build_logs.len(), 2);

    studio.draw();
    let updated_first = studio.wrapped_build_logs_cache.borrow().2[0].1.clone();
    assert_eq!(updated_first, "[开始构建] Rebuild #2");
}

#[test]
fn test_installer_install_dir_safety_validation() {
    let d2d = D2DRenderer::new().expect("D2D Init");
    let manifest = crate::package::PackageManifest {
        config: crate::package::PackageConfig::default(),
        files: vec![],
        total_uncompressed_bytes: 1024,
        total_compressed_bytes: 512,
        dict_size: 4096,
    };
    let mut inst = crate::gui_installer::InstallerWindowState::new_installer(
        d2d,
        std::path::PathBuf::from("Setup.exe"),
        manifest,
    );
    assert!(inst.is_install_dir_safe());

    inst.install_dir_input = r"D:\Nyan Studio App".to_string();
    assert!(inst.is_install_dir_safe());

    for unsafe_dir in [
        "",
        r"C:\",
        r"C:\Windows",
        r"C:\Program Files",
        r"relative\app",
    ] {
        inst.step = crate::gui_installer::WizardStep::CustomOptions;
        inst.install_dir_input = unsafe_dir.to_string();
        assert!(
            !inst.is_install_dir_safe(),
            "`{}` must be rejected as unsafe install dir",
            unsafe_dir
        );
        inst.try_begin_installation();
        assert_eq!(
            inst.step,
            crate::gui_installer::WizardStep::CustomOptions,
            "try_begin_installation must not start for unsafe dir `{}`",
            unsafe_dir
        );
        inst.draw();
    }
}
