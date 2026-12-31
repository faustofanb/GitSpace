//! 需求旁的批注文档是真源。受管目录只保留写入指纹、私有前像和恢复证据。

use super::*;
use gitspace_domain::{
    documents::{DocKey, Kind},
    review::NoteState,
};
use serde::{Deserialize, Serialize};
use std::io::Write;

/// 条件替换的前后摘要。中断时只能接受二者之一，不把外部改写视作核销。
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    current: Option<Fingerprint>,
    pending: Option<Fingerprint>,
}

/// 需求编号、仓、检出与轮次均参与寻址，拒绝直接传递文件系统路径。
pub(super) fn snapshot_path(
    registry: &LocalRegistry,
    task: &Task,
    id: Uuid,
) -> io::Result<PathBuf> {
    Ok(registry
        .folder(task.key.workspace)
        .join(format!("before-{}-{id}", Fingerprint::of(task)?.0)))
}

/// 快照保存在用户数据目录的私有普通文件，原始内容不复制到批注、日志或审计。
pub(super) fn save_snapshot(
    registry: &LocalRegistry,
    task: &Task,
    id: Uuid,
    bytes: &[u8],
) -> io::Result<()> {
    let dir = registry.folder(task.key.workspace);
    let dest = snapshot_path(registry, task, id)?;
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(&dest).map_err(|e| e.error)?;
    #[cfg(unix)]
    std::fs::File::open(&dir)?.sync_all()?;
    if read_regular(&dest, 1024 * 1024)? != bytes {
        return Err(io::Error::other("前像回读失败"));
    }
    crate::registry::prune_prefixed_files(&dir, "before-", "", 64, Some(32 * 1024 * 1024), &dest);
    Ok(())
}

/// 内嵌的 JSON 是合法 YAML 流式字段。正文保持 Obsidian 可读，用户批注逐行引用，避免产生第二个标题。
fn render(key: &DocKey, notes: &[Note]) -> io::Result<Vec<u8>> {
    let encoded = serde_json::to_string(&(key, notes)).map_err(io::Error::other)?;
    let mut out = format!("---\nschema_version: 1\nreview: {encoded}\n---\n\n# 审阅批注\n");
    for n in notes {
        let state = match n.state {
            NoteState::Open => "待处理",
            NoteState::Answered => "已回应",
            NoteState::Resolved => "已核销",
        };
        let path = n.change.path.to_string_lossy().replace(['\n', '\r'], " ");
        out.push_str(&format!(
            "\n## 第 {} 轮 · {state}\n\n{} · {} · 第 {}–{} 行\n\n",
            n.round,
            path,
            n.change.side.label(),
            n.start,
            n.end
        ));
        for text in &n.messages {
            for row in text.lines() {
                out.push_str("> ");
                out.push_str(row);
                out.push('\n')
            }
            out.push('\n');
        }
    }
    if out.len() > 4 * 1024 * 1024 {
        return Err(io::Error::other("批注文档超过 4 MiB，原文保留"));
    }
    Ok(out.into_bytes())
}

/// 未经当前工作区确认的同名文档不能接管。编辑过的正文需外部核对。
fn decode(key: &DocKey, data: &[u8], marker: &Marker) -> io::Result<Vec<Note>> {
    let digest = Fingerprint::bytes(data);
    let invalid = || io::Error::other("批注文档归属、正文或核销凭据不符，请先核对原文件");
    if ![marker.current.as_ref(), marker.pending.as_ref()].contains(&Some(&digest)) {
        return Err(invalid());
    }
    let json = std::str::from_utf8(data)
        .map_err(io::Error::other)?
        .lines()
        .nth(2)
        .and_then(|line| line.strip_prefix("review: "))
        .ok_or_else(invalid)?;
    let (owner, notes): (DocKey, Vec<Note>) = serde_json::from_str(json).map_err(|_| invalid())?;
    if owner != *key || render(key, &notes)? != data {
        return Err(invalid());
    }
    Ok(notes)
}

impl LocalVault {
    /// 共用主文档位置核验，额外文件名只能来自已校验布局。
    fn note_paths(&self, page: &Page) -> io::Result<(PathBuf, PathBuf)> {
        let key = &page.document.key;
        if key.workspace != self.workspace() || page.document.kind != Kind::Requirement {
            return Err(io::Error::other("批注不在本区需求范围内"));
        }
        let doc = self
            .location(&page.path, false)?
            .with_file_name(&self.layout().review);
        let marker = self
            .data()
            .join(format!("notes-{}.json", Fingerprint::of(key)?.0));
        Ok((doc, marker))
    }

