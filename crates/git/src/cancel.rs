//! 只读 Git 子进程的协作取消令牌。仅用于可安全中断的读取查询，禁止用于任何写操作。

use std::{
    io,
    process::Child,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
    },
};

type ChildSlot = Weak<Mutex<Option<Child>>>;

/// 线程安全的取消令牌，可同时标记取消状态并终止正在运行的只读子进程。
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    children: Arc<Mutex<Vec<ChildSlot>>>,
}

impl CancelToken {
    /// 创建尚未取消的新令牌。
    pub fn new() -> Self {
        Self::default()
    }

    /// 标记为已取消，并尝试终止所有已登记且仍在执行的只读子进程。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        let handles = {
            let mut list = self
                .children
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            list.drain(..)
                .filter_map(|weak| weak.upgrade())
                .collect::<Vec<_>>()
        };
        for handle in handles {
            let mut guard = handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(child) = guard.as_mut() {
                let _ = child.kill();
            }
        }
    }

    /// 判断是否已经请求取消。
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// 获取底层原子取消标志引用，供已有的长任务执行器轮询使用。
    pub fn flag(&self) -> &AtomicBool {
        &self.cancelled
    }

    /// 若已取消则返回中断错误，供后台读取在启动子进程前快速退出。
    pub fn check(&self) -> io::Result<()> {
        if self.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消查询"));
        }
        Ok(())
    }

    /// 登记只读子进程句柄；若登记时令牌已取消，则立即终止以消除竞态窗口。
    pub(crate) fn register(&self, holder: &Arc<Mutex<Option<Child>>>) {
        {
            let mut list = self
                .children
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            list.retain(|weak| weak.strong_count() > 0);
            list.push(Arc::downgrade(holder));
        }
        if self.is_cancelled() {
            let mut guard = holder
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(child) = guard.as_mut() {
                let _ = child.kill();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取消令牌置位后应立即通过 `check()` 返回 `Interrupted` 错误。
    #[test]
    fn cancel_sets_flag_and_returns_interrupted() {
        let token = CancelToken::new();
        assert!(!token.is_cancelled());
        assert!(token.check().is_ok());

        token.cancel();
        assert!(token.is_cancelled());
        assert_eq!(
            token.check().err().map(|e| e.kind()),
            Some(io::ErrorKind::Interrupted)
        );
    }
}
