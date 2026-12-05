//! 可取消后台任务：结果通道、取消、Drop 收尾。

use astradock_gpui_prototype::services::job::{CancelToken, Job, JobPoll};
use std::time::Duration;

#[test]
fn job_delivers_items_then_closes() {
    let job = Job::<u32>::spawn(|_cancel, sender| {
        for value in 0..3 {
            let _ = sender.send(value);
        }
    });
    let mut seen = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        match job.poll() {
            JobPoll::Item(value) => seen.push(value),
            JobPoll::Closed => break,
            JobPoll::Empty => {
                assert!(std::time::Instant::now() < deadline, "任务超时未结束");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
    assert_eq!(seen, vec![0, 1, 2]);
}

#[test]
fn cancel_token_is_observable_from_the_job() {
    let job = Job::<()>::spawn(|cancel, _sender| {
        while !cancel.is_cancelled() {
            if !cancel.sleep(Duration::from_millis(10)) {
                break;
            }
        }
    });
    assert!(!job.is_cancelled());
    job.cancel();
    assert!(job.is_cancelled());
}

#[test]
fn cancel_and_join_terminates_a_long_running_job_quickly() {
    let mut job = Job::<()>::spawn(|cancel, _sender| {
        // 模拟一次很长的工作；只有取消位能让它退出。
        let _ = cancel.sleep(Duration::from_secs(30));
    });
    let started = std::time::Instant::now();
    job.cancel_and_join();
    assert!(job.joined());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "取消必须让线程在有限时间内退出，实际 {:?}",
        started.elapsed()
    );
}

#[test]
fn drop_cancels_and_joins_without_leaking() {
    let started = std::time::Instant::now();
    {
        let _job = Job::<()>::spawn(|cancel, _sender| {
            let _ = cancel.sleep(Duration::from_secs(30));
        });
    }
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "Drop 必须收尾，实际 {:?}",
        started.elapsed()
    );
}

#[test]
fn sleep_reports_cancellation() {
    let token = CancelToken::new();
    token.cancel();
    assert!(!token.sleep(Duration::from_millis(50)), "已取消时不应睡满");
    let fresh = CancelToken::shared();
    assert!(fresh.sleep(Duration::from_millis(10)), "未取消时应睡满");
}
