//! F19 开机自启：真实登记状态的读取与**唯一**显式写入口。
//!
//! # 唯一事实来源是 Windows 当前用户的 Run 值
//!
//! 本模块只读写：
//!
//! ```text
//! HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Run
//!   值名：本应用专用值（VALUE_NAME）
//! ```
//!
//! 每屏配置、配置文件副本、界面状态都**不是**登记状态。设置页每次打开都重新
//! 读取这里的真实值；只有用户显式开启才写它，只有显式关闭才删它。
//!
//! # 为什么不用别的机制
//!
//! spec F19 要求“不需要管理员权限、不新增依赖、不增加服务或计划任务、不增加
//! 产品命令行参数”。HKCU Run 值全部满足：当前用户可写、无需提权、登录时由
//! explorer 启动、不占常驻进程。因此只使用既有 windows crate 的
//! Win32_System_Registry，不引入新依赖。
//!
//! # 读取失败 ≠ 关闭
//!
//! “值不存在”是确定的关闭状态；“读取失败 / 类型不是 REG_SZ / 编码坏了”是
//! **未知**状态，必须作为错误上抛，绝不能被界面当成 false 显示成关闭——那会
//! 让用户在真实状态未知时看到虚假的“关”，并据此关掉一个其实开着的项。
//!
//! # 写入成功以读回为准
//!
//! RegSetValueExW 返回 0 只说明调用成功，不说明值已经是期望内容。每次写入
//! 与删除后都重新读一遍，只有读回与期望一致才算成功；否则返回错误，并把真实
//! 读回内容放进错误信息，避免“界面显示已开启但系统里没有”。
//!
//! # 值名与 GPUI 迁移
//!
//! 值名沿用正式版的 we-dock-poc：自启项的**目标路径**决定启动哪个 EXE，
//! 值名只标识“这是本产品的自启项”。GPUI 版显式开启时会用当前 EXE 的完整路径
//! 覆盖它；关闭时只删这一个值，绝不遍历或改动其他程序的项。

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS,
    REG_SZ, REG_VALUE_TYPE, RRF_RT_ANY,
};

use super::job::Job;

/// 当前用户 Run 键（相对 HKEY_CURRENT_USER）。
///
/// 只有登录时由系统为用户启动的项才放这里；不碰 HKLM（需要管理员）、不碰
/// RunOnce（一次性）、不碰 StartupApproved（那是 Windows 自己给用户关掉启动
/// 项用的开关，损坏它会改变其他程序的生效状态）。
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// 本应用专用值名（沿用正式版，避免用户在两个产品版本间切换时出现两条自启项）。
pub const VALUE_NAME: &str = "we-dock-poc";

/// REG_SZ 的类型值。从 crate 取而不是手写 1：手写常量在 crate 改定义时会静默漂移。
pub const REG_SZ_VALUE: u32 = REG_SZ.0;

/// 一次状态查询的结果。字段顺序与既有前端 AutostartStatus 一致。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartStatus {
    /// 本应用专用值是否存在（存在即为已登记，无论目标是否当前程序）。
    pub registered: bool,
    /// 登记目标是否就是**当前可执行文件**。
    pub matches_current: bool,
    /// 登记目标的原始字符串（含引号）；未登记为 None。
    pub target: Option<String>,
    /// 当前可执行文件路径（未加引号，供界面说明用）。
    pub current_exe: String,
}

impl AutostartStatus {
    /// 是否“已开启且指向当前程序”——这是界面开关唯一应显示为开启的状态。
    pub fn is_effective(&self) -> bool {
        self.registered && self.matches_current
    }
}

/// 注册表里读到的原始值。保留类型与原始字节，由纯函数判定，便于测试注入
/// “非预期类型 / 坏编码”而无需真的写这些值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawValue {
    /// REG_VALUE_TYPE 的原始 u32。
    pub kind: u32,
    /// 原始数据字节（REG_SZ 是 UTF-16LE，通常带结尾 NUL）。
    pub bytes: Vec<u8>,
}

/// 单个 Run 值的读写抽象。
///
/// 生产实现是 [WinRunStore]；测试用 [crate::services::harness::InMemoryRunStore]。
/// 这样“逻辑”与“Win32 调用”两层都能在**不碰真实 Run 值**的前提下被覆盖。
pub trait RunValueStore {
    /// Ok(None) = 值不存在；Err = 读取失败（不可当成“不存在”）。
    fn read(&self) -> Result<Option<RawValue>, String>;
    /// 写入 REG_SZ。调用方必须先构造好完整命令行（含引号）。
    fn write(&self, command_line: &str) -> Result<(), String>;
    /// 删除本值。值本来不存在不算失败（幂等）。
    fn delete(&self) -> Result<(), String>;
}

