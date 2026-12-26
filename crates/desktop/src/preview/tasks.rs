//! 细粒度异步任务调度与有界并发限制器。只读查询按资源通道独立取消与去重，写操作严格串行且不随切页中止。

use gitspace_workspace::CancelToken;
use gpui_kit::Task;
use std::{
    collections::{BTreeMap, VecDeque},
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Condvar, Mutex},
    task::{Context, Poll, Waker},
};

/// 后台读取通道。每个通道独立追踪加载状态与取消令牌，避免局部读取阻塞全窗交互。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Lane {
    /// 需求列表与主记录读取。
    Work,
    /// 文档根核对与索引刷新。
    Documents,
    /// 单仓 Git 快照与引用树读取。
    GitRepo,
    /// 轻量工作区/暂存区状态刷新（不重扫历史提交）。
    GitStatus,
    /// 提交历史增量分页。
    GitPageMore,
    /// 引用或工作树最新提交定位、页签恢复与检出选择器解析。
    GitLocate,
    /// 提交变更文件列表读取。
    GitCommit,
    /// 单文件差异与冲突侧读取。
    GitDiff,
    /// 逐行作者（Blame）读取。
    GitBlame,
    /// 历史路径与内容检索。
    GitSearch,
    /// 仓库全部文件树读取。
    GitTree,
    /// 仓库单文件只读预览。
    GitFile,
    /// 后台读取差异或文件内容写入剪贴板。
    GitCopy,
    /// 运维任务与进程视图读取。
    Ops,
    /// 运维后台次级水合（需求任务图、轻量工作树与 CI/CD 分支脚本）。
    OpsDetail,
    /// MCP 授权分工与审计读取。
    Mcp,
    /// 策略预览求值。
    Policy,
    /// 客户目录扫描。
    Scan,
}

/// 并发限制器内部状态。活动工作区优先获取槽位，后台任务在有高优等待者时让步。
struct LimiterState {
    active: usize,
    waiting_high: usize,
    max_concurrent: usize,
    next_waiter_id: u64,
    high_wakers: VecDeque<(u64, Waker)>,
    low_wakers: VecDeque<(u64, Waker)>,
}

fn wake_waiters(guard: &mut LimiterState) {
    let mut to_wake = Vec::new();
    while let Some((_, w)) = guard.high_wakers.pop_front() {
        to_wake.push(w);
    }
    if guard.waiting_high == 0 {
        while let Some((_, w)) = guard.low_wakers.pop_front() {
            to_wake.push(w);
        }
    }
    for w in to_wake {
        w.wake();
    }
}

/// 全局共享的只读并发门禁，约束同时执行的 Git 与磁盘读取数量以匹配 16 GB 本机内存预算。
pub(super) struct ReadLimiter {
    state: Arc<(Mutex<LimiterState>, Condvar)>,
}

/// 高优等待计数守卫，确保取消或异常退出时正确回收等待计数。
#[cfg(test)]
struct HighWaitGuard<'a> {
    state: &'a (Mutex<LimiterState>, Condvar),
}

#[cfg(test)]
impl Drop for HighWaitGuard<'_> {
    fn drop(&mut self) {
        let (lock, cvar) = self.state;
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.waiting_high = guard.waiting_high.saturating_sub(1);
        wake_waiters(&mut guard);
        cvar.notify_all();
    }
}

/// 已获得的并发槽位凭证，销毁时自动释放并唤醒等待任务。
pub(super) struct ReadPermit {
    state: Arc<(Mutex<LimiterState>, Condvar)>,
}

impl Drop for ReadPermit {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.active = guard.active.saturating_sub(1);
        wake_waiters(&mut guard);
        cvar.notify_all();
    }
}

/// 零线程阻塞的异步槽位获取 `Future`（避免在 `cx.background_spawn` 内同步 `Condvar::wait_timeout` 占满执行器）。
struct AcquireFuture {
    state: Arc<(Mutex<LimiterState>, Condvar)>,
    high_priority: bool,
    cancel: CancelToken,
    waiter_id: Option<u64>,
    registered_high: bool,
}

