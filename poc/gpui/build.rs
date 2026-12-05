//! 把仓库根的 `AstraDock.ico` 嵌进本 crate 的 Windows 可执行文件（无第三方依赖）。
//!
//! # 做什么
//!
//! 1. 生成含根图标和 Cargo 版本信息的 `.rc`；
//! 2. 调系统 Windows SDK 自带的 `rc.exe` 编成 `.RES`；
//! 3. 把该 `.RES` 作为**全局**链接参数交给本 crate 的所有可执行目标（产品 EXE、
//!    集成测试、lib 单元测试 harness）。
//!
//! RT_MANIFEST 由 GPUI 的 `windows-manifest`
//! feature 已经往产物里放了一份 DPI/Common-Controls manifest：实测
//! `poc/gpui/target/release/astradock-gpui-prototype.exe` 的 RT_MANIFEST(1) 存在，
//! 与本次追加的 RT_GROUP_ICON(1) / RT_ICON(1) 同时出现在同一个 PE 里，互不覆盖
//! （「图标 .RES + manifest .RES 各一份分别链接」的组合也单独验证过：两者都在，
//! 程序正常启动）。这里刻意不写 manifest，避免与依赖方争同一份资源 —— 一个
//! 可执行文件里出现**两个** RT_MANIFEST 才是问题，而那不是本脚本会造成的。
//!
//! # 为什么不用 `embed-resource` / `winres`
//!
//! spec §3 钉死了依赖：不新增第三方包。`rc.exe` 是 Windows SDK 的一部分，
//! 用 `std::process::Command` 直接调用即可，不安装任何东西、不改全局 PATH。
//! `poc/native/build.rs` 用同一手法并把"必须真的编译+链接"验证过了；本脚本
//! 保留同样的图标与 VERSIONINFO 资源路径。
//!
//! # 失败策略
//!
//! 找不到 `rc.exe`、`rc.exe` 返回非零、产物为空 —— 全部让构建失败。
//! 宁可构建失败并打印搜索过的路径，也不产出"看起来构建成功、EXE 却没图标"的
//! 二进制：那种假成功只能在真机上靠肉眼发现。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// 图标资源 id。必须与 `src/services/product_win32.rs` 的
/// `APP_ICON_RESOURCE_ID` 一致。
///
/// 这个数字出现在两处（`.rc` 里的 `1 ICON`、Rust 里的 `LoadImageW` 参数），
/// 不一致时**不会有任何报错**：`rc.exe` 照常编译、链接照常成功、托盘照常注册，
/// 只是取不到图标。因此这里把它同时写进 `cargo:rustc-env`，由 Rust 侧
/// `env!()` 读回并在编译期断言（见 `product_win32::APP_ICON_RESOURCE_ID`）。
pub const ICON_RESOURCE_ID: u32 = 1;

/// 该常量通过 `cargo:rustc-env` 暴露给 Rust 侧的变量名。
const ICON_ID_ENV: &str = "ASTRADOCK_APP_ICON_RESOURCE_ID";

/// 图标原件相对仓库根的文件名。
const ICON_REL_TO_REPO_ROOT: &str = "AstraDock.ico";

/// 显式钉住 `rc.exe` 的环境变量（多 SDK 共存时的逃生口）。
const RC_OVERRIDE_ENV: &str = "ASTRADOCK_RC";

fn main() {
    // 只在 Windows + MSVC 目标上做资源嵌入。其他目标（或 `cargo check` 在
    // 非 Windows host 上跑）没有 `rc.exe`，也不该为一份 PE 资源失败。
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os != "windows" {
        return;
    }
    // GNU 工具链用 windres，与 `rc.exe` 的 .RES 不兼容；本 crate 只承诺 MSVC。
    if target_env != "msvc" {
        println!(
            "cargo:warning=目标工具链是 {target_env}，跳过 PE 图标嵌入（本项目只为 MSVC 构建交付产物）"
        );
        return;
    }

    if let Err(error) = run() {
        // 用 panic 而不是 exit：Cargo 会把 panic 信息连同
        // "failed to run custom build command" 一起打印，定位更直接。
        panic!("图标资源构建失败：{error}");
    }
}