/// 把可执行文件路径转成 Run 值内容：**完整路径 + 双引号**。
///
/// 始终加引号：中文或空格路径不加引号时，Windows 解析命令行会按空格切成多段，
/// C:\Program Files\... 会被当成 C:\Program。无空格的路径加引号也完全合法，
/// 因此不做条件判断——条件分支只会在带空格时最需要它的时候多一条没被测到的路径。
pub fn command_line_for(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// 去掉登记值最外层的成对引号（并 trim 空白）。只用于**比较**；写入时永远带引号。
pub fn unquote(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

/// 把原始值解码成登记字符串。
///
/// 只接受 REG_SZ。其他类型（REG_EXPAND_SZ / REG_DWORD / REG_BINARY…）说明这个值
/// 不是本模块写的或被人改过，返回错误而不是猜测语义。空串同理：空路径不能启动
/// 任何程序，把它当“已登记”或“已关闭”都是假话。
///
/// REG_EXPAND_SZ 也拒绝：它含 %VAR% 展开语义，按 REG_SZ 读出来是未展开的原样，
/// 与实际会启动什么不一致；展开它会让“状态判定”依赖环境变量。拒绝是唯一不需要
/// 猜的选择。
pub fn decode_sz(raw: &RawValue) -> Result<String, String> {
    if raw.kind != REG_SZ_VALUE {
        return Err(format!(
            "开机自启登记值类型不是 REG_SZ（实际类型 {}），无法判断真实状态",
            raw.kind
        ));
    }
    #[allow(clippy::manual_is_multiple_of)] // 保持与既有实现一致的取模判据
    if raw.bytes.len() % 2 != 0 {
        return Err(format!(
            "开机自启登记值长度为奇数（{} 字节），不是合法的 UTF-16LE",
            raw.bytes.len()
        ));
    }
    let units: Vec<u16> = raw
        .bytes
        .chunks_exact(2)
        .map(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]))
        // 第一个 NUL 之后的内容不是字符串的一部分（正常值结尾才有一个 NUL）。
        .take_while(|&unit| unit != 0)
        .collect();
    let text = String::from_utf16(&units)
        .map_err(|_| "开机自启登记值不是合法 UTF-16（含无效代理项）".to_string())?;
    if text.trim().is_empty() {
        return Err("开机自启登记值为空，无法判断真实状态".to_string());
    }
    Ok(text)
}

/// 由“读到的原始值（或读错误）”推导状态。纯函数，测试注入各类边界。
pub fn status_from(
    read: Result<Option<RawValue>, String>,
    current_exe: &Path,
) -> Result<AutostartStatus, String> {
    let current_exe_text = current_exe.display().to_string();
    let raw = read?;
    let Some(raw) = raw else {
        return Ok(AutostartStatus {
            registered: false,
            matches_current: false,
            target: None,
            current_exe: current_exe_text,
        });
    };
    let target = decode_sz(&raw)?;
    // Windows 路径大小写不敏感；引号差异不代表目标不同（外部工具可能写成无引号
    // 形式）。除此之外必须完全一致才算“同一程序”：带参数的登记不是本模块写的，
    // 不冒充。用 ASCII 折叠而不是 Unicode 小写：路径的大小写不敏感是文件系统语义，
    // ASCII 是两者都同意的那个子集。
    let matches_current = unquote(&target).eq_ignore_ascii_case(&current_exe_text);
    Ok(AutostartStatus {
        registered: true,
        matches_current,
        target: Some(target),
        current_exe: current_exe_text,
    })
}

/// 读取状态（读错误原样上抛）。
pub fn status_with(store: &dyn RunValueStore, current_exe: &Path) -> Result<AutostartStatus, String> {
    status_from(store.read(), current_exe)
}

