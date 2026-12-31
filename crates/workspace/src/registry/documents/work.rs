//! 工作区草稿与确认收据。两者均独立于可删除的 SQLite 查询投影。

use super::{
    DocumentStore, LocalVault, Page, Uuid, io, private_directory, read_json, require_directory,
    write_json,
};
use gitspace_application::{
    policy::{PolicyStore, Source},
    work::{Decision, Notebook, WorkStore},
};
use std::path::PathBuf;

impl LocalVault {
    /// 恢复只读取本区的用户文件，不创建文件或重放历史操作。
    pub fn notebook(&self) -> io::Result<Notebook> {
        self.check()?;
        let book: Notebook = match read_json(&self.data().join("work-drafts.json")) {
            Ok(value) => value,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Notebook::empty(self.workspace()));
            }
            Err(e) => return Err(e),
        };
        book.check(self.workspace())?;
        if book.revision.is_none() {
            return Err(io::Error::other("草稿缺少条件版本"));
        }
        Ok(book)
    }

    /// 只有版本一致才整批保存本区草稿和选择。写失败保留界面输入。
    pub fn save_notebook(&self, mut book: Notebook) -> io::Result<Notebook> {
        let _guard = self.registry.lock_workspace(self.workspace())?;
        book.check(self.workspace())?;
        let current = self.notebook()?;
        if book.revision != current.revision {
            return Err(io::Error::other("其他窗口已改变草稿，请保留输入并重新加载"));
        }
        if book == current {
            return Ok(book);
        }
        const MAX_WORK_DRAFTS: usize = 64;
        const MAX_WORK_DRAFTS_BYTES: usize = 2 * 1024 * 1024;
        if book.drafts.len() > MAX_WORK_DRAFTS {
            return Err(io::Error::other(format!(
                "未立项草稿数量超过上限（最多 {MAX_WORK_DRAFTS} 条），请先清理或立项后再保存"
            )));
        }
        let encoded_len = serde_json::to_vec(&book).map_err(io::Error::other)?.len();
        if encoded_len > MAX_WORK_DRAFTS_BYTES {
            return Err(io::Error::other(
                "未立项草稿总大小超过 2 MiB 上限，请精简草稿内容后再保存",
            ));
        }
        book.revision = Some(Uuid::new_v4());
        write_json(
            &self.data().join("work-drafts.json"),
            &book,
            current.revision.is_some(),
        )?;
        if self.notebook()? != book {
            return Err(io::Error::other("保存后草稿版本变化，请重新核对"));
        }
        Ok(book)
    }

    /// 收据文件名只使用类型化的操作 ID。
    fn receipt(&self, operation: Uuid) -> PathBuf {
        self.data()
            .join("decisions")
            .join(format!("{operation}.json"))
    }

    /// 调用方持有工作区锁。临近发布再次核实区、登记、生效策略版本与自动立项策略开关。
    pub(super) fn record_decision(&self, decision: &Decision, page: &Page) -> io::Result<()> {
        let inputs = self.registry.inputs(self.workspace(), Source::Active)?;
        if !decision.matches(page)?
            || decision.workspace != self.workspace()
            || decision.after != page.version
            || decision.registration != self.entry.version
            || inputs.version != decision.policy
        {
            return Err(io::Error::other("立项或结案的身份、原文或策略版本发生变化"));
        }
        if decision.approval == Some(gitspace_domain::documents::ProjectApproval::AutoPolicy) {
            let (require_manual, _) = inputs
                .active
                .effective_manual_project_approval(Some(&inputs.global))
                .map_err(io::Error::other)?;
            if require_manual {
                return Err(io::Error::other(
                    "生效策略已切换为要求人工审核，已拒绝写入自动立项收据",
                ));
            }
        }
        let folder = self.data().join("decisions");
        match private_directory(&folder) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => require_directory(&folder)?,
            result => result?,
        }
        let path = self.receipt(decision.operation);
        // Git 已回读而文档替换曾中断时，重复提交同一个决定只能补写原文。
        if let Ok(existing) = read_json::<Decision>(&path) {
            return if existing == *decision {
                Ok(())
            } else {
                Err(io::Error::other("操作号已用于其他决定"))
            };
        }
        write_json(&path, decision, false)?;
        if &read_json::<Decision>(&path)? != decision {
            return Err(io::Error::other("确认凭据回读不一致"));
        }
        Ok(())
    }
}

impl WorkStore for LocalVault {
    /// 仅把当前工作区且业务字段与原决定一致的主记录视为可信。
    fn approved(&self, page: &Page) -> io::Result<bool> {
        let Some(project) = &page.document.project else {
            return Ok(false);
        };
        self.check()?;
        if page.document.key.workspace != self.workspace() {
            return Ok(false);
        }
        let operation = project.decision();
        let load = || -> io::Result<Decision> {
            require_directory(&self.data().join("decisions"))?;
            read_json(&self.receipt(operation))
        };
        match load() {
            Ok(receipt) => receipt.matches(page),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}
