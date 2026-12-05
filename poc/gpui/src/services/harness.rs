//! 无持久副作用的测试替身。
//!
//! 这里的类型只存在于内存中：进程表是合成数组、时钟由测试推进、注册表值是
//! 一个 `Option<RawValue>`。集成测试（`poc/gpui/tests/services*.rs`）用它们
//! 覆盖判定与限频，**不会**枚举真实进程、写真实注册表或注册托盘图标。
//!
//! 之所以放在库里而不是各测试文件各写一份：F26 的限频与 F19 的读回校验都有
//! "调用次数" 这一维判据，各写一份容易出现"某个测试的假实现其实不计数"的假绿。

use std::sync::{Arc, Mutex};

use super::autostart::{RawValue, RunValueStore};
use super::process_snapshot::{
    Clock, ProcessSnapshot, ProcessSnapshotBackend, SnapshotEntry, SnapshotFailureCode,
    SnapshotResult,
};

// ---------------------------------------------------------------------------
// 时钟
// ---------------------------------------------------------------------------

/// 由测试推进的单调时钟（毫秒）。克隆共享同一个读数。
#[derive(Clone, Debug, Default)]
pub struct FakeClock {
    now_ms: Arc<Mutex<u64>>,
}

impl FakeClock {
    /// 从指定读数开始。
    pub fn new(now_ms: u64) -> Self {
        Self {
            now_ms: Arc::new(Mutex::new(now_ms)),
        }
    }

    /// 前进 `ms`，返回新的读数。
    pub fn advance(&self, ms: u64) -> u64 {
        let mut guard = self.now_ms.lock().expect("FakeClock 锁被毒化");
        *guard = guard.saturating_add(ms);
        *guard
    }

    /// 直接设置读数。
    pub fn set(&self, ms: u64) {
        *self.now_ms.lock().expect("FakeClock 锁被毒化") = ms;
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        *self.now_ms.lock().expect("FakeClock 锁被毒化")
    }
}

// ---------------------------------------------------------------------------
// 进程快照后端
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct FakeBackendState {
    entries: Vec<SnapshotEntry>,
    calls: usize,
    fail: bool,
    last_wanted: Vec<String>,
}

/// 合成进程表。每次枚举计数，并按 `wanted` 过滤（与真实后端契约一致）。
#[derive(Clone, Debug, Default)]
pub struct FakeProcessBackend {
    state: Arc<Mutex<FakeBackendState>>,
}

impl FakeProcessBackend {
    /// 空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 带初始条目。
    pub fn with_entries(entries: Vec<SnapshotEntry>) -> Self {
        let backend = Self::default();
        backend.set_entries(entries);
        backend
    }

    /// 替换进程表。
    pub fn set_entries(&self, entries: Vec<SnapshotEntry>) {
        self.state.lock().expect("FakeProcessBackend 锁被毒化").entries = entries;
    }

    /// 让下一次（及之后直到清除）枚举返回失败。
    pub fn set_failing(&self, fail: bool) {
        self.state.lock().expect("FakeProcessBackend 锁被毒化").fail = fail;
    }

    /// 已发生的枚举次数。
    pub fn calls(&self) -> usize {
        self.state.lock().expect("FakeProcessBackend 锁被毒化").calls
    }

    /// 最近一次枚举收到的 basename 列表（用于断言"只问候选、不逐图标"）。
    pub fn last_wanted(&self) -> Vec<String> {
        self.state
            .lock()
            .expect("FakeProcessBackend 锁被毒化")
            .last_wanted
            .clone()
    }
}

impl ProcessSnapshotBackend for FakeProcessBackend {
    fn snapshot(&mut self, wanted: &[String]) -> SnapshotResult {
        let mut state = self.state.lock().expect("FakeProcessBackend 锁被毒化");
        state.calls += 1;
        state.last_wanted = wanted.to_vec();
        if state.fail {
            return SnapshotResult::Failed(super::process_snapshot::SnapshotFailure {
                code: SnapshotFailureCode::Snapshot,
            });
        }
        let entries = state
            .entries
            .iter()
            .filter(|entry| {
                wanted
                    .iter()
                    .any(|wanted| wanted.eq_ignore_ascii_case(&entry.basename))
            })
            .cloned()
            .collect();
        SnapshotResult::Ok(ProcessSnapshot { entries })
    }
}

