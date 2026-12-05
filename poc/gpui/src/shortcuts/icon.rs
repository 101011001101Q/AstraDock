//! 路径到 RGBA 图标：Shell 图标提取与纯像素工具。
//!
//! # 图标回退顺序
//!
//! 1. IShellItemImageFactory::GetImage —— 内容最好的一档（能给真 256 图），且不受
//!    进程 DPI 影响。
//! 2. PrivateExtractIconsW —— 能指定尺寸，但**在 user32 而不是 shell32**；非原生档
//!    会被系统缩放（alpha 会掉到 254）。
//! 3. ExtractIconExW —— 尺寸由 SM_CXICON 决定，**随 DPI 变**，只能当兜底。
//! 4. SHGetFileInfoW —— 通用 Shell 文件图标，尺寸只有 32/16。
//! 5. LoadIconW —— 现有文件的 Windows 通用图标。
//!
//! 提取失败会保留各级原因，供调用方显示反馈。
//!
//! # alpha 语义：直通，未预乘
//!
//! GetDIBits 请求 32bpp 时给的是 BGRA，这里只换 R/B 序，**不碰 alpha**。老式图标
//! （以及单色图标）没有 alpha 通道，用 AND mask 反推：mask 为 1 的位置透明。
//!
//! # 路径规范化为什么不用 canonicalize
//!
//! 1. 它要求路径**存在** —— 我们要在文件被删后仍能规范化（target_exists 为 false
//!    的绑定也要能算缓存键）；
//! 2. 它在 Windows 上返回 verbatim 前缀，而 IShellItemImageFactory 对 verbatim
//!    路径的行为未验证；
//! 3. 它解析符号链接与 8.3 短名，会让缓存键随链接目标变化。

use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HGDIOBJ, ReleaseDC,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::UI::Shell::{
    ExtractIconExW, IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW,
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, LoadIconW, PrivateExtractIconsW, HICON, ICONINFO, IDI_APPLICATION,
};

/// 请求超过这个尺寸，Shell 只是把 256 放大，没有额外信息。
pub const MAX_NATIVE_SIZE: u32 = 256;

/// RPC_E_CHANGED_MODE：本线程已被别人初始化成另一个 apartment。
///
/// **不是失败**。调用方若是 MTA，我们再请求 STA 就会拿到它；此时照常调用，但
/// **不能** CoUninitialize —— 那是别人的引用计数。
pub const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

/// PrivateExtractIconsW 的路径上限（MAX_PATH）。超长的会被静默截断成**另一个
/// 文件的路径** —— 这是最坏的一种失败：不报错，返回别人的图标。所以宁可跳过这一
/// 级（后面还有两级）。
const MAX_PRIVATE_EXTRACT_PATH: usize = 259;

// ---------------------------------------------------------------------------
// 结果类型
// ---------------------------------------------------------------------------