/// 显式开启/关闭。成功以**读回**为准。
///
/// 开启：写 → 读回 → 要求 registered && matches_current；否则报错，并把真实读回
/// 内容写进错误信息。关闭：删 → 读回 → 要求 !registered。删除是幂等的：值本来
/// 不存在时 store.delete() 成功返回，读回也必然未登记。
///
/// 关闭**不**校验 matches_current：关闭的语义是“把本应用专用值删掉”，与它指向
/// 哪个 exe 无关。用户换了安装位置后想关掉旧的登记，matches_current 会是 false，
/// 但删除仍然是对的。
pub fn set_enabled_with(
    store: &dyn RunValueStore,
    current_exe: &Path,
    enabled: bool,
) -> Result<AutostartStatus, String> {
    if enabled {
        let command_line = command_line_for(current_exe);
        store.write(&command_line)?;
        let after = status_with(store, current_exe)?;
        if after.registered && after.matches_current {
            return Ok(after);
        }
        return Err(format!(
            "开机自启写入后读回不一致：期望登记 {}，实际为 {}",
            command_line,
            after
                .target
                .as_deref()
                .map(str::to_string)
                .unwrap_or_else(|| "（未登记）".to_string())
        ));
    }

    store.delete()?;
    let after = status_with(store, current_exe)?;
    if after.registered {
        return Err(format!(
            "开机自启删除后读回仍存在登记：{}",
            after.target.unwrap_or_else(|| "（未知）".to_string())
        ));
    }
    Ok(after)
}

/// 当前进程的真实可执行文件路径。
pub fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("无法获取当前可执行文件路径：{error}"))
}

/// 生产状态查询（只读）。
pub fn status() -> Result<AutostartStatus, String> {
    let exe = current_exe()?;
    status_with(&WinRunStore::production(), &exe)
}

/// 生产显式开关。**这是唯一会写注册表的产品入口**：只在用户点开关时调用。
pub fn set_enabled(enabled: bool) -> Result<AutostartStatus, String> {
    let exe = current_exe()?;
    set_enabled_with(&WinRunStore::production(), &exe, enabled)
}

// ---------------------------------------------------------------------------
// 可取消的异步入口（设置页用；不阻塞 UI 线程）
// ---------------------------------------------------------------------------

/// 后台任务回传的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutostartEvent {
    /// 状态查询结果（成功或错误文案）。
    Status(Result<AutostartStatus, String>),
    /// 显式开关结果（成功时携带读回的真实状态）。
    Set(Result<AutostartStatus, String>),
}

/// 把设置页的两次调用放进可取消的后台任务。
///
/// 界面拿到 [AutostartEvent] 后再更新开关与错误文案；任务被取消时不会回传事件。
/// 写注册表本身无法中途打断，取消只在“还没开始”时生效——这是有意为之：写到一半
/// 的值比多等几毫秒更糟。
pub struct AutostartJob {
    job: Job<AutostartEvent>,
}

impl AutostartJob {
    /// 执行一次状态查询。
    pub fn spawn_status() -> Self {
        Self {
            job: Job::spawn(|_cancel, tx| {
                let _ = tx.send(AutostartEvent::Status(status()));
            }),
        }
    }

    /// 执行一次显式开关。
    pub fn spawn_set(enabled: bool) -> Self {
        Self {
            job: Job::spawn(move |_cancel, tx| {
                let _ = tx.send(AutostartEvent::Set(set_enabled(enabled)));
            }),
        }
    }

    /// 阻塞等待结果（带超时）。后台任务本身已经独立线程，这里只是取结果。
    pub fn wait(&self, timeout: Duration) -> Option<AutostartEvent> {
        self.job.next_timeout(timeout).ok()
    }

    /// 非阻塞取结果。
    pub fn try_take(&self) -> Option<AutostartEvent> {
        match self.job.poll() {
            super::job::JobPoll::Item(item) => Some(item),
            _ => None,
        }
    }

    /// 取消并 join。
    pub fn cancel(mut self) {
        self.job.cancel_and_join();
    }
}

// ---------------------------------------------------------------------------
// 真实 Win32 实现
// ---------------------------------------------------------------------------

/// 真实的 Win32 实现：当前用户 Run 键下的单个值。
///
/// 依赖 windows::Win32::System::Registry（Win32_System_Registry feature），
/// 属 spec §3 既有 21 项之一，不是新增能力。
///
/// key_path / value_name 可注入**仅为测试**使用唯一临时 HKCU 子键；生产构造
/// [WinRunStore::production] 固定使用 [RUN_KEY] 与 [VALUE_NAME]。
pub struct WinRunStore {
    key_path: String,
    value_name: String,
}

impl WinRunStore {
    /// 生产路径：当前用户 Run + 本应用专用值名。
    pub fn production() -> Self {
        Self {
            key_path: RUN_KEY.to_string(),
            value_name: VALUE_NAME.to_string(),
        }
    }

