# AstraDock

AstraDock 是 Windows 11 的桌面快捷启动栏。它常驻在桌面壁纸之上，普通应用窗口可以覆盖它，也可以用快捷键临时唤出。当前代码对应 **1.16.1**，使用 Rust 和 GPUI 0.2.2。

[下载 Windows x64 便携预览版](https://github.com/101011001101Q/AstraDock/releases/tag/v1.16.1)

![AstraDock 隔离运行预览，使用 12 个示例槽位](docs/dock-preview.png)

## 从哪里开始

| 内容 | 位置 |
| --- | --- |
| 应用源码 | [poc/gpui/src](poc/gpui/src) |
| Dock 布局和交互 | [dock](poc/gpui/src/dock) |
| 设置窗口 | [settings](poc/gpui/src/settings) |
| Windows 桌面集成 | [windows](poc/gpui/src/windows) |
| 集成测试 | [poc/gpui/tests](poc/gpui/tests) |
| 依赖与构建目标 | [Cargo.toml](poc/gpui/Cargo.toml) |

## 功能

- 按显示器配置快捷启动栏，支持悬停放大、拖拽排序和自动隐藏。
- 一个图标可以启动单个应用，也可以组合启动多个程序。
- 设置页支持批量拖入快捷方式、调整外观，以及导入和导出本地配置。

## 从源码构建

在 Windows x64 上准备 Rust MSVC 工具链、Visual Studio C++ Build Tools 和 Windows SDK。从仓库根目录执行以下命令。

~~~powershell
cargo build --release --locked --manifest-path poc/gpui/Cargo.toml
~~~

生成的程序位于 poc/gpui/target/release/astradock-gpui-prototype.exe。

## 下载和使用

[下载 Windows x64 便携版](https://github.com/101011001101Q/AstraDock/releases/tag/v1.16.1)。解压后双击 AstraDock.exe，从系统托盘打开设置或退出。首次使用时在设置中启用需要的显示器并添加快捷方式。

## 许可与资源

原创代码和本仓库生成的图案采用 [MIT 许可证](LICENSE)。数字圈、星芒与程序图标可以使用 [绘制脚本](tools/draw_assets.py) 重新生成。依赖使用各自的许可证，发行包附带第三方声明。
