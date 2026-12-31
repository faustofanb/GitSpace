//! 历史文档按原始字节和独立决策保存。归档不依赖任务目录仍在磁盘。
use super::read_regular;
use crate::{LocalVault, LocalWorkspace};
use gitspace_application::{
    documents::{DocumentStore, Page},
    policy::Fingerprint,
    rounds::Reopen,
    work::WorkStore,
};
use gitspace_domain::documents::Frozen;
use std::{
    fs::File,
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
};

impl LocalVault {
    /// 摘要只参与受管文件名，不从 Markdown 接收路径。
    fn archived_path(&self, record: &Frozen) -> io::Result<PathBuf> {
        if record.version.len() != 64 || !record.version.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(io::Error::other("历史版本无效"));
        }
        Ok(self
            .data()
            .join(format!("round-{}-{}.md", record.operation, record.version)))
    }

    /// 加载同一需求受管原件，重新验证归属、操作号、版本和完成状态。
    pub fn archived(&self, current: &Page, record: &Frozen) -> io::Result<Arc<Page>> {
        if !self.approved(current)?
            || !current
                .document
                .project
                .as_ref()
                .is_some_and(|p| p.history.contains(record))
        {
            return Err(io::Error::other("轮次不在已核准的历史中"));
        }
        let data = read_regular(&self.archived_path(record)?, 4 * 1024 * 1024)?;
        if Fingerprint::bytes(&data).0 != record.version {
            return Err(io::Error::other("历史原文已被改写"));
        }
        let old = Page::parse(
            self.workspace(),
            self.layout(),
            current.path.clone(),
            String::from_utf8(data).map_err(io::Error::other)?.into(),
        )
        .map_err(io::Error::other)?;
        if old.document.key != current.document.key
            || old.document.round != Some(record.round)
            || old.document.state.as_deref() != Some("done")
            || !old
                .document
                .project
                .as_ref()
                .is_some_and(|p| p.decision() == record.operation)
            || !self.approved(&old)?
        {
            return Err(io::Error::other("上轮主记录或凭据不符"));
        }
        Ok(Arc::new(old))
    }
}

impl LocalWorkspace {
    /// 先冻结已完成原文，再走单次主记录替换，崩溃重试只接受完全相同的原件。
    pub fn reopen(&self, plan: &Reopen) -> io::Result<Arc<Page>> {
        let _lock = self
            .registry
            .lock_workspace(plan.page().document.key.workspace)?;
        let vault = self.review_vault_locked(plan.page())?;
        let write = plan.recheck(self, &vault)?;
        let dest = vault.archived_path(plan.prior())?;
        if !dest.try_exists()? {
            let mut temp = tempfile::NamedTempFile::new_in(vault.data())?;
            temp.write_all(plan.page().raw.as_bytes())?;
            temp.as_file().sync_all()?;
            temp.persist_noclobber(&dest).map_err(|e| e.error)?;
            #[cfg(unix)]
            File::open(vault.data())?.sync_all()?;
        }
        if read_regular(&dest, 4 * 1024 * 1024)? != plan.page().raw.as_bytes() {
            return Err(io::Error::other("历史版本不符，保留完成轮次"));
        }
        let new = write.proposed().clone();
        vault
            .publish_locked(write)
            .map_err(|_| io::Error::other("重开主记录保存未通过，请重读原文"))?;
        Ok(new)
    }
}