/// 一张 RGBA 图。**alpha 直通，未预乘**。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    /// 长度恒为 width * height * 4，通道序 R,G,B,A。
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// 构造并校验长度。
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        if pixels.len() != (width as usize) * (height as usize) * 4 {
            return None;
        }
        Some(Self {
            width,
            height,
            pixels,
        })
    }

    /// 有多少像素的 alpha 非 0（「不透明」的宽松口径，含半透明）。
    pub fn opaque_count(&self) -> u64 {
        self.pixels.chunks_exact(4).filter(|p| p[3] != 0).count() as u64
    }

    /// 不同的 alpha 取值个数。1 表示全透明或全不透明。
    pub fn alpha_levels(&self) -> usize {
        let mut seen = [false; 256];
        for p in self.pixels.chunks_exact(4) {
            seen[p[3] as usize] = true;
        }
        seen.iter().filter(|x| **x).count()
    }

    /// 「预乘 alpha」判据下违反 RGB 不大于 A 的像素数。
    ///
    /// **这是 alpha 直通的唯一可靠判据**：若返回的图已经预乘过，那么每个通道必然
    /// 不大于 alpha；只要出现大批违反，就证明是直通存储。反过来**不能**用它证明
    /// 「已预乘」：全不透明图标违反数恒为 0，但那只是因为没有半透明像素。
    pub fn premul_violations(&self) -> u64 {
        self.pixels
            .chunks_exact(4)
            .filter(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3])
            .count() as u64
    }

    /// 像素总数。
    pub fn area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// 非零 alpha 内容的包围盒 (x0, y0, x1, y1)，右/下边界**包含**。
    ///
    /// 全透明返回 None。这是「占比裁切」的输入 —— Shell 对小图标程序会居中留白
    /// （实测内容只占 19%），所以要按内容包围盒裁，不是按画布尺寸。
    pub fn opaque_bbox(&self) -> Option<(u32, u32, u32, u32)> {
        self.opaque_bbox_above(0)
    }

    /// 指定 alpha 阈值的包围盒，alpha 大于 threshold 计入内容。
    pub fn opaque_bbox_above(&self, threshold: u8) -> Option<(u32, u32, u32, u32)> {
        let w = self.width as usize;
        let mut min_x = usize::MAX;
        let mut min_y = usize::MAX;
        let mut max_x = 0usize;
        let mut max_y = 0usize;
        let mut found = false;
        for (i, px) in self.pixels.chunks_exact(4).enumerate() {
            if px[3] > threshold {
                let (x, y) = (i % w, i / w);
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
                found = true;
            }
        }
        if found {
            Some((min_x as u32, min_y as u32, max_x as u32, max_y as u32))
        } else {
            None
        }
    }
}

/// 实际生效的提取档位。**调用方可以据此判断质量**：只有第一档能给原生 256。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractMethod {
    ShellItemImage,
    PrivateExtractIcons,
    ExtractIconEx,
    ShGetFileInfo,
    SystemDefault,
}

impl ExtractMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            ExtractMethod::ShellItemImage => "IShellItemImageFactory",
            ExtractMethod::PrivateExtractIcons => "PrivateExtractIconsW",
            ExtractMethod::ExtractIconEx => "ExtractIconExW",
            ExtractMethod::ShGetFileInfo => "SHGetFileInfoW",
            ExtractMethod::SystemDefault => "LoadIconW",
        }
    }

    /// 该级自带的说明（「这张图为什么可能偏小/偏糊」）。
    pub fn note(self) -> &'static str {
        match self {
            ExtractMethod::ShellItemImage => "Shell 图标管线，不受 DPI 影响",
            ExtractMethod::PrivateExtractIcons => "显式尺寸；非原生档会被系统缩放（alpha 会掉到 254）",
            ExtractMethod::ExtractIconEx => "尺寸由 SM_CXICON 决定，随 DPI 变",
            ExtractMethod::ShGetFileInfo => "通用（.lnk/文件夹也可），尺寸仅 32/16",
            ExtractMethod::SystemDefault => "现有文件的 Windows 通用图标",
        }
    }
}

/// 提取成功。
#[derive(Debug, Clone)]
pub struct ExtractOutcome {
    pub image: RgbaImage,
    pub method: ExtractMethod,
}

impl ExtractOutcome {
    /// 一行可读描述，用于日志。
    pub fn describe(&self) -> String {
        format!(
            "{} {}x{}（{}）",
            self.method.as_str(),
            self.image.width,
            self.image.height,
            self.method.note()
        )
    }
}

/// 图标提取失败，保留每个调用的诊断。
#[derive(Debug, Clone)]
pub struct ExtractError {
    /// 已规范化的路径。
    pub path: String,
    /// 每一级的失败原因，形如 IShellItemImageFactory(256): GetImage hr=0x80070057。
    pub attempts: Vec<String>,
}

