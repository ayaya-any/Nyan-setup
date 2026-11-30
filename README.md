<p align="center">
  <img src="resources/icons/app-256.png" width="112" alt="Nyan Setup Icon" />
</p>

# Nyan Setup

基于 Rust 与 Win32 Direct2D 的轻量级 Windows 软件安装与打包工具。采用静态链接，无运行时依赖，提供可视化设计器（Studio）与命令行打包工具，生成单文件自解压安装包。

## 特性

- **零外部依赖与极致轻量化**：基于 Rust 与 Win32 原生 API 开发，采用静态 CRT 链接（`+crt-static`），无需安装 Visual C++ 运行库或 .NET 环境；图标全矢量几何缓存渲染且 PE 资源去重，独立可执行文件体积仅约 1.04 MB。
- **现代化图形界面**：基于 Direct2D 与 DirectWrite 矢量渲染，支持 Fluent 风格设计、暗色主题、IME 输入法候选框跟随与异步后台安装/卸载，界面全程不阻塞。
- **高压缩率流式归档**：内置 x86 BCJ 指令预处理与固实 Solid LZMA2 字典压缩，非 PE 大文件采用 256 KiB 分块流式读写与增量 CRC32 校验、临时文件原子替换输出，大幅降低打包与解包峰值内存。
- **单执行文件架构与安全防护**：安装包采用自解压 Stub + 固实压缩流 + 尾部清单架构，单个可执行文件即可独立运行；严格拦截归档与卸载清单路径穿越（含 Windows 盘符注入与 `..` 越界），安装向导与卸载器共用目录安全校验规则（阻止写入系统目录与盘符根，放行 `D:\MyApp` 等独立应用目录）。
- **原创图标与 PE 资源动态注入**：内置原创 Q 版二次元赛璐璐透明异形图标（`resources/app.ico`，含 16–256px 共 7 帧及 `resources/icons/app-{16..1024}.png` 全尺寸母版），界面标题栏、向导卡片与可执行文件共用同一 PE 图标资源；支持打包时指定自定义 `.ico` 图标，通过 Windows UpdateResource API 自动重构替换安装包与卸载程序的 PE 图标资源。
- **前置环境检测与部署**：支持在打包时声明注册表键值检测（`HKLM` / `HKCU` / `HKCR` / `HKU`、32/64 位视图、`REG_EXPAND_SZ`/`REG_MULTI_SZ`）或系统文件及 PE 版本（`VS_FIXEDFILEINFO`）校验规则；支持全量 Windows `%VAR%` 环境变量展开；条件不满足时可自动解压并静默执行随包附带的运行库（如 `vc_redist.x64.exe`）、运行自定义命令或安全弹窗引导（仅放行 `http://`/`https://` 链接）。
- **进程冲突检测与 Windows 系统服务联动**：
  - 集成 Windows Restart Manager (`Rstrtmgr.dll`) 与句柄锁检测，精准定位占用目标目录 `.exe` / `.dll` 的进程与服务，支持打包配置 `auto_kill`（自动结束占用进程）或 `prompt_user`（弹出交互式占用提示窗），并内建受保护系统关键进程（`explorer.exe`、`svchost.exe`、`RmCritical` 等）与共享服务宿主防误杀保护；
  - **Windows 服务全生命周期管理**：自动扫描 `HKLM\SYSTEM\CurrentControlSet\Services` 中 `ImagePath`（及 NSSM `Parameters\Application`、`AppDirectory`、`AppParameters`）指向安装目录的系统服务，并支持在配置中显式声明 `services`；覆盖更新时自动停止运行中的服务、覆写文件后（含异常回滚时）自动恢复启动（管理员组账户同进程提权，只请求一次 UAC）；卸载时自动停止服务并调用 `DeleteService` 由 SCM 安全注销，非管理员运行时按需请求 UAC 提权。
- **深度卸载清理与静默卸载**：
  - 支持图形向导卸载及命令行静默卸载（`unins000.exe --uninstall <目录> --quiet` 或 `/S`）；
  - 自动停止并删除关联系统服务，安全终止安装目录内运行的目标进程；
  - 递归清理已追踪的安装文件与空子目录，结合安全目录校验机制仅在目录为空时移除安装根目录（保留用户自建数据）；
  - 彻底清理系统注册表残留（均带路径边界与 WoW64 视图校验），覆盖应用卸载项、App Paths、开始菜单磁贴属性树（TileProperties）、音量合成器缓存（Audio PolicyConfig）、MuiCache、自启动与启动任务管理项等。

## 运行环境与依赖要求