impl Future for AcquireFuture {
    type Output = io::Result<ReadPermit>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.cancel.is_cancelled() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "已取消查询",
            )));
        }
        let state = self.state.clone();
        let (lock, _) = &*state;
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let blocked_by_high =
            !self.high_priority && (guard.waiting_high > 0 || !guard.high_wakers.is_empty());
        if guard.active < guard.max_concurrent && !blocked_by_high {
            guard.active += 1;
            if self.registered_high {
                guard.waiting_high = guard.waiting_high.saturating_sub(1);
                self.registered_high = false;
            }
            if let Some(id) = self.waiter_id.take() {
                guard.high_wakers.retain(|(wid, _)| *wid != id);
                guard.low_wakers.retain(|(wid, _)| *wid != id);
            }
            return Poll::Ready(Ok(ReadPermit {
                state: self.state.clone(),
            }));
        }
        if self.high_priority && !self.registered_high {
            guard.waiting_high += 1;
            self.registered_high = true;
        }
        let id = match self.waiter_id {
            Some(id) => id,
            None => {
                guard.next_waiter_id = guard.next_waiter_id.wrapping_add(1);
                let id = guard.next_waiter_id;
                self.waiter_id = Some(id);
                id
            }
        };
        let queue = if self.high_priority {
            &mut guard.high_wakers
        } else {
            &mut guard.low_wakers
        };
        if let Some((_, existing)) = queue.iter_mut().find(|(wid, _)| *wid == id) {
            existing.clone_from(cx.waker());
        } else {
            queue.push_back((id, cx.waker().clone()));
        }
        Poll::Pending
    }
}

impl Drop for AcquireFuture {
    fn drop(&mut self) {
        if !self.registered_high && self.waiter_id.is_none() {
            return;
        }
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.registered_high {
            guard.waiting_high = guard.waiting_high.saturating_sub(1);
            self.registered_high = false;
        }
        if let Some(id) = self.waiter_id.take() {
            guard.high_wakers.retain(|(wid, _)| *wid != id);
            guard.low_wakers.retain(|(wid, _)| *wid != id);
        }
        wake_waiters(&mut guard);
        cvar.notify_all();
    }
}

impl ReadLimiter {
    /// 创建带并发上限的只读门禁。下限固定为 1，上限为 8。
    pub(super) fn new(max_concurrent: usize) -> Self {
        Self {
            state: Arc::new((
                Mutex::new(LimiterState {
                    active: 0,
                    waiting_high: 0,
                    max_concurrent: max_concurrent.clamp(1, 8),
                    next_waiter_id: 0,
                    high_wakers: VecDeque::new(),
                    low_wakers: VecDeque::new(),
                }),
                Condvar::new(),
            )),
        }
    }

    /// 异步等待可用槽位（不阻塞后台执行器工作线程）；等待期间被取消则返回 `Interrupted`。
    pub(super) fn acquire_async(
        &self,
        high_priority: bool,
        cancel: &CancelToken,
    ) -> impl Future<Output = io::Result<ReadPermit>> {
        AcquireFuture {
            state: self.state.clone(),
            high_priority,
            cancel: cancel.clone(),
            waiter_id: None,
            registered_high: false,
        }
    }

    /// 动态更新最大并发读取槽位数并唤醒等待队列。
    pub(super) fn set_max_concurrent(&self, limit: usize) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.max_concurrent = limit.clamp(1, 8);
        wake_waiters(&mut guard);
        cvar.notify_all();
    }

    /// 阻塞等待可用槽位；若等待期间收到取消令牌则立即退出（当前仅由同步单测复用）。
    #[cfg(test)]
    pub(super) fn acquire(
        &self,
        high_priority: bool,
        cancel: &CancelToken,
    ) -> io::Result<ReadPermit> {
        cancel.check()?;
        let (lock, cvar) = &*self.state;
        // 快路径：无争用时直接获取槽位，避免无谓增减 waiting_high。
        {
            let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let blocked_by_high = !high_priority && guard.waiting_high > 0;
            if guard.active < guard.max_concurrent && !blocked_by_high {
                guard.active += 1;
                return Ok(ReadPermit {
                    state: self.state.clone(),
                });
            }
            if high_priority {
                guard.waiting_high += 1;
            }
        }
        // `_high` 必须声明在 `guard` 之前，确保函数返回或展开时先释放互斥锁再回收 waiting_high。
        let _high = high_priority.then_some(HighWaitGuard { state: &self.state });
        let mut guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if cancel.is_cancelled() {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "已取消查询"));
            }
            let blocked_by_high = !high_priority && guard.waiting_high > 0;
            if guard.active < guard.max_concurrent && !blocked_by_high {
                guard.active += 1;
                return Ok(ReadPermit {
                    state: self.state.clone(),
                });
            }
            let (next, _) = cvar
                .wait_timeout(guard, std::time::Duration::from_millis(25))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next;
        }
    }
}

