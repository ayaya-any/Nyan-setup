use crate::package::{
    bcj_x86_decode, read_package_from_exe, FileEntryMetadata, InstallProgressEvent, NyanFooter,
    PackageManifest, PrereqAction, PREREQ_VIRTUAL_PREFIX,
};
use crc32fast::Hasher;
use lzma_rust::LZMA2Reader;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::Sender;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};

const STREAM_BUF_SIZE: usize = 256 * 1024;

/// Strictly validate and normalize an archive entry relative path against path traversal
/// and Windows drive-letter prefix injection (e.g. `C:\Windows\evil.dll`, `..\escape`).
pub fn sanitize_relative_path(raw: &str) -> Result<PathBuf, String> {
    let normalized = raw.replace('/', "\\");
    let mut clean = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if s.is_empty() || s.contains(':') || s.chars().any(|c| c.is_control()) {
                    return Err(format!("安装包包含非法文件路径段: {}", raw));
                }
                clean.push(seg);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("安装包包含不安全的越界路径: {}", raw));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(format!("安装包包含空文件路径: {}", raw));
    }
    Ok(clean)
}

struct TempFilesGuard(Vec<PathBuf>);

impl TempFilesGuard {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn track(&mut self, path: PathBuf) {
        self.0.push(path);
    }

    fn release(&mut self, path: &Path) {
        self.0.retain(|p| p != path);
    }
}

impl Drop for TempFilesGuard {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

struct ServiceRestartGuard {
    services: Vec<String>,
}

impl ServiceRestartGuard {
    fn new(initial: Vec<String>) -> Self {
        Self { services: initial }
    }

    fn extend_unique(&mut self, extra: Vec<String>) {
        for svc in extra {
            if !self
                .services
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&svc))
            {
                self.services.push(svc);
            }
        }
    }

    fn take_all(&mut self) -> Vec<String> {
        std::mem::take(&mut self.services)
    }
}

impl Drop for ServiceRestartGuard {
    fn drop(&mut self) {
        if !self.services.is_empty() {
            let _ = crate::win32_ops::restart_services_after_update(&self.services);
        }
    }
}