    /// 缺失曾写入的文档须暂停，不能解释为没有未核销项。
    pub(super) fn review_notes(&self, page: &Page) -> io::Result<Vec<Note>> {
        let (path, proof) = self.note_paths(page)?;
        let marker: Marker = match read_json(&proof) {
            Ok(v) => v,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Marker {
                current: None,
                pending: None,
            },
            Err(e) => return Err(e),
        };
        match read_regular(&path, 4 * 1024 * 1024) {
            Ok(data) => decode(&page.document.key, &data, &marker),
            Err(e) if e.kind() == io::ErrorKind::NotFound && marker.current.is_none() => Ok(vec![]),
            Err(e) => Err(e),
        }
    }

    /// 统计当前需求当前轮次尚未核销的审阅批注数（只读容错，读取失败按 0 处理以免拖垮摘要）。
    pub fn count_open_notes(&self, page: &Page) -> usize {
        let round = page.document.round.unwrap_or(1);
        self.review_notes(page)
            .map(|notes| {
                notes
                    .iter()
                    .filter(|n| n.round == round && n.state != NoteState::Resolved)
                    .count()
            })
            .unwrap_or(0)
    }

    /// 先写入计划摘要，再比较原文并交换。最终回读后撤销旧摘要，拒绝以后重放旧文件。
    pub(super) fn save_review(&self, page: &Page, old: &[Note], new: &[Note]) -> io::Result<()> {
        let (file, proof) = self.note_paths(page)?;
        let key = &page.document.key;
        let contents = render(key, new)?;
        let before = if old.is_empty() {
            None
        } else {
            Some(Fingerprint::bytes(&render(key, old)?))
        };
        let after = Fingerprint::bytes(&contents);
        let check = || -> io::Result<()> {
            if self.review_notes(page)? != old || self.note_paths(page)?.0 != file {
                return Err(io::Error::other("批注文件已变化，请重新打开"));
            }
            Ok(())
        };
        check()?;
        let dir = file
            .parent()
            .ok_or_else(|| io::Error::other("批注目录缺失"))?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&contents)?;
        tmp.as_file().sync_all()?;
        write_json(
            &proof,
            &Marker {
                current: before,
                pending: Some(after.clone()),
            },
            true,
        )?;
        check()?;
        if old.is_empty() {
            tmp.persist_noclobber(&file)
        } else {
            tmp.persist(&file)
        }
        .map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        if self.review_notes(page)? != new {
            return Err(io::Error::other("批注文档回读不符，请核对"));
        }
        write_json(
            &proof,
            &Marker {
                current: Some(after),
                pending: None,
            },
            true,
        )
    }

    /// 当 `review-notes.md` 被外部误改导致核销凭据不符时，先安全备份原文再重建空的有效台账。
    pub(super) fn recover_external_review_notes(&self, page: &Page) -> io::Result<PathBuf> {
        let (file, proof) = self.note_paths(page)?;
        let dir = file
            .parent()
            .ok_or_else(|| io::Error::other("批注目录缺失"))?;
        let raw = read_regular(&file, 4 * 1024 * 1024)?;
        let stamp = jiff::Zoned::now().strftime("%Y%m%d-%H%M%S").to_string();
        let backup = dir.join(format!("review-notes.external-backup-{stamp}.md"));
        let mut btmp = tempfile::NamedTempFile::new_in(dir)?;
        btmp.write_all(&raw)?;
        btmp.as_file().sync_all()?;
        btmp.persist_noclobber(&backup).map_err(|e| e.error)?;
        let empty = render(&page.document.key, &[])?;
        let after = Fingerprint::bytes(&empty);
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.write_all(&empty)?;
        tmp.as_file().sync_all()?;
        write_json(
            &proof,
            &Marker {
                current: None,
                pending: Some(after.clone()),
            },
            true,
        )?;
        tmp.persist(&file).map_err(|e| e.error)?;
        #[cfg(unix)]
        fs::File::open(dir)?.sync_all()?;
        write_json(
            &proof,
            &Marker {
                current: Some(after),
                pending: None,
            },
            true,
        )?;
        Ok(backup)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 中断前后只接纳所属工作区的完整原文，外部伪造状态、同名需求和旧版重放均失败。
    #[test]
    fn note_ownership_and_recovery_reject_external_edits() -> io::Result<()> {
        let key = DocKey {
            workspace: gitspace_domain::WorkspaceKey(Uuid::new_v4()),
            id: "review-sample".into(),
        };
        let original = render(&key, &[])?;
        let mut marker = Marker {
            current: None,
            pending: Some(Fingerprint::bytes(&original)),
        };
        assert!(decode(&key, &original, &marker)?.is_empty());
        let other = DocKey {
            workspace: gitspace_domain::WorkspaceKey(Uuid::new_v4()),
            ..key.clone()
        };
        assert!(decode(&other, &original, &marker).is_err());
        let mut edited = original.clone();
        edited.extend_from_slice(b"\n");
        assert!(decode(&key, &edited, &marker).is_err());
        marker.current = Some(Fingerprint::bytes(&edited));
        marker.pending = None;
        assert!(decode(&key, &edited, &marker).is_err());
        assert!(decode(&key, &original, &marker).is_err());
        Ok(())
    }
}