/// 单个读取通道的在途任务槽位。
struct ReadSlot {
    epoch: u64,
    label: &'static str,
    dedup: Option<String>,
    cancel: CancelToken,
    /// 同键在途时若又收到新的外部/补偿刷新请求，则置位以便完成后立即补跑一次。
    rerun_pending: bool,
    _task: Option<Task<()>>,
}

/// 串行写操作槽位。切换工作区标签或刷新视图不得中止已发起的写入。
struct WriteOp {
    id: u64,
    label: &'static str,
}

/// 单工作区独占的异步任务管理器。支持全局串行写与按物理仓（`common_dir`）隔离的并发 Git 写。
#[derive(Default)]
pub(super) struct TaskHub {
    reads: BTreeMap<Lane, ReadSlot>,
    next_gen: u64,
    write: Option<WriteOp>,
    repo_writes: BTreeMap<PathBuf, WriteOp>,
}

impl TaskHub {
    /// 判断是否存在全局工作区写操作。
    pub(super) fn is_writing_global(&self) -> bool {
        self.write.is_some()
    }

    /// 判断指定物理仓是否被全局写入或本仓写入占用。
    pub(super) fn is_writing_repo(&self, common_dir: &Path) -> bool {
        self.write.is_some() || self.repo_writes.contains_key(common_dir)
    }

    /// 判断本工作区是否存在任意在途写操作（全局或任一物理仓）。
    pub(super) fn is_writing(&self) -> bool {
        self.write.is_some() || !self.repo_writes.is_empty()
    }