/// 一条合成进程记录。
pub fn entry(pid: u32, image_path: &str) -> SnapshotEntry {
    let normalized = super::process_snapshot::normalize_image_path(image_path);
    let basename = normalized
        .rsplit('\\')
        .next()
        .unwrap_or("")
        .to_lowercase();
    SnapshotEntry {
        pid,
        basename,
        image_path: Some(normalized),
    }
}

/// 一条"读不到路径"的合成记录（模拟受保护进程）。
pub fn entry_unreadable(pid: u32, basename: &str) -> SnapshotEntry {
    SnapshotEntry {
        pid,
        basename: basename.to_lowercase(),
        image_path: None,
    }
}

// ---------------------------------------------------------------------------
// 注册表值存储
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct StoreState {
    value: Option<RawValue>,
    reads: u32,
    writes: Vec<String>,
    deletes: u32,
    read_error: Option<String>,
    write_error: Option<String>,
    delete_error: Option<String>,
    dishonest_write: Option<RawValue>,
}

/// 内存版 Run 值存储。
///
/// 可以模拟"写入撒谎"（写调用返回成功但读回是另一个值/根本没落盘），这是
/// 真实系统上极难复现、而 F19 必须挡住的一类失败。
#[derive(Debug, Default)]
pub struct InMemoryRunStore {
    state: Mutex<StoreState>,
}

impl InMemoryRunStore {
    /// 空（未登记）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 预置一个 REG_SZ 值。
    pub fn with_value(command_line: &str) -> Self {
        let store = Self::new();
        *store.state.lock().unwrap() = StoreState {
            value: Some(raw_sz(command_line)),
            ..StoreState::default()
        };
        store
    }

    /// 预置一个原始值（用于非 REG_SZ、坏编码等边界）。
    pub fn with_raw(raw: RawValue) -> Self {
        let store = Self::new();
        store.state.lock().unwrap().value = Some(raw);
        store
    }

    /// 让读取返回错误。
    pub fn set_read_error(&self, error: impl Into<String>) {
        self.state.lock().unwrap().read_error = Some(error.into());
    }

    /// 让写入返回错误。
    pub fn set_write_error(&self, error: impl Into<String>) {
        self.state.lock().unwrap().write_error = Some(error.into());
    }

    /// 让删除返回错误。
    pub fn set_delete_error(&self, error: impl Into<String>) {
        self.state.lock().unwrap().delete_error = Some(error.into());
    }

    /// 模拟"写入成功但落盘的是另一个值"。
    pub fn set_dishonest_write(&self, raw: RawValue) {
        self.state.lock().unwrap().dishonest_write = Some(raw);
    }

    /// 读取次数。
    pub fn read_count(&self) -> u32 {
        self.state.lock().unwrap().reads
    }

    /// 写入次数与内容。
    pub fn written(&self) -> Vec<String> {
        self.state.lock().unwrap().writes.clone()
    }

    /// 删除次数。
    pub fn delete_count(&self) -> u32 {
        self.state.lock().unwrap().deletes
    }
}

impl RunValueStore for InMemoryRunStore {
    fn read(&self) -> Result<Option<RawValue>, String> {
        let mut state = self.state.lock().unwrap();
        state.reads += 1;
        if let Some(error) = state.read_error.clone() {
            return Err(error);
        }
        Ok(state.value.clone())
    }

    fn write(&self, command_line: &str) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        state.writes.push(command_line.to_string());
        if let Some(error) = state.write_error.clone() {
            return Err(error);
        }
        let next = match state.dishonest_write.clone() {
            Some(raw) => raw,
            None => raw_sz(command_line),
        };
        state.value = Some(next);
        Ok(())
    }

    fn delete(&self) -> Result<(), String> {
        let mut state = self.state.lock().unwrap();
        state.deletes += 1;
        if let Some(error) = state.delete_error.clone() {
            return Err(error);
        }
        state.value = None;
        Ok(())
    }
}

/// 构造一个 REG_SZ 原始值（UTF-16LE + 结尾 NUL）。
pub fn raw_sz(text: &str) -> RawValue {
    RawValue {
        kind: super::autostart::REG_SZ_VALUE,
        bytes: utf16z(text),
    }
}

/// UTF-16LE 字节（含结尾 NUL）。
pub fn utf16z(text: &str) -> Vec<u8> {
    let mut bytes: Vec<u8> = text.encode_utf16().flat_map(|unit| unit.to_le_bytes()).collect();
    bytes.extend_from_slice(&[0, 0]);
    bytes
}