fn run() -> Result<(), String> {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR")
            .map_err(|_| "缺少 CARGO_MANIFEST_DIR（本脚本只能在 Cargo 构建中运行）".to_string())?,
    );
    let out_dir = PathBuf::from(
        env::var("OUT_DIR").map_err(|_| "缺少 OUT_DIR（本脚本只能在 Cargo 构建中运行）".to_string())?,
    );

    let icon_path = icon_source(&manifest_dir)?;

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", icon_path.display());
    // 版本/包名变化不改变图标，但 Cargo.toml 改动会改变 target 目录布局，
    // 顺手让它触发重建，避免"换了 profile 却复用旧 OUT_DIR"的错觉。
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-env-changed={RC_OVERRIDE_ENV}");

    // 资源 id 的**唯一真相**在这里，Rust 侧通过 env! 读回并断言一致。
    println!("cargo:rustc-env={ICON_ID_ENV}={ICON_RESOURCE_ID}");

    let rc_text = render_rc(&icon_path)?;
    let rc_path = out_dir.join("astradock_gpui_app.rc");
    let res_path = out_dir.join("astradock_gpui_app.res");
    fs::write(&rc_path, rc_text.as_bytes())
        .map_err(|e| format!("写出 {} 失败：{e}", rc_path.display()))?;

    let rc_exe = find_rc()?;
    // 参数一律走 Command::arg（不经 shell）：路径含空格/中文时不会被重新分词。
    let output = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_path)
        .arg(&rc_path)
        .output()
        .map_err(|e| format!("无法执行 {}：{e}", rc_exe.display()))?;

    if !output.status.success() {
        return Err(format!(
            "rc.exe 编译资源失败（退出码 {:?}）\n  命令：{} /nologo /fo <{}> <{}>\n  stdout: {}\n  stderr: {}",
            output.status.code(),
            rc_exe.display(),
            res_path.display(),
            rc_path.display(),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim(),
        ));
    }

    // 产物必须真实存在且非空 —— rc.exe 返回 0 但没写文件的情况不放过。
    let meta = fs::metadata(&res_path)
        .map_err(|e| format!("rc.exe 返回成功但找不到产物 {}：{e}", res_path.display()))?;
    if meta.len() == 0 {
        return Err(format!("rc.exe 产出空文件：{}", res_path.display()));
    }

    if res_path.to_string_lossy().contains(' ') {
        println!(
            "cargo:warning=资源文件路径含空格：{}（若链接失败，请把 target 目录移到不含空格的路径）",
            res_path.display()
        );
    }

    // 链接参数：**只发一条全局** `rustc-link-arg`。
    //
    // 三种写法的覆盖面（本机实测，与归档原生 build.rs 结论一致）：
    //
    // | 写法 | 产品 EXE | `tests/*.rs` 集成测试 | lib 的单元测试 harness |
    // |---|---|---|---|
    // | `rustc-link-arg-bins` | 有 | 无 | 无 |
    // | `rustc-link-arg-tests` | 无 | 有 | **无** |
    // | `rustc-link-arg`（全局） | 有 | 有 | 有 |
    //
    // 为什么要覆盖 lib 的单元测试：`src/services/product_win32.rs` 的图标测试住在
    // 那里（它们要调 `module_handle()` 等私有函数）。Cargo 的 `<kind>` 取值里没有
    // 「lib 的 test 变体」，所以精确到「只发给单元测试」做不到。
    //
    // 两条附带的实测事实：
    //
    // 1. 同一个 .RES 被链接两次会失败：`CVT1100: 资源重复。类型: ICON，名称: 1` +
    //    `LNK1123`。所以不能再补 `-bins` / `-tests`。
    // 2. 指向不存在目标的 `-bins` / `-tests` 是**指令错误**（"does not have a bin
    //    target"），会让 `cargo test` 在没有 bin 的 crate 上直接失败。
    //
    // 代价：rlib 的链接参数里也会有这条 .RES。rlib 是静态归档，rustc 生成它时
    // **不执行链接**，`-C link-arg` 没有接收者，实测无副作用。
    println!("cargo:rustc-link-arg={}", res_path.display());
    Ok(())
}

/// 生成 `.rc` 文本（只含图标一条声明）。
fn render_rc(icon: &Path) -> Result<String, String> {
    let path = rc_escape(icon);
    if path.contains('"') {
        // 路径里带引号时 rc 语法无法表达（Windows 文件名合法但极端少见）。
        // 与其产出一个静默错位的资源，不如让构建失败并说清楚。
        return Err(format!(
            "图标路径含双引号，无法写进 .rc 语法：{}",
            icon.display()
        ));
    }
    let version = [
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR"),
        env!("CARGO_PKG_VERSION_PATCH"),
        "0",
    ].map(|part| part.parse::<u16>().map_err(|_| format!("无法写入 Windows 版本号 {part}")));
    let [major, minor, patch, revision] = version;
    let parts = [major?, minor?, patch?, revision?].map(|part| part.to_string());
    let numeric = parts.join(",");
    let dotted = parts.join(".");
    Ok(format!(r#"
#pragma code_page(65001)
{ICON_RESOURCE_ID} ICON "{path}"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "FileDescription", "AstraDock"
            VALUE "FileVersion", "{dotted}"
            VALUE "ProductName", "AstraDock"
            VALUE "ProductVersion", "{dotted}"
            VALUE "InternalName", "AstraDock"
            VALUE "OriginalFilename", "AstraDock.exe"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#))
}

/// 定位图标原件：仓库根的 `AstraDock.ico`（`poc/gpui` 上溯两级）。
///
/// 固定指向开发者纳管的原件，**不复制、不重绘、不缩放**：复制一份会让
/// "改了根图标但 EXE 没变"重新变成可能；直接引用则 `rerun-if-changed` 天然生效。
fn icon_source(manifest_dir: &Path) -> Result<PathBuf, String> {
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| {
            format!(
                "无法从 CARGO_MANIFEST_DIR={} 上溯两级到仓库根",
                manifest_dir.display()
            )
        })?;
    let icon = repo_root.join(ICON_REL_TO_REPO_ROOT);
    if !icon.is_file() {
        return Err(format!(
            "找不到图标原件 {}\n  仓库根被判定为：{}\n  该文件是开发者纳管的唯一图标，本构建步骤不会生成或替代它。",
            icon.display(),
            repo_root.display()
        ));
    }
    Ok(icon)
}

/// `.rc` 字符串字面量里的路径：反斜杠双写。
///
/// 不双写时 `rc.exe` 会把 `D:\00example` 里的 `\0` 当成 NUL 转义，
/// 实测报错 `RC2135: file not found: D`。
fn rc_escape(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "\\\\")
}

