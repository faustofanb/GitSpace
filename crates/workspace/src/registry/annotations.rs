//! 单工作区 Git 差异行级批注的持久化模型与并发安全存取实现。

use super::*;

/// 行级代码批注与受管需求审阅文档 `review-notes.md` 的同步状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnotationSyncState {
    /// 仅保存在本地工作区（非受管需求树或未触发同步）。
    #[default]
    LocalOnly,
    /// 正在同步或等待重试。
    Pending,
    /// 已同步至受管需求审阅文档。
    Synced,
    /// 同步失败（本地批注仍安全保留）。
    Failed,
    /// 本地与官方审阅文档状态已分歧，需人工复核或恢复。
    Diverged,
}

/// 单工作区可持久化的 Git 差异行级批注，存储于 `<workspace_uid>/git-annotations.json`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLineAnnotation {
    /// 批注唯一标识。
    pub id: uuid::Uuid,
    /// 所属检出相对工作区的路径。
    pub checkout_rel: String,
    /// 文件相对检出根的路径。
    pub file_path: String,
    /// 变更侧键（`working` / `index` / `new` / `conflict` / `commit:<short>`）。
    pub side_key: String,
    /// 是否锚定在左侧（旧版本/删除行）。
    pub left: bool,
    /// 目标源码行号（1-based）。
    pub line_no: usize,
    /// 创建时的代码行摘要。
    pub snippet: String,
    /// 锚定行原始全文（去换行，用于防漂移定位）。
    #[serde(default)]
    pub line_text: String,
    /// 锚定行上一行原始文本（用于行内容改写后的上下文重定位）。
    #[serde(default)]
    pub context_before: Option<String>,
    /// 锚定行下一行原始文本（用于行内容改写后的上下文重定位）。
    #[serde(default)]
    pub context_after: Option<String>,
    /// 批注正文。
    pub body: String,
    /// 是否已标记解决。
    #[serde(default)]
    pub resolved: bool,
    /// 可选关联需求编号（需求工作树内自动绑定）。
    #[serde(default)]
    pub linked_req_id: Option<String>,
    /// 可选关联的需求审阅文档 `review-notes.md` 批注唯一标识。
    #[serde(default)]
    pub linked_note_id: Option<uuid::Uuid>,
    /// 与官方需求审阅文档的同步状态（旧版 JSON 缺失时默认为 `local_only`）。
    #[serde(default)]
    pub sync_state: AnnotationSyncState,
    /// 最近一次同步失败或分歧原因摘要。
    #[serde(default)]
    pub sync_error: Option<String>,
    /// 创建时间（可读本地时间戳）。
    pub created_at: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct GitAnnotationsFile {
    schema_version: u32,
    #[serde(default)]
    items: Vec<GitLineAnnotation>,
}

const MAX_GIT_ANNOTATIONS_ITEMS: usize = 2000;
const MAX_GIT_ANNOTATIONS_BYTES: usize = 4 * 1024 * 1024;

/// 校验并限制批注台账总量（最多 2000 条且序列化后不超过 4 MiB）。
fn enforce_annotations_cap(file: &mut GitAnnotationsFile) -> io::Result<()> {
    if file.items.len() > MAX_GIT_ANNOTATIONS_ITEMS {
        let drop_n = file.items.len() - MAX_GIT_ANNOTATIONS_ITEMS;
        file.items.drain(0..drop_n);
    }
    let bytes = serde_json::to_vec(file).map_err(io::Error::other)?;
    if bytes.len() > MAX_GIT_ANNOTATIONS_BYTES {
        return Err(io::Error::other(
            "Git 行级批注文件超过 4 MiB 上限，请清理旧批注后再保存",
        ));
    }
    Ok(())
}

impl LocalRegistry {
    /// 读取指定工作区的 Git 行级批注列表；文件不存在时返回空列表。
    pub fn load_git_annotations(&self, key: WorkspaceKey) -> io::Result<Vec<GitLineAnnotation>> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let dir = self.folder(key);
        require_directory(&dir)?;
        match read_json::<GitAnnotationsFile>(&dir.join("git-annotations.json")) {
            Ok(file) if file.schema_version == 1 || file.schema_version == 2 => Ok(file.items),
            Ok(_) => Err(io::Error::other("不支持的批注文件版本")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// 原子保存指定工作区的 Git 行级批注列表（仅限授权工作区，执行条数与字节上限保护）。
    pub fn save_git_annotations(
        &self,
        key: WorkspaceKey,
        items: &[GitLineAnnotation],
    ) -> io::Result<()> {
        if self.pinned.as_ref().is_some_and(|scope| scope.key != key) {
            return Err(io::Error::other("超出授权工作区"));
        }
        let _guard = self.lock_workspace(key)?;
        let dir = self.folder(key);
        require_directory(&dir)?;
        let mut file = GitAnnotationsFile {
            schema_version: 2,
            items: items.to_vec(),
        };
        enforce_annotations_cap(&mut file)?;
        write_json(&dir.join("git-annotations.json"), &file, true)
    }

    /// 在工作区锁中比对当前检出的打开版。其他仓与其他工作树的较新批注原样保留。
    pub fn save_checkout_annotations(
        &self,
        key: WorkspaceKey,
        checkout: &str,
        expected: &[GitLineAnnotation],
        items: &[GitLineAnnotation],
    ) -> io::Result<()> {
        self.check_scope(key)?;
        let _guard = self.lock_workspace(key)?;
        let mut current = self.load_git_annotations(key)?;
        let here = |n: &&GitLineAnnotation| n.checkout_rel == checkout;
        if !current.iter().filter(here).eq(expected.iter().filter(here)) {
            return Err(io::Error::other(
                "此检出的批注已在其他窗口更新，请保留输入并刷新",
            ));
        }
        current.retain(|n| n.checkout_rel != checkout);
        current.extend(items.iter().filter(here).cloned());
        let mut file = GitAnnotationsFile {
            schema_version: 2,
            items: current,
        };
        enforce_annotations_cap(&mut file)?;
        write_json(&self.folder(key).join("git-annotations.json"), &file, true)
    }
}
