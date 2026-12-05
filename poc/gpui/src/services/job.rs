//! 可取消的后台任务（服务层线程解绑的唯一入口）。
//!
//! # 为什么要有它
//!
//! 平台服务里需要"离开 UI 线程去做、但退出时必须能停下来"的工作：读写注册表、
//! 采样进程快照。直接 `std::thread::spawn` 的问题是收尾——调用点通常只持有
//! 一个句柄，忘了 join 就留下一个跑到进程结束的线程，而它可能还握着配置锁。
//!
//! [`Job`] 把三件事绑在一起：取消位、结果通道、线程句柄。[`Job::drop`] 先置
//! 取消位再 join，所以只要工作函数按 [`CancelToken::sleep`] 分片等待，收尾
//! 就一定有界。工作函数**必须**周期性检查取消位（这是唯一的契约）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 取消位。可跨线程克隆。
#[derive(Clone, Debug)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
}

impl Default for CancelToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelToken {
    /// 独立取消位。`Job::spawn` 与上层自带线程都用它构造。
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 与 [`CancelToken::new`] 同义，读起来更明确（供上层自带线程时使用）。
    pub fn shared() -> Self {
        Self::new()
    }

    /// 是否已被要求取消。
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 置取消位。已取消时是幂等的。
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// 分片睡眠：最多睡 `total`，每片 20ms 检查一次取消。
    ///
    /// 返回 `false` 表示被取消，调用方应立即返回；返回 `true` 表示睡满。
    pub fn sleep(&self, total: Duration) -> bool {
        const SLICE: Duration = Duration::from_millis(20);
        let deadline = Instant::now() + total;
        loop {
            if self.is_cancelled() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            thread::sleep((deadline - now).min(SLICE));
        }
    }
}

/// 从任务里取结果的方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobPoll<T> {
    /// 取到一条结果。
    Item(T),
    /// 暂时没有，但任务仍在跑。
    Empty,
    /// 任务已结束且通道已断（或已 join）。
    Closed,
}

/// 可取消的后台任务。
///
/// `T` 是任务通过通道发回的结果类型。任务可以发 0 条或多条。
pub struct Job<T> {
    rx: Receiver<T>,
    token: CancelToken,
    join: Option<JoinHandle<()>>,
}

impl<T: Send + 'static> Job<T> {
    /// 启动任务。`work` 收到取消位与发送端；发送端断开即视为任务结束。
    pub fn spawn<F>(work: F) -> Job<T>
    where
        F: FnOnce(CancelToken, Sender<T>) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let token = CancelToken::new();
        let worker_token = token.clone();
        let handle = thread::Builder::new()
            .name("astradock-service-job".to_string())
            .spawn(move || work(worker_token, tx))
            .expect("无法创建服务线程");
        Job {
            rx,
            token,
            join: Some(handle),
        }
    }

    /// 非阻塞取结果。
    pub fn poll(&self) -> JobPoll<T> {
        match self.rx.try_recv() {
            Ok(item) => JobPoll::Item(item),
            Err(TryRecvError::Empty) => JobPoll::Empty,
            Err(TryRecvError::Disconnected) => JobPoll::Closed,
        }
    }

    /// 带超时取结果。
    pub fn next_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        self.rx.recv_timeout(timeout)
    }

    /// 取消位是否已置位。
    pub fn is_cancelled(&self) -> bool {
        self.token.is_cancelled()
    }

    /// 只置取消位，不等线程结束（供 UI 线程的 "取消" 按钮使用）。
    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// 置取消位并 join。可重复调用。
    pub fn cancel_and_join(&mut self) {
        self.token.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }

    /// 不取消，等任务自然结束并 join。
    pub fn wait(&mut self) {
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }

    /// 是否已经 join 过（线程句柄已被取走）。
    pub fn joined(&self) -> bool {
        self.join.is_none()
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.token.cancel();
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}