    /// 测试专用：把同一套 Win32 代码指向唯一临时子键，避免触碰真实 Run 值。
    #[doc(hidden)]
    pub fn for_test_key(key_path: &str, value_name: &str) -> Self {
        Self {
            key_path: key_path.to_string(),
            value_name: value_name.to_string(),
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 错误信息必须能定位：带上键路径与 Windows 错误码。
    fn win32_error(&self, action: &str, status: WIN32_ERROR) -> String {
        format!(
            "{action}失败：{status:?}（Windows 错误码 {}），目标 HKCU\\{}",
            status.0, self.key_path
        )
    }
}

impl RunValueStore for WinRunStore {
    fn read(&self) -> Result<Option<RawValue>, String> {
        let sub = Self::wide(&self.key_path);
        let name = Self::wide(&self.value_name);
        let mut kind = REG_VALUE_TYPE::default();
        let mut size: u32 = 0;

        // 第一次只问大小；不存在与读失败必须分开。
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_ANY,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("读取开机自启登记值", status));
        }

        let mut bytes = vec![0u8; size as usize];
        let mut read_size = size;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                PCWSTR(name.as_ptr()),
                RRF_RT_ANY,
                Some(&mut kind),
                Some(bytes.as_mut_ptr() as *mut core::ffi::c_void),
                Some(&mut read_size),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("读取开机自启登记值", status));
        }
        bytes.truncate(read_size as usize);
        Ok(Some(RawValue {
            kind: kind.0,
            bytes,
        }))
    }

    fn write(&self, command_line: &str) -> Result<(), String> {
        let sub = Self::wide(&self.key_path);
        let name = Self::wide(&self.value_name);
        let mut key = HKEY::default();
        // Run 键在正常系统上一定存在；用 Create 保持测试临时子键可写，且不改变
        // 生产语义（已存在时只是打开）。
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("打开开机自启登记键", status));
        }

        let mut data: Vec<u8> = command_line
            .encode_utf16()
            .flat_map(|unit| unit.to_le_bytes())
            .collect();
        data.extend_from_slice(&[0, 0]);
        let status = unsafe {
            RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(data.as_slice()))
        };
        let close = unsafe { RegCloseKey(key) };
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("写入开机自启登记值", status));
        }
        if close != ERROR_SUCCESS {
            return Err(self.win32_error("关闭开机自启登记键", close));
        }
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        let sub = Self::wide(&self.key_path);
        let name = Self::wide(&self.value_name);
        let mut key = HKEY::default();
        let status = unsafe {
            open_key(
                HKEY_CURRENT_USER,
                PCWSTR(sub.as_ptr()),
                KEY_READ | KEY_SET_VALUE,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(()); // 键都没有 = 值不存在 = 已关闭
        }
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("打开开机自启登记键", status));
        }
        let status = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };
        let close = unsafe { RegCloseKey(key) };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(()); // 本来不存在：幂等
        }
        if status != ERROR_SUCCESS {
            return Err(self.win32_error("删除开机自启登记值", status));
        }
        if close != ERROR_SUCCESS {
            return Err(self.win32_error("关闭开机自启登记键", close));
        }
        Ok(())
    }
}

/// RegOpenKeyExW 的小包装：只在这里拼一次参数，避免两处签名漂移。
unsafe fn open_key(root: HKEY, sub: PCWSTR, access: REG_SAM_FLAGS, out: &mut HKEY) -> WIN32_ERROR {
    RegOpenKeyExW(root, sub, None, access, out)
}

/// 把状态压成一行诊断日志（不含用户名或完整配置目录）。
pub fn status_note(status: &AutostartStatus) -> String {
    format!(
        "AUTOSTART registered={} matchesCurrent={} target={}",
        status.registered,
        status.matches_current,
        status.target.as_deref().unwrap_or("（未登记）")
    )
}

/// 一个不落盘、不读注册表的空实现，供无副作用 harness 与禁用态使用。
#[derive(Debug, Default)]
pub struct DisabledRunStore;

impl RunValueStore for DisabledRunStore {
    fn read(&self) -> Result<Option<RawValue>, String> {
        Ok(None)
    }

    fn write(&self, _command_line: &str) -> Result<(), String> {
        Err("当前处于隔离验收模式，不写系统开机自启".to_string())
    }

    fn delete(&self) -> Result<(), String> {
        Err("当前处于隔离验收模式，不改系统开机自启".to_string())
    }
}

/// 供上层把“读到但指向别的程序”的状态转成一句用户能懂的话。
pub fn mismatch_note(status: &AutostartStatus) -> Option<String> {
    if !status.registered || status.matches_current {
        return None;
    }
    Some(format!(
        "开机自启当前指向另一个程序：{}。开启会改为当前程序。",
        status.target.as_deref().unwrap_or("（未知）")
    ))
}