fn open_output_file_with_retry(
    dest_path: &Path,
    rel_path: &str,
    kill_locked_processes: bool,
    target_install_dir: &Path,
    candidate_files: &[String],
    progress_tx: Option<&Sender<InstallProgressEvent>>,
) -> Result<File, String> {
    let mut create_res = File::create(dest_path);
    if create_res.is_err() && kill_locked_processes {
        for _ in 0..6 {
            let killed = crate::win32_ops::terminate_running_target_processes(
                target_install_dir,
                candidate_files,
            );
            if let Some(tx) = progress_tx {
                for msg in killed {
                    let _ = tx.send(InstallProgressEvent::KillingProcesses(msg));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
            create_res = File::create(dest_path);
            if create_res.is_ok() {
                break;
            }
        }
    }

    create_res.map_err(|e| {
        if e.raw_os_error() == Some(32) || e.raw_os_error() == Some(5) {
            format!(
                "目标文件被正在运行的进程占用 ({})，请关闭占用进程或点击下方“结束占用进程并重试”。({})",
                rel_path, e
            )
        } else {
            format!("无法写入目标文件 {}: {}", rel_path, e)
        }
    })
}

fn stream_entry_to_file<R: Read>(
    lzma_reader: &mut R,
    entry: &FileEntryMetadata,
    dest_path: &Path,
    chunk_buf: &mut [u8],
    open_file: impl FnOnce() -> Result<File, String>,
) -> Result<(), String> {
    let entry_rel_path = entry.relative_path.as_str();
    let uncompressed_size = entry.uncompressed_size;
    let expected_crc = entry.crc32;
    if entry.bcj_filtered {
        let size_usize = usize::try_from(uncompressed_size).map_err(|_| {
            format!(
                "文件 {} 体积 ({} B) 超出当前平台 BCJ 内存解码限制",
                entry_rel_path, uncompressed_size
            )
        })?;
        let mut raw_buf = vec![0u8; size_usize];
        lzma_reader
            .read_exact(&mut raw_buf)
            .map_err(|e| format!("从 LZMA2 固实流解压文件 {} 失败: {}", entry_rel_path, e))?;
        bcj_x86_decode(&mut raw_buf);

        let mut hasher = Hasher::new();
        hasher.update(&raw_buf);
        let actual_crc = hasher.finalize();
        if actual_crc != expected_crc {
            return Err(format!(
                "文件 {} 完整性校验失败 (CRC32 不匹配: 期望 {:08X}, 实际 {:08X})",
                entry_rel_path, expected_crc, actual_crc
            ));
        }

        let mut out_f = open_file()?;
        out_f
            .write_all(&raw_buf)
            .map_err(|e| format!("写入文件 {} 失败: {}", entry_rel_path, e))?;
        return Ok(());
    }

    // Stream non-BCJ entries directly from LZMA2 into disk with incremental CRC32 verification.
    let out_f = open_file()?;
    let mut writer = BufWriter::with_capacity(STREAM_BUF_SIZE, out_f);
    let mut hasher = Hasher::new();
    let mut remaining = uncompressed_size;

    while remaining > 0 {
        let to_read = (remaining as usize).min(chunk_buf.len());
        lzma_reader
            .read_exact(&mut chunk_buf[..to_read])
            .map_err(|e| format!("从 LZMA2 固实流解压文件 {} 失败: {}", entry_rel_path, e))?;
        hasher.update(&chunk_buf[..to_read]);
        if let Err(e) = writer.write_all(&chunk_buf[..to_read]) {
            drop(writer);
            let _ = fs::remove_file(dest_path);
            return Err(format!("写入文件 {} 失败: {}", entry_rel_path, e));
        }
        remaining -= to_read as u64;
    }

    if let Err(e) = writer.flush() {
        drop(writer);
        let _ = fs::remove_file(dest_path);
        return Err(format!("刷新文件 {} 失败: {}", entry_rel_path, e));
    }
    drop(writer);

    let actual_crc = hasher.finalize();
    if actual_crc != expected_crc {
        let _ = fs::remove_file(dest_path);
        return Err(format!(
            "文件 {} 完整性校验失败 (CRC32 不匹配: 期望 {:08X}, 实际 {:08X})",
            entry_rel_path, expected_crc, actual_crc
        ));
    }

    Ok(())
}

/// Extract all packaged files from the Solid LZMA2 stream inside `installer_exe_path` into `target_install_dir`.
pub fn extract_package_files(
    installer_exe_path: &Path,
    manifest: &PackageManifest,
    target_install_dir: &Path,
    kill_locked_processes: bool,
    progress_tx: Option<&Sender<InstallProgressEvent>>,
) -> Result<Vec<String>, String> {
    extract_package_files_with_context(
        installer_exe_path,
        manifest,
        target_install_dir,
        kill_locked_processes,
        progress_tx,
        None,
        Vec::new(),
    )
}

/// Extended extractor accepting an already-parsed `NyanFooter` (avoiding redundant manifest decompression)
/// and any `pre_stopped_services` stopped earlier by an interactive conflict prompt.
pub fn extract_package_files_with_context(
    installer_exe_path: &Path,
    manifest: &PackageManifest,
    target_install_dir: &Path,
    kill_locked_processes: bool,
    progress_tx: Option<&Sender<InstallProgressEvent>>,
    known_footer: Option<NyanFooter>,
    pre_stopped_services: Vec<String>,
) -> Result<Vec<String>, String> {
    let mut service_guard = ServiceRestartGuard::new(pre_stopped_services);
    let mut temp_files_guard = TempFilesGuard::new();

    let mut archive_file =
        File::open(installer_exe_path).map_err(|e| format!("无法打开安装包文件: {}", e))?;

    let footer = if let Some(f) = known_footer {
        f
    } else {
        read_package_from_exe(installer_exe_path)
            .map_err(|e| format!("读取安装包尾标失败: {}", e))?
            .ok_or_else(|| "安装包尾标损坏或格式不受支持".to_string())?
            .0
    };

    // 1. Pre-check Prerequisite rules:
    //    - PromptAndAbort rules fail fast before touching disk
    //    - RunBundledExe rules determine which bundled installers need extraction to %TEMP%
    let mut needed_bundled_prereqs: Vec<(usize, String, PathBuf)> = Vec::new();
    for (rule_idx, rule) in manifest.config.prerequisites.iter().enumerate() {
        if !rule.enabled {
            continue;
        }
        let passed =
            crate::win32_ops::evaluate_prereq_condition(&rule.condition, Some(target_install_dir));
        if !passed {
            match rule.action {
                PrereqAction::PromptAndAbort {
                    ref message,
                    ref download_url,
                } => {
                    crate::win32_ops::prompt_prereq_abort(&rule.name, message, download_url);
                    return Err(format!("环境检测未通过 [{}]: {}", rule.name, message));
                }
                PrereqAction::RunBundledExe {
                    ref bundled_rel_path,
                    ref source_file,
                    ..
                } => {
                    let rel_key = if !bundled_rel_path.is_empty() {
                        bundled_rel_path.clone()
                    } else {
                        let fname = Path::new(source_file)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| format!("prereq_{}.exe", rule_idx));
                        format!("{}prereq_{}_{}", PREREQ_VIRTUAL_PREFIX, rule_idx, fname)
                    };
                    let safe_fname = crate::win32_ops::sanitize_filename(
                        &Path::new(&rel_key)
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| format!("prereq_{}.exe", rule_idx)),
                    );
                    let temp_dest = std::env::temp_dir().join(format!(
                        "nyan_setup_{}_{}_{}",
                        std::process::id(),
                        rule_idx,
                        safe_fname
                    ));
                    needed_bundled_prereqs.push((rule_idx, rel_key, temp_dest));
                }
                PrereqAction::RunCommand { .. } => {}
            }
        }
    }

    let mut candidate_files: Vec<String> = manifest
        .files
        .iter()
        .filter(|f| !f.relative_path.starts_with(PREREQ_VIRTUAL_PREFIX))
        .map(|f| f.relative_path.clone())
        .collect();
    if !manifest.config.main_exe.is_empty() && !candidate_files.contains(&manifest.config.main_exe)
    {
        candidate_files.push(manifest.config.main_exe.clone());
    }

    if kill_locked_processes {
        let (stopped_svcs, svc_msgs) = crate::win32_ops::stop_services_for_update(
            target_install_dir,
            &candidate_files,
            &manifest.config.services,
        );
        service_guard.extend_unique(stopped_svcs);
        if let Some(tx) = progress_tx {
            for msg in svc_msgs {
                let _ = tx.send(InstallProgressEvent::KillingProcesses(msg));
            }
        }

        let killed_msgs = crate::win32_ops::terminate_running_target_processes(
            target_install_dir,
            &candidate_files,
        );
        if let Some(tx) = progress_tx {
            for msg in killed_msgs {
                let _ = tx.send(InstallProgressEvent::KillingProcesses(msg));
            }
        }
    }

    fs::create_dir_all(target_install_dir)
        .map_err(|e| format!("无法创建目标安装目录 {}: {}", target_install_dir.display(), e))?;

    archive_file
        .seek(SeekFrom::Start(footer.data_offset))
        .map_err(|e| format!("定位固实压缩流起点失败: {}", e))?;

    let solid_stream = BufReader::with_capacity(STREAM_BUF_SIZE, archive_file)
        .take(manifest.total_compressed_bytes);
    let mut lzma_reader = LZMA2Reader::new(solid_stream, manifest.dict_size.max(4096), None);

    let total_files = manifest.files.len();
    let bytes_total = manifest.total_uncompressed_bytes.max(1);
    let mut bytes_done = 0u64;
    let mut installed_files = Vec::with_capacity(total_files);
    let mut chunk_buf = vec![0u8; STREAM_BUF_SIZE];

    for (idx, entry) in manifest.files.iter().enumerate() {
        if let Some(tx) = progress_tx {
            let _ = tx.send(InstallProgressEvent::Extracting {
                current_index: idx + 1,
                total_files,
                relative_path: entry.relative_path.clone(),
                bytes_done,
                bytes_total,
            });
        }

        // Handle bundled prerequisite files
        if entry.relative_path.starts_with(PREREQ_VIRTUAL_PREFIX) {
            if let Some((_, _, ref temp_dest)) = needed_bundled_prereqs
                .iter()
                .find(|(_, rel_key, _)| rel_key == &entry.relative_path)
            {
                let dest_clone = temp_dest.clone();
                temp_files_guard.track(dest_clone.clone());
                stream_entry_to_file(
                    &mut lzma_reader,
                    entry,
                    &dest_clone,
                    &mut chunk_buf,
                    || {
                        File::create(&dest_clone).map_err(|e| {
                            format!("释放临时前置安装包 {} 失败: {}", dest_clone.display(), e)
                        })
                    },
                )?;
            } else {
                // Prerequisite already satisfied on system -> discard stream bytes without disk write
                io::copy(
                    &mut (&mut lzma_reader).take(entry.uncompressed_size),
                    &mut io::sink(),
                )
                .map_err(|e| {
                    format!("跳过已满足的前置组件流 {} 失败: {}", entry.relative_path, e)
                })?;
            }
            bytes_done += entry.uncompressed_size;
            continue;
        }

        let clean_rel = sanitize_relative_path(&entry.relative_path)?;
        let dest_path = target_install_dir.join(&clean_rel);

        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建子目录 {} 失败: {}", parent.display(), e))?;
        }

        stream_entry_to_file(
            &mut lzma_reader,
            entry,
            &dest_path,
            &mut chunk_buf,
            || {
                open_output_file_with_retry(
                    &dest_path,
                    &entry.relative_path,
                    kill_locked_processes,
                    target_install_dir,
                    &candidate_files,
                    progress_tx,
                )
            },
        )?;

        bytes_done += entry.uncompressed_size;
        installed_files.push(clean_rel.to_string_lossy().to_string());
    }

    // 2. Execute unsatisfied Prerequisite actions (RunBundledExe & RunCommand)
    for (rule_idx, rule) in manifest.config.prerequisites.iter().enumerate() {
        if !rule.enabled {
            continue;
        }
        match rule.action {
            PrereqAction::RunBundledExe {
                ref args,
                elevate,
                wait,
                ref success_exit_codes,
                ..
            } => {
                if let Some((_, _, ref temp_exe)) = needed_bundled_prereqs
                    .iter()
                    .find(|(r_idx, _, _)| *r_idx == rule_idx)
                {
                    if let Some(tx) = progress_tx {
                        let _ = tx.send(InstallProgressEvent::RunningPrerequisite(
                            rule.name.clone(),
                        ));
                    }
                    let exec_res = crate::win32_ops::execute_prereq_command(
                        &rule.name,
                        &temp_exe.to_string_lossy(),
                        args,
                        elevate,
                        wait,
                        success_exit_codes,
                        Some(target_install_dir),
                    );
                    if wait {
                        let _ = fs::remove_file(temp_exe);
                        temp_files_guard.release(temp_exe);
                    } else {
                        // Do not delete an async child installer while it is still running;
                        // schedule cleanup on next reboot instead.
                        let exe_w = crate::win32_ops::to_wide(&temp_exe.to_string_lossy());
                        unsafe {
                            let _ = MoveFileExW(
                                PCWSTR(exe_w.as_ptr()),
                                PCWSTR::null(),
                                MOVEFILE_DELAY_UNTIL_REBOOT,
                            );
                        }
                        temp_files_guard.release(temp_exe);
                    }
                    exec_res?;
                }
            }
            PrereqAction::RunCommand {
                ref program,
                ref args,
                elevate,
                wait,
                ref success_exit_codes,
            } => {
                let passed = crate::win32_ops::evaluate_prereq_condition(
                    &rule.condition,
                    Some(target_install_dir),
                );
                if !passed {
                    if let Some(tx) = progress_tx {
                        let _ = tx.send(InstallProgressEvent::RunningPrerequisite(
                            rule.name.clone(),
                        ));
                    }
                    crate::win32_ops::execute_prereq_command(
                        &rule.name,
                        program,
                        args,
                        elevate,
                        wait,
                        success_exit_codes,
                        Some(target_install_dir),
                    )?;
                }
            }
            PrereqAction::PromptAndAbort { .. } => {}
        }
    }

    let services_to_restart = service_guard.take_all();
    if !services_to_restart.is_empty() {
        let restart_msgs = crate::win32_ops::restart_services_after_update(&services_to_restart);
        if let Some(tx) = progress_tx {
            for msg in restart_msgs {
                let _ = tx.send(InstallProgressEvent::KillingProcesses(msg));
            }
        }
    }

    Ok(installed_files)
}