    /// 返回当前写操作的可读提示文案。
    pub(super) fn write_label(&self) -> Option<&'static str> {
        self.write
            .as_ref()
            .map(|w| w.label)
            .or_else(|| self.repo_writes.values().next().map(|w| w.label))
    }

    /// 判断指定读取通道是否仍在执行。
    pub(super) fn is_loading(&self, lane: Lane) -> bool {
        self.reads.contains_key(&lane)
    }

    /// 判断是否存在任意在途读取任务。
    pub(super) fn any_loading(&self) -> bool {
        !self.reads.is_empty()
    }

    /// 按优先级顺序返回首个正在执行的读取通道提示。
    pub(super) fn loading_label_for(&self, lanes: &[Lane]) -> Option<&'static str> {
        lanes
            .iter()
            .find_map(|lane| self.reads.get(lane).map(|slot| slot.label))
    }

    /// 在指定通道启动新读取。若同通道已有完全相同的去重键在途则返回 `None` 合并重复请求。
    pub(super) fn begin_read(
        &mut self,
        lane: Lane,
        label: &'static str,
        dedup: Option<String>,
    ) -> Option<(u64, CancelToken)> {
        if let Some(existing) = self.reads.get_mut(&lane)
            && dedup.is_some()
            && existing.dedup == dedup
        {
            existing.rerun_pending = true;
            return None;
        }
        if let Some(previous) = self.reads.remove(&lane) {
            previous.cancel.cancel();
        }
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let epoch = self.next_gen;
        let cancel = CancelToken::new();
        self.reads.insert(
            lane,
            ReadSlot {
                epoch,
                label,
                dedup,
                cancel: cancel.clone(),
                rerun_pending: false,
                _task: None,
            },
        );
        Some((epoch, cancel))
    }

    /// 绑定异步任务句柄至对应代次槽位；若已被新请求取代则直接丢弃。
    pub(super) fn attach_read_task(&mut self, lane: Lane, epoch: u64, task: Task<()>) {
        if let Some(slot) = self.reads.get_mut(&lane)
            && slot.epoch == epoch
        {
            slot._task = Some(task);
        }
    }

    /// 结束指定代次的读取任务；返回 `(是否匹配当前代次, 是否需要在结束后立即补跑一次)`。
    pub(super) fn finish_read_with_rerun(&mut self, lane: Lane, epoch: u64) -> (bool, bool) {
        if self
            .reads
            .get(&lane)
            .is_some_and(|slot| slot.epoch == epoch)
            && let Some(slot) = self.reads.remove(&lane)
        {
            return (true, slot.rerun_pending);
        }
        (false, false)
    }

    /// 在发起或完成写操作时失效同域旧读取任务，防止旧快照回写覆盖最新本地状态。
    pub(super) fn invalidate_read_lane(&mut self, lane: Lane) {
        self.cancel_lane(lane);
    }

    /// 判断指定读取通道当前是否仍有在途任务。
    pub(super) fn is_lane_active(&self, lane: Lane) -> bool {
        self.reads.contains_key(&lane)
    }

    /// 主动取消单个读取通道并尝试终止其只读子进程。
    pub(super) fn cancel_lane(&mut self, lane: Lane) {
        if let Some(slot) = self.reads.remove(&lane) {
            slot.cancel.cancel();
        }
    }

    /// 取消全部只读通道，但绝不中止已开始的串行写操作。
    pub(super) fn cancel_all_reads(&mut self) {
        for (_, slot) in std::mem::take(&mut self.reads) {
            slot.cancel.cancel();
        }
    }

    /// 启动串行写操作；已有全局写入或任意按仓写入在途时拒绝并发启动。
    pub(super) fn begin_write(&mut self, label: &'static str) -> Option<u64> {
        if self.write.is_some() || !self.repo_writes.is_empty() {
            return None;
        }
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let id = self.next_gen;
        self.write = Some(WriteOp { id, label });
        Some(id)
    }

    /// 结束对应 ID 的写操作并返回是否匹配。
    pub(super) fn finish_write(&mut self, id: u64) -> bool {
        if self.write.as_ref().is_some_and(|w| w.id == id) {
            self.write = None;
            return true;
        }
        false
    }

    /// 为指定物理仓启动写操作；若存在全局写入或同仓写入在途则拒绝并发启动。
    pub(super) fn begin_repo_write(
        &mut self,
        common_dir: PathBuf,
        label: &'static str,
    ) -> Option<u64> {
        if self.write.is_some() || self.repo_writes.contains_key(&common_dir) {
            return None;
        }
        self.next_gen = self.next_gen.wrapping_add(1).max(1);
        let id = self.next_gen;
        self.repo_writes.insert(common_dir, WriteOp { id, label });
        Some(id)
    }

    /// 结束指定物理仓的写操作并返回是否匹配。
    pub(super) fn finish_repo_write(&mut self, common_dir: &Path, id: u64) -> bool {
        if self.repo_writes.get(common_dir).is_some_and(|w| w.id == id) {
            self.repo_writes.remove(common_dir);
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 验证并发门禁在满载时会阻塞低优/新请求，高优争用与取消唤醒均不死锁。
    #[test]
    fn limiter_enforces_cap_and_respects_cancel() {
        let limiter = Arc::new(ReadLimiter::new(1));
        let ok_token = CancelToken::new();
        let permit = limiter.acquire(true, &ok_token);
        assert!(permit.is_ok());

        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            limiter.acquire(false, &cancelled).err().map(|e| e.kind()),
            Some(io::ErrorKind::Interrupted)
        );

        let waiter_limiter = limiter.clone();
        let waiter_token = ok_token.clone();
        let handle = std::thread::spawn(move || waiter_limiter.acquire(true, &waiter_token));
        std::thread::sleep(Duration::from_millis(10));
        drop(permit);
        assert!(handle.join().is_ok_and(|res| res.is_ok()));
    }

    /// 验证通道相互独立、同键去重、新请求取消旧令牌，以及取消全部读取不中断写操作。
    #[test]
    fn task_hub_isolates_lanes_dedups_and_preserves_write() {
        let mut hub = TaskHub::default();
        let first_diff = hub.begin_read(Lane::GitDiff, "diff", Some("a".into()));
        assert!(first_diff.is_some());
        // 相同去重键合并。
        assert!(
            hub.begin_read(Lane::GitDiff, "diff", Some("a".into()))
                .is_none()
        );
        // 不同通道独立并发。
        let commit = hub.begin_read(Lane::GitCommit, "commit", Some("c1".into()));
        assert!(commit.is_some());
        assert!(hub.is_loading(Lane::GitDiff));
        assert!(hub.is_loading(Lane::GitCommit));

        // 新 diff 请求取消旧 diff 令牌。
        let (old_gen, old_tok) = match first_diff {
            Some(pair) => pair,
            None => return,
        };
        let second_diff = hub.begin_read(Lane::GitDiff, "diff", Some("b".into()));
        assert!(second_diff.is_some());
        assert!(old_tok.is_cancelled());
        assert!(!hub.finish_read_with_rerun(Lane::GitDiff, old_gen).0);

        // 写操作不受 cancel_all_reads 影响。
        let write_id = hub.begin_write("write");
        assert!(write_id.is_some());
        assert!(hub.begin_write("second").is_none());
        hub.cancel_all_reads();
        assert!(!hub.any_loading());
        assert!(hub.is_writing());
        if let Some(id) = write_id {
            assert!(hub.finish_write(id));
        }
        assert!(!hub.is_writing());
    }

    /// 验证提高并发上限会立即唤醒阻塞中的等待任务。
    #[test]
    fn limiter_set_max_concurrent_wakes_waiters() {
        let limiter = Arc::new(ReadLimiter::new(1));
        let token = CancelToken::new();
        let permit = limiter.acquire(true, &token);
        assert!(permit.is_ok());

        let waiter_limiter = limiter.clone();
        let waiter_token = token.clone();
        let handle = std::thread::spawn(move || waiter_limiter.acquire(false, &waiter_token));
        std::thread::sleep(Duration::from_millis(10));
        limiter.set_max_concurrent(2);
        assert!(handle.join().is_ok_and(|res| res.is_ok()));
        drop(permit);
    }

    /// 验证不同物理仓可并发写入、同仓互斥、全局写入阻断新仓写入且取消读取不影响仓写锁。
    #[test]
    fn task_hub_scopes_repo_writes_per_common_dir() {
        let mut hub = TaskHub::default();
        let repo_a = PathBuf::from("/ws/a/.git");
        let repo_b = PathBuf::from("/ws/b/.git");
        let a1 = hub.begin_repo_write(repo_a.clone(), "fetch a");
        assert!(a1.is_some());
        assert!(hub.begin_repo_write(repo_a.clone(), "push a").is_none());
        let b1 = hub.begin_repo_write(repo_b.clone(), "stage b");
        assert!(b1.is_some());
        assert!(hub.is_writing_repo(&repo_a));
        assert!(hub.is_writing_repo(&repo_b));
        assert!(!hub.is_writing_global());

        hub.cancel_all_reads();
        assert!(hub.is_writing_repo(&repo_a));
        assert!(hub.is_writing_repo(&repo_b));

        if let Some(id) = a1 {
            assert!(hub.finish_repo_write(&repo_a, id));
        }
        assert!(!hub.is_writing_repo(&repo_a));
        assert!(hub.is_writing_repo(&repo_b));

        let g = hub.begin_write("policy");
        assert!(g.is_none());
        if let Some(id) = b1 {
            assert!(hub.finish_repo_write(&repo_b, id));
        }
        let g = hub.begin_write("policy");
        assert!(g.is_some());
        assert!(hub.begin_repo_write(repo_a, "commit a").is_none());
        if let Some(id) = g {
            assert!(hub.finish_write(id));
        }
        assert!(!hub.is_writing());
    }

    /// 验证同键在途时再次请求会标记 `rerun_pending`，且 `invalidate_read_lane` 会丢弃旧读取代际。
    #[test]
    fn task_hub_rerun_pending_and_invalidate_read_lane() {
        let mut hub = TaskHub::default();
        let (ep1, tok1) = match hub.begin_read(Lane::Work, "读取需求", Some("ws:false".into()))
        {
            Some(pair) => pair,
            None => return,
        };
        // 同键重复触发不再返回新任务，而是在完成时触发补跑。
        assert!(
            hub.begin_read(Lane::Work, "读取需求", Some("ws:false".into()))
                .is_none()
        );
        assert_eq!(hub.finish_read_with_rerun(Lane::Work, ep1), (true, true));
        assert!(!tok1.is_cancelled());

        // 写操作失效读取通道后，旧在途读取结果必须被丢弃且令牌取消。
        let (ep2, tok2) = match hub.begin_read(Lane::Work, "读取需求", Some("ws:false".into()))
        {
            Some(pair) => pair,
            None => return,
        };
        hub.invalidate_read_lane(Lane::Work);
        assert!(tok2.is_cancelled());
        assert_eq!(hub.finish_read_with_rerun(Lane::Work, ep2), (false, false));
    }

    #[test]
    fn limiter_acquire_async_respects_slots_priority_and_cancel() {
        let limiter = ReadLimiter::new(1);
        let tok_hold = CancelToken::new();
        let permit = limiter.acquire(true, &tok_hold);
        assert!(permit.is_ok());

        let tok_cancelled = CancelToken::new();
        tok_cancelled.cancel();
        let fut_cancel = limiter.acquire_async(false, &tok_cancelled);
        let err = futures_util_noop_poll(fut_cancel);
        assert!(matches!(
            err,
            Poll::Ready(Err(ref e)) if e.kind() == io::ErrorKind::Interrupted
        ));

        let tok_wait = CancelToken::new();
        let mut fut_wait = Box::pin(limiter.acquire_async(true, &tok_wait));
        assert!(matches!(poll_once(fut_wait.as_mut()), Poll::Pending));
        drop(permit);
        assert!(matches!(poll_once(fut_wait.as_mut()), Poll::Ready(Ok(_))));
    }

    fn poll_once<F: Future>(fut: Pin<&mut F>) -> Poll<F::Output> {
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        fut.poll(&mut cx)
    }

    fn futures_util_noop_poll<F: Future>(fut: F) -> Poll<F::Output> {
        let mut fut = std::pin::pin!(fut);
        poll_once(fut.as_mut())
    }

    /// 压力测试：高频 200 次通道取消/去重、活跃标签高优先级抢占 8 个后台等待者及按物理仓写锁隔离。
    #[test]
    fn task_hub_and_read_limiter_high_contention_stress() {
        let mut hub = TaskHub::default();
        let t0 = std::time::Instant::now();
        for i in 0..200usize {
            let key = format!("dedup-{}", i % 10);
            let started = hub.begin_read(Lane::GitDiff, "差异读取", Some(key.clone()));
            assert!(started.is_some());
            // 同一 dedup 键在途时应直接去重
            let dup = hub.begin_read(Lane::GitDiff, "差异读取", Some(key));
            assert!(dup.is_none());
            if let Some((epoch, cancel)) = started {
                assert!(!cancel.is_cancelled());
                hub.cancel_lane(Lane::GitDiff);
                assert!(cancel.is_cancelled());
                assert!(!hub.finish_read_with_rerun(Lane::GitDiff, epoch).0);
            }
        }
        // 不同物理仓写通道互不干扰
        let w1 = hub.begin_repo_write(PathBuf::from("/tmp/repo-a/.git"), "写 A");
        let w2 = hub.begin_repo_write(PathBuf::from("/tmp/repo-b/.git"), "写 B");
        let w1_dup = hub.begin_repo_write(PathBuf::from("/tmp/repo-a/.git"), "写 A 冲突");
        assert!(w1.is_some());
        assert!(w2.is_some());
        assert!(w1_dup.is_none());
        if let Some(ep) = w1 {
            hub.finish_repo_write(Path::new("/tmp/repo-a/.git"), ep);
        }
        if let Some(ep) = w2 {
            hub.finish_repo_write(Path::new("/tmp/repo-b/.git"), ep);
        }

        // 高优先级活跃标签抢占 8 个低优先级后台等待者
        let limiter = ReadLimiter::new(1);
        let hold_tok = CancelToken::new();
        let hold = limiter.acquire(true, &hold_tok);
        assert!(hold.is_ok());

        let low_tok = CancelToken::new();
        let mut low_futs: Vec<_> = (0..8)
            .map(|_| Box::pin(limiter.acquire_async(false, &low_tok)))
            .collect();
        for f in &mut low_futs {
            assert!(matches!(poll_once(f.as_mut()), Poll::Pending));
        }
        let high_tok = CancelToken::new();
        let mut high_fut = Box::pin(limiter.acquire_async(true, &high_tok));
        assert!(matches!(poll_once(high_fut.as_mut()), Poll::Pending));

        drop(hold);
        let high_permit = poll_once(high_fut.as_mut());
        assert!(matches!(high_permit, Poll::Ready(Ok(_))));
        for f in &mut low_futs {
            assert!(matches!(poll_once(f.as_mut()), Poll::Pending));
        }
        drop(high_permit);
        eprintln!(
            "[STRESS][desktop::tasks] 200 cancel/dedup cycles + 8-waiter preemption elapsed={:?}",
            t0.elapsed()
        );
    }
}