/// 找系统 Windows SDK 的 `rc.exe`。
///
/// 顺序：环境变量覆盖 → Developer Command Prompt 变量 → `Windows Kits\10\bin\*`
/// 里版本号最大的一份。都找不到就失败并列出搜索过的路径。
fn find_rc() -> Result<PathBuf, String> {
    let mut tried: Vec<String> = Vec::new();

    if let Ok(raw) = env::var(RC_OVERRIDE_ENV) {
        let path = PathBuf::from(&raw);
        if path.is_file() {
            return Ok(path);
        }
        // 显式指定却无效 → **硬失败**，不静默回退到自动搜索：回退会让人以为
        // 用的就是指定的那份 SDK。要回退就删掉这个变量。
        return Err(format!(
            "{RC_OVERRIDE_ENV}={} 指向的不是一个存在的文件。\n  该变量用于显式钉住 rc.exe，按它的语义不会回退到自动搜索。",
            path.display()
        ));
    }

    let arch = target_arch_dir();

    if let (Ok(sdk), Ok(ver)) = (env::var("WindowsSdkDir"), env::var("WindowsSDKVersion")) {
        let candidate = Path::new(&sdk)
            .join("bin")
            .join(ver.trim_end_matches('\\'))
            .join(arch)
            .join("rc.exe");
        if candidate.is_file() {
            return Ok(candidate);
        }
        tried.push(candidate.display().to_string());
    }

    for kits_root in windows_kits_roots() {
        let bin = kits_root.join("bin");
        let Ok(entries) = fs::read_dir(&bin) else {
            tried.push(format!("{}（不可读）", bin.display()));
            continue;
        };

        let mut versions: Vec<(Vec<u32>, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("10.") {
                continue;
            }
            let candidate = entry.path().join(arch).join("rc.exe");
            if candidate.is_file() {
                versions.push((version_key(&name), candidate));
            } else {
                tried.push(candidate.display().to_string());
            }
        }
        versions.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((_, best)) = versions.pop() {
            return Ok(best);
        }
    }

    Err(format!(
        "找不到 Windows SDK 的资源编译器 rc.exe。\n  已尝试（按优先级）：\n{}\n  处理方式（任选其一，不要改用第三方 crate 或伪造图标）：\n    1) 安装 Windows 10/11 SDK（含 Resource Compiler）；\n    2) 若有多个 SDK，用环境变量 {RC_OVERRIDE_ENV}=<rc.exe 绝对路径> 指定。",
        tried
            .iter()
            .map(|t| format!("    - {t}"))
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

/// `%ProgramFiles(x86)%\Windows Kits\10` 一类的候选根目录。
fn windows_kits_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(pf86) = env::var("ProgramFiles(x86)") {
        roots.push(Path::new(&pf86).join("Windows Kits").join("10"));
    }
    if let Ok(pf) = env::var("ProgramFiles") {
        roots.push(Path::new(&pf).join("Windows Kits").join("10"));
    }
    roots
}

/// 目标架构对应的 SDK `bin` 子目录名（rc.exe 与目标 CPU 无关，取同名那份即可）。
fn target_arch_dir() -> &'static str {
    match env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default().as_str() {
        "aarch64" => "arm64",
        "x86" | "i686" => "x86",
        _ => "x64",
    }
}

/// `10.0.22621.0` → `[10, 0, 22621, 0]`，用于取最大值。
fn version_key(name: &str) -> Vec<u32> {
    name.split('.').map(|s| s.parse().unwrap_or(0)).collect()
}