- 操作系统：Windows 10 / Windows 11（x86_64）
- 构建工具：Rust 1.88+（需 MSVC 工具链及 Windows SDK）

## 编译与构建

```powershell
# 编译 Release 版本
cargo build --release

# 运行全套单元与集成测试
cargo test --release
```

## 使用说明

### 1. 可视化打包设计器（Studio）

直接运行生成的二进制文件，将启动可视化设计器界面：

```powershell
.\target\release\nyan-setup.exe
```

在 Studio 中可配置应用名称、版本号、默认安装路径、桌面与开始菜单快捷方式、可执行程序图标，并实时构建输出安装包。

### 2. 命令行打包

使用 `init-config` 生成模板配置，并通过 `pack` 子命令执行自动化打包（详细字段说明请参考 [命令行配置文件打包操作文档](docs/CLI_PACKAGING_GUIDE.md)）：

```powershell
# 查看帮助或版本信息（PowerShell 下建议加 | Out-Default 同步输出）
nyan-setup.exe --help | Out-Default
nyan-setup.exe --version | Out-Default

# 生成模板配置文件 package.json
nyan-setup.exe init-config package.json | Out-Default

# 使用配置文件打包
nyan-setup.exe pack --config package.json | Out-Default

# 指定自定义图标打包
nyan-setup.exe pack --config package.json --icon resources\app.ico | Out-Default

# 静默卸载已安装应用
unins000.exe --uninstall "C:\Users\admin\AppData\Local\Programs\ExampleApp" --quiet
```

配置文件示例（`package.json`）：

```json
{
  "app_name": "示例应用程序",
  "app_id": "com.example.app",
  "app_version": "1.0.0",
  "publisher": "Example Team",
  "main_exe": "app.exe",
  "default_install_dir": "%LOCALAPPDATA%\\Programs\\ExampleApp",
  "source_dir": "./build_output",
  "output_exe": "./dist/ExampleApp_Setup.exe",
  "create_desktop_shortcut": true,
  "create_start_menu_shortcut": true,
  "process_conflict_policy": "auto_kill",
  "services": [],
  "prerequisites": [
    {
      "name": "Microsoft VC++ 2015-2022 运行库 (x64)",
      "enabled": true,
      "condition": {
        "kind": "registry",
        "root": "hklm",
        "subkey": "SOFTWARE\\Microsoft\\VisualStudio\\14.0\\VC\\Runtimes\\x64",
        "value_name": "Installed",
        "arch_view": "x64",
        "operator": "equals",
        "expected": "1"
      },
      "action": {
        "kind": "run_bundled_exe",
        "source_file": "./redist/vc_redist.x64.exe",
        "args": "/install /quiet /norestart",
        "elevate": true,
        "wait": true,
        "success_exit_codes": [0, 1638, 3010]
      }
    }
  ]
}
```

### 3. 构建演示示例

工程内置演示程序生成器，可一键生成示例源码并打包出独立安装包：

```powershell
cargo run --release -- build-demo
```

构建产物将输出至 `dist/NyanStudioApp_Setup.exe`。

## 项目结构

```text
Nyan-setup/
├── .cargo/               # 编译器静态链接配置 (+crt-static)
├── .github/workflows/    # GitHub Actions CI（格式/Clippy/测试）与 Tag 自动发版工作流
├── docs/                 # 详细打包与命令行配置操作指南
├── resources/            # 原创 Q 版赛璐璐应用图标与 PE 资源脚本
│   ├── app.ico           # Windows 多分辨率图标（16/24/32/48/64/128 DIB + 256 PNG）
│   ├── app.rc            # Windows 资源编译脚本
│   └── icons/            # 全尺寸透明异形 PNG 图标（app-16.png ~ app-1024.png）
├── src/
│   ├── main.rs           # 程序主入口与运行模式路由
│   ├── cli.rs            # 命令行子命令实现 (init-config, pack, build-demo)
│   ├── icon.rs           # ICO 格式解析与 PE 资源动态替换
│   ├── d2d/              # Direct2D / DirectWrite 渲染引擎、配色与通用控件
│   ├── package/          # Solid LZMA2 + BCJ 固实压缩与流式解包引擎
│   ├── gui_installer/    # 安装器向导与卸载器向导 GUI
│   ├── gui_studio/       # 可视化 Studio 打包设计器 GUI
│   └── win32_ops/        # Win32 系统接口、SCM 服务管理、进程检测与注册表清理
├── build.rs              # Windows 资源编译脚本
└── Cargo.toml            # 项目配置与依赖定义
```

## 许可证

本项目采用 MIT 许可证。详情请参阅相关授权说明。