impl std::fmt::Display for ExtractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "无法为 {:?} 提取图标。各路径结果：", self.path)?;
        for a in &self.attempts {
            write!(f, "\n  {a}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ExtractError {}

// ---------------------------------------------------------------------------
// 纯函数：路径规范化
// ---------------------------------------------------------------------------

/// 路径的根。
///
/// 三种形态分开建模而不是拼成一个字符串，因为**拼接规则不同**：盘符根自带尾随
/// 分隔符，而驱动器相对（C: 后面直接跟名字）不带。用一个字符串表示就得在拼接处
/// 再判断一次「要不要补分隔符」，容易漏。
#[derive(Debug, PartialEq, Eq)]
enum Root {
    /// 相对路径，没有根。
    None,
    /// 驱动器相对。**不是**绝对路径。
    DriveRelative(String),
    /// 绝对根。盘符根与根相对以分隔符结尾，UNC 也以分隔符结尾。
    Absolute(String),
}

impl Root {
    fn is_absolute(&self) -> bool {
        matches!(self, Root::Absolute(_))
    }

    /// 拼上组件串（可能为空）。
    fn join(&self, body: &str) -> String {
        let sep = std::path::MAIN_SEPARATOR;
        match self {
            Root::None => {
                if body.is_empty() {
                    // 与 ntpath 一致：相对路径被消光时给点号。不是为了用点号，是为了
                    // **不返回空串** —— 空串会让缓存键出现相邻空字段，两个坏路径撞
                    // 同一个键。
                    ".".to_string()
                } else {
                    body.to_string()
                }
            }
            // 驱动器相对：直接拼，**不补**分隔符
            Root::DriveRelative(d) => format!("{d}{body}"),
            Root::Absolute(a) => {
                if body.is_empty() {
                    // UNC 去掉尾随分隔符：两种写法是同一位置，留两种会让缓存键分裂。
                    // 但**纯分隔符**不能 trim —— 那会把它削成空串，而上层看到空路径
                    // 会当成「没传」。判据是「trim 后至少还剩两个字符」。
                    let trimmed = a.trim_end_matches(sep);
                    let doubled = format!("{sep}{sep}");
                    if a.starts_with(&doubled) && trimmed.len() >= 2 {
                        trimmed.to_string()
                    } else {
                        a.clone()
                    }
                } else {
                    format!("{a}{body}")
                }
            }
        }
    }
}

/// 把路径切成「根」与「剩余组件串」。
///
/// 规则与 ntpath.splitdrive 的**可观察结果**对齐：
///
/// - UNC 两个前导分隔符：Absolute，余下组件
/// - 盘符加绝对路径：Absolute
/// - 盘符：DriveRelative，空
/// - 盘符直接跟名字：DriveRelative
/// - 单个前导分隔符：Absolute
/// - 相对路径：None
fn split_root(s: &str) -> (Root, &str) {
    let sep = std::path::MAIN_SEPARATOR;
    let sep_str = sep.to_string();
    let bytes = s.as_bytes();
    let sep_byte = sep as u8;

    // UNC / verbatim / 设备路径：以两个分隔符开头。取前两个非空段当根。
    if bytes.len() >= 2 && bytes[0] == sep_byte && bytes[1] == sep_byte {
        let mut segs = s[2..].splitn(3, sep);
        let seg1 = segs.next().unwrap_or("");
        let seg2 = segs.next().unwrap_or("");
        if seg1.is_empty() || seg2.is_empty() {
            // 不构成完整 UNC。原样保留让上层报错更清楚。
            return (Root::Absolute(s.to_string()), "");
        }
        let consumed = 2 + seg1.len() + 1 + seg2.len();
        let root = format!("{sep}{sep}{seg1}{sep}{seg2}{sep}");
        let rest = if consumed < s.len() {
            s[consumed..].trim_start_matches(sep)
        } else {
            ""
        };
        return (Root::Absolute(root), rest);
    }

    // 盘符：单字符加冒号。判据用「单字符」而不是「ASCII 字母」：ntpath 对数字也认，
    // 而真实世界里不存在以「单字符加冒号」开头的相对路径。
    if bytes.len() >= 2 && bytes[1] == b':' {
        let drive = s[..2].to_string();
        if bytes.len() == 2 {
            return (Root::DriveRelative(drive), "");
        }
        if bytes[2] == sep_byte {
            return (Root::Absolute(format!("{drive}{sep_str}")), &s[3..]);
        }
        // C:foo —— 驱动器相对，**不补**分隔符
        return (Root::DriveRelative(drive), &s[2..]);
    }

    // 根相对：以单个分隔符开头
    if bytes[0] == sep_byte {
        return (Root::Absolute(sep_str), s[1..].trim_start_matches(sep));
    }

    (Root::None, s)
}

/// 路径规范化。**只做图标提取必需的四件事**，不追求 100% 复刻 ntpath。
///
/// 做的事：
/// - 正斜杠转反斜杠（**核心目的**：SHGetFileInfoW 拒绝正斜杠）
/// - 压缩重复分隔符（保住 UNC / verbatim 的前导两个）
/// - 去掉点组件，点点弹栈（在绝对路径的根上时忽略）
/// - 去掉尾随分隔符
///
/// **不做事**：不展开环境变量、不解析波浪号、不改大小写、不动短名。
///
/// # 与 ntpath.normpath 的偏差（都是量过的，不是猜的）
///
/// | 输入 | ntpath | 本函数 | 为什么故意不同 |
/// |---|---|---|---|
/// | 空串 | 返回点 | 空串 | 空路径该在上层明确失败，不该被悄悄变成合法路径 |
/// | UNC 带尾随分隔符 | 保留 | 去掉 | 留两种写法会让缓存键分裂成两份 |
///
/// 一处**必须**一致：驱动器相对路径是「该盘当前目录下的名字」，与带根的不是同一个
/// 文件。按「看着更规范」把它补成绝对路径会让两段代码对同一输入产生不同缓存键。
///
/// 这个函数是**纯函数**，能在这台机器的任何平台上单测 —— 而它恰好是最容易写错、
/// 写错了又最难发现的一段：正斜杠错表现为「所有图标都取不到」。
pub fn normalize_path(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let sep = std::path::MAIN_SEPARATOR;

    // 1. 统一分隔符
    let s: String = input
        .chars()
        .map(|c| if c == '/' { sep } else { c })
        .collect();

    // 2. 拆根
    let (root, rest) = split_root(&s);

    // 3. 逐组件处理。absolute 决定「点点到根就停」还是「点点留在栈里」。
    let absolute = root.is_absolute();
    let mut stack: Vec<&str> = Vec::new();
    for comp in rest.split(sep) {
        match comp {
            "" | "." => {}
            ".." => {
                if stack.last().is_some_and(|c| *c != "..") {
                    stack.pop();
                } else if !absolute {
                    stack.push("..");
                }
                // 绝对路径走到根就停：不越界
            }
            other => stack.push(other),
        }
    }

    // 4. 拼回
    let joined = stack.join(&String::from(sep));
    root.join(&joined)
}

// ---------------------------------------------------------------------------
// 纯函数：像素转换
// ---------------------------------------------------------------------------

/// BGRA 转 RGBA（原地交换每像素的 0/2 字节）。
///
/// GetDIBits 请求 32bpp 时给的是 BGRA，而渲染层要 RGBA。**只换序，不碰 alpha**。
pub fn bgra_to_rgba_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

/// 由 hbmMask 反推 alpha：255 减 mask。
///
/// 老式图标（以及单色图标）没有 alpha 通道，用 AND mask 表达透明：mask 为 1 的
/// 位置透明，为 0 的位置不透明。GDI 展开成 32bpp 后 1 变成全白、0 变成全黑，所以
/// 取任一通道即可。这里只处理通道值，不做 GDI 调用，所以是纯函数。
pub fn mask_to_alpha(mask_channel: &[u8]) -> Vec<u8> {
    mask_channel.iter().map(|v| 255u8.wrapping_sub(*v)).collect()
}

/// 把请求尺寸钳到原生上限。
///
/// 超上限时**不是**「不能请求」，而是「请求了也只是 256 的放大」。钳掉能减少缓存
/// 分裂，且避免把「放大图」当成「更高清的图」。
pub fn clamp_size(size: u32) -> u32 {
    if size == 0 {
        1
    } else {
        size.min(MAX_NATIVE_SIZE)
    }
}

// ---------------------------------------------------------------------------
// Win32：COM 守卫
// ---------------------------------------------------------------------------

/// 提取用的 COM 守卫（三态语义与解析层相同，但这里是独立实例）。
struct ComGuard {
    owned: bool,
    hresult: i32,
}

impl ComGuard {
    fn init() -> Self {
        // SAFETY: 只写线程本地状态。
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            owned: hr.is_ok(),
            hresult: hr.0,
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // 只有我们自己初始化成功时才配对调用；RPC_E_CHANGED_MODE 下反初始化会把
        // 别人的 COM 计数减掉。
        if self.owned {
            // SAFETY: 与构造时的 CoInitializeEx 配对。
            unsafe { CoUninitialize() };
        }
    }
}

// ---------------------------------------------------------------------------
// Win32：位图到 RGBA
// ---------------------------------------------------------------------------

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn hr(e: &windows::core::Error) -> String {
    format!("0x{:08x}", e.code().0 as u32)
}

/// HBITMAP 到 RGBA 字节。失败返回 None。
///
/// 三个细节都得照搬：
/// 1. biHeight 传**负**值 → 自上而下的行序，省一次翻转；
/// 2. 先 GetObjectW 读尺寸，**不信任调用方传的尺寸**（Shell 有可能返回与请求不同
///    的尺寸）；
/// 3. 1bpp 掩码也走这条路径 —— 让它先从 GDI 展开成 32bpp。
unsafe fn dib_to_rgba(hbm: HBITMAP, width: i32, height: i32) -> Option<Vec<u8>> {
    if hbm.0.is_null() || width <= 0 || height <= 0 {
        return None;
    }
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = width;
    bmi.bmiHeader.biHeight = -height;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = 0;

    let mut buf = vec![0u8; (width as usize) * (height as usize) * 4];
    let hdc = unsafe { GetDC(None) };
    if hdc.0.is_null() {
        return None;
    }
    let got = unsafe {
        GetDIBits(
            hdc,
            hbm,
            0,
            height as u32,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    let _ = unsafe { ReleaseDC(None, hdc) };
    if got == 0 {
        return None;
    }
    bgra_to_rgba_in_place(&mut buf);
    Some(buf)
}

/// 读位图尺寸。GetObjectW 失败或尺寸非正返回 None。
unsafe fn bitmap_size(hbm: HBITMAP) -> Option<(i32, i32)> {
    if hbm.0.is_null() {
        return None;
    }
    let mut bm = BITMAP::default();
    let n = unsafe {
        GetObjectW(
            HGDIOBJ(hbm.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        )
    };
    if n == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }
    Some((bm.bmWidth, bm.bmHeight.abs()))
}

/// HICON 到 RGBA。
///
/// **为什么手工拼 alpha 而不 DrawIconEx 到透明画布**：后者会让半透明边缘与预乘存储
/// 往返产生黑边。
unsafe fn hicon_to_rgba(hicon: HICON) -> Option<RgbaImage> {
    if hicon.0.is_null() {
        return None;
    }
    let mut info = ICONINFO::default();
    if unsafe { GetIconInfo(hicon, &mut info) }.is_err() {
        return None;
    }

    // 句柄清理必须在所有返回路径上发生 —— 用闭包加末尾清理，避免早退泄漏。
    let result = (|| -> Option<RgbaImage> {
        match unsafe { bitmap_size(info.hbmColor) } {
            Some((w, h)) => {
                let mut raw = unsafe { dib_to_rgba(info.hbmColor, w, h) }?;
                let mut img = RgbaImage::new(w as u32, h as u32, std::mem::take(&mut raw))?;

                // 老式图标没有 alpha 通道（全 0），用 mask 反推。
                if !info.hbmMask.0.is_null() && img.pixels.chunks_exact(4).all(|p| p[3] == 0) {
                    if let Some(mask_raw) = unsafe { dib_to_rgba(info.hbmMask, w, h) } {
                        let r: Vec<u8> = mask_raw.chunks_exact(4).map(|p| p[0]).collect();
                        let a = mask_to_alpha(&r);
                        for (px, alpha) in img.pixels.chunks_exact_mut(4).zip(a) {
                            px[3] = alpha;
                        }
                    }
                }
                Some(img)
            }
            None => {
                // 单色图标：只有 mask，高度是双倍（AND mask 在上，XOR mask 在下）
                let (w, h2) = unsafe { bitmap_size(info.hbmMask) }?;
                let h = h2 / 2;
                if h <= 0 {
                    return None;
                }
                let mask_raw = unsafe { dib_to_rgba(info.hbmMask, w, h) }?;
                let r: Vec<u8> = mask_raw.chunks_exact(4).map(|p| p[0]).collect();
                let a = mask_to_alpha(&r);
                let mut pixels = Vec::with_capacity(a.len() * 4);
                for alpha in a {
                    pixels.extend_from_slice(&[0, 0, 0, alpha]);
                }
                RgbaImage::new(w as u32, h as u32, pixels)
            }
        }
    })();

    // SAFETY: 两个句柄由 GetIconInfo 新建，所有权转移给我们。
    unsafe {
        if !info.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        }
        if !info.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Win32：四级路径
// ---------------------------------------------------------------------------

/// 第一级：IShellItemImageFactory::GetImage。
///
/// 一步法 SHCreateItemFromParsingName 直接请求目标接口：失败时 HRESULT 一样能归因，
/// 少一次手工 vtable 偏移。
unsafe fn path_shell_item_image(path: &str, size: u32) -> Result<RgbaImage, String> {
    let wpath = wide(path);
    let pcw = PCWSTR(wpath.as_ptr());
    let req = SIZE {
        cx: size as i32,
        cy: size as i32,
    };

    let factory: IShellItemImageFactory =
        SHCreateItemFromParsingName::<PCWSTR, Option<&IBindCtx>, _>(pcw, None)
            .map_err(|e| format!("SHCreateItemFromParsingName hr={}", hr(&e)))?;

    let hbm = factory
        .GetImage(req, SIIGBF_BIGGERSIZEOK | SIIGBF_ICONONLY)
        .map_err(|e| format!("GetImage hr={}", hr(&e)))?;

    let out = (|| -> Option<RgbaImage> {
        let (w, h) = bitmap_size(hbm)?;
        let raw = dib_to_rgba(hbm, w, h)?;
        RgbaImage::new(w as u32, h as u32, raw)
    })();
    // SAFETY: GetImage 的返回值所有权归调用方。
    let _ = DeleteObject(HGDIOBJ(hbm.0));
    out.ok_or_else(|| "GetDIBits 失败或位图尺寸非法".to_string())
}

/// 第二级：PrivateExtractIconsW。
///
/// **在 user32.dll，不在 shell32** —— windows crate 把它放在
/// Win32::UI::WindowsAndMessaging，与它「看起来属于 Shell」的名字相反。
///
/// 长路径要**跳过而不是截断**：该 API 收的是定长缓冲，截断会指向另一个文件（或一个
/// 不存在的路径），于是「取到的图标」属于另一个程序 —— 比失败更糟。
unsafe fn path_private_extract_icons(
    path: &str,
    size: u32,
    index: i32,
) -> Result<RgbaImage, String> {
    let wpath = wide(path);
    if wpath.len() - 1 > MAX_PRIVATE_EXTRACT_PATH {
        return Err(format!(
            "路径长度 {} 超过 MAX_PATH，跳过（该 API 会静默截断成别的文件）",
            wpath.len() - 1
        ));
    }
    // 签名要求定长 260 的缓冲
    let mut fixed = [0u16; 260];
    let n = wpath.len().min(260);
    fixed[..n].copy_from_slice(&wpath[..n]);

    let mut hicon = HICON::default();
    let mut icon_id: u32 = 0;
    let count = unsafe {
        PrivateExtractIconsW(
            &fixed,
            index,
            size as i32,
            size as i32,
            Some(std::slice::from_mut(&mut hicon)),
            Some(&mut icon_id),
            0,
        )
    };
    if count == 0 || hicon.0.is_null() {
        return Err(format!("未取到图标 (count={count})"));
    }
    let img = unsafe { hicon_to_rgba(hicon) };
    // SAFETY: PrivateExtractIconsW 返回的 HICON 归我们销毁。
    let _ = unsafe { DestroyIcon(hicon) };
    img.ok_or_else(|| "HICON 转换失败".to_string())
}

/// 第三级：ExtractIconExW。
///
/// **尺寸由 SM_CXICON 决定，随 DPI 变** —— 所以这一级的图不能用于「需要精确 256」
/// 的场合，只能当兜底。index 可为负（实测 -114，表示按资源 ID 取），原样透传，
/// **不转 u32** —— 转了会得到巨大正数，表现是「某些程序的图标取成了别的」。
unsafe fn path_extract_icon_ex(path: &str, index: i32) -> Result<RgbaImage, String> {
    let wpath = wide(path);
    let mut large = HICON::default();
    let mut small = HICON::default();
    let n = unsafe {
        ExtractIconExW(
            PCWSTR(wpath.as_ptr()),
            index,
            Some(&mut large),
            Some(&mut small),
            1,
        )
    };
    if n == 0 && large.0.is_null() && small.0.is_null() {
        return Err("未取到图标（非可执行体或路径不存在）".to_string());
    }

    let mut img = unsafe { hicon_to_rgba(large) };
    if img.is_none() {
        img = unsafe { hicon_to_rgba(small) };
    }
    // SAFETY: 两个 HICON 归调用方销毁；空句柄 DestroyIcon 也安全。
    unsafe {
        if !large.0.is_null() {
            let _ = DestroyIcon(large);
        }
        if !small.0.is_null() {
            let _ = DestroyIcon(small);
        }
    }
    img.ok_or_else(|| "HICON 转换失败".to_string())
}

/// 第四级：SHGetFileInfoW。
///
/// **拒绝正斜杠**（ret=0 / ERROR_NO_ASSOCIATION）—— 入口 normalize_path 已经处理，
/// 这里再规范化一次是防御性的第二道闸。
unsafe fn path_shgetfileinfo(path: &str, small: bool) -> Result<RgbaImage, String> {
    let norm = normalize_path(path);
    let wpath = wide(&norm);
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let flags = if small {
        SHGFI_ICON | SHGFI_SMALLICON
    } else {
        SHGFI_ICON | SHGFI_LARGEICON
    };
    let mut ret = unsafe {
        SHGetFileInfoW(
            PCWSTR(wpath.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    // A shell extension can defer its per-file lookup. Ask for the file type's
    // icon when the existing path returned no handle, without probing missing paths.
    if info.hIcon.0.is_null() {
        if let Ok(metadata) = std::fs::metadata(&norm) {
            let attributes = if metadata.is_dir() {
                FILE_ATTRIBUTE_DIRECTORY
            } else {
                FILE_ATTRIBUTE_NORMAL
            };
            ret = unsafe {
                SHGetFileInfoW(
                    PCWSTR(wpath.as_ptr()), attributes, Some(&mut info),
                    std::mem::size_of::<SHFILEINFOW>() as u32, flags | SHGFI_USEFILEATTRIBUTES,
                )
            };
        }
    }
    if ret == 0 || info.hIcon.0.is_null() {
        return Err(format!("未获取图标句柄（SHGetFileInfoW 返回 {ret}）"));
    }
    let img = unsafe { hicon_to_rgba(info.hIcon) };
    // SAFETY: SHGetFileInfoW 返回的 HICON 归调用方销毁。
    let _ = unsafe { DestroyIcon(info.hIcon) };
    img.ok_or_else(|| "HICON 转换失败".to_string())
}

// ---------------------------------------------------------------------------
// 对外接口
// ---------------------------------------------------------------------------

/// 强制某一级，用于「降级链每一级都能单独触发并成功」的验收。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForceMethod {
    /// 按降级链自动选路。
    #[default]
    Auto,
    ShellItemImage,
    PrivateExtractIcons,
    ExtractIconEx,
    ShGetFileInfo,
    SystemDefault,
}

fn system_default_icon(path: &str) -> Result<RgbaImage, String> {
    // Preserve missing-path errors even when Windows can supply a stock icon.
    std::fs::metadata(path).map_err(|error| error.to_string())?;
    unsafe {
        let icon = LoadIconW(None, IDI_APPLICATION).map_err(|error| error.to_string())?;
        // The shared system resource stays owned by Windows.
        hicon_to_rgba(icon).ok_or_else(|| "HICON 转换失败".to_owned())
    }
}

/// 从任意路径提取 RGBA 图标。size 会被钳到 MAX_NATIVE_SIZE。
///
/// **返回的图不做任何缩放**。程序本身最大只有 32px 时你会拿到一张内容居中、四周
/// 透明的 256 画布（占比可能只有 19%）。这是刻意的：放大交给渲染层。
pub fn extract_icon(path: &str, size: u32) -> Result<ExtractOutcome, ExtractError> {
    extract_icon_with(path, size, ForceMethod::Auto, 0)
}

/// 同 extract_icon，可强制某一级、可指定 ExtractIconExW 的索引。
///
/// index **可为负数**（实测 -114，表示按资源 ID 而非序号取）。
pub fn extract_icon_with(
    path: &str,
    size: u32,
    force: ForceMethod,
    index: i32,
) -> Result<ExtractOutcome, ExtractError> {
    let size = clamp_size(size);
    // 入口统一规范化：四条路径里两条拒绝正斜杠
    let norm = normalize_path(path);
    let mut attempts = Vec::new();

    let com = ComGuard::init();

    let chain: &[ExtractMethod] = match force {
        ForceMethod::Auto => &[
            ExtractMethod::ShellItemImage,
            ExtractMethod::PrivateExtractIcons,
            ExtractMethod::ExtractIconEx,
            ExtractMethod::ShGetFileInfo,
            ExtractMethod::SystemDefault,
        ],
        ForceMethod::ShellItemImage => &[ExtractMethod::ShellItemImage],
        ForceMethod::PrivateExtractIcons => &[ExtractMethod::PrivateExtractIcons],
        ForceMethod::ExtractIconEx => &[ExtractMethod::ExtractIconEx],
        ForceMethod::ShGetFileInfo => &[ExtractMethod::ShGetFileInfo],
        ForceMethod::SystemDefault => &[ExtractMethod::SystemDefault],
    };

    for &method in chain {
        // SAFETY: 每级自己保证缓冲与句柄所有权；这里是四级的唯一调用点。
        let result = unsafe {
            match method {
                ExtractMethod::ShellItemImage => path_shell_item_image(&norm, size),
                ExtractMethod::PrivateExtractIcons => {
                    path_private_extract_icons(&norm, size, index)
                }
                ExtractMethod::ExtractIconEx => path_extract_icon_ex(&norm, index),
                ExtractMethod::ShGetFileInfo => path_shgetfileinfo(&norm, false),
                ExtractMethod::SystemDefault => system_default_icon(&norm),
            }
        };
        match result {
            Ok(image) => return Ok(ExtractOutcome { image, method }),
            Err(e) => attempts.push(format!("{}({}): {}", method.as_str(), size, e)),
        }
    }

    attempts.push(format!(
        "COM: CoInitializeEx(STA) hr=0x{:08x}",
        com.hresult as u32,
    ));

    Err(ExtractError {
        path: norm,
        attempts,
    })
}

/// 提取「原生最大档」，不做任何放大。
///
/// 若程序最大只有 32px，返回的就是 32px —— 调用方据此可以决定是否接受（比如低于
/// 48px 就提示用户换个程序）。
pub fn extract_icon_at_native_size(path: &str) -> Result<ExtractOutcome, ExtractError> {
    match extract_icon_with(path, MAX_NATIVE_SIZE, ForceMethod::PrivateExtractIcons, 0) {
        Ok(o) => Ok(o),
        // 第二级失败不直接放弃：退回自动链。把第二级的失败原因并进去，这样最终报错
        // 仍然能说清「连 PrivateExtractIconsW 都试过了」。
        Err(mut e) => match extract_icon(path, MAX_NATIVE_SIZE) {
            Ok(o) => Ok(o),
            Err(e2) => {
                e.attempts.extend(e2.attempts);
                Err(e)
            }
        },
    }
}
