//! 只接受独立 CodeGraph 给出的本树证据。文件变化不可用推断的提交号来弥补。
use gitspace_domain::history::work_path;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 无法证明索引与物理目录一致时不使用任何调用边。
pub fn gap(root: &Path, status: &Value, dirty: usize) -> Option<&'static str> {
    if status["initialized"] != true {
        return Some("缺少本树索引或无法运行独立 CodeGraph");
    }
    if status["projectPath"].as_str().map(Path::new) != Some(root)
        || status["indexPath"].as_str().map(Path::new) != Some(root.join(".codegraph").as_path())
        || status.get("worktreeMismatch") != Some(&Value::Null)
    {
        return Some("项目或索引根不属于当前任务树");
    }
    if dirty > 0 {
        return Some("未提交增量的完整覆盖无法证明");
    }
    let index = &status["index"];
    if index["state"] != "complete"
        || index["pendingRefs"] != 0
        || index["reindexRecommended"] != false
        || !status["lastIndexed"]
            .as_str()
            .is_some_and(|s| s.ends_with('Z') && s.len() >= 20)
    {
        return Some("索引不完整、版本过旧或存在待解析引用");
    }
    if ["added", "modified", "removed"]
        .iter()
        .any(|k| status["pendingChanges"][*k] != 0)
    {
        return Some("文件仍待同步或覆盖未知");
    }
    None
}

/// 命令参数只能为单一标识符，不接受路径、选项或通配查询。
pub fn symbol(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$'))
}

/// 相对文件和行号仍须在受管目录中回读。忽略索引返回的签名、正文与注释。
pub fn location(v: &Value) -> Option<(PathBuf, usize, String)> {
    let name = v["name"].as_str()?;
    let path = PathBuf::from(v["filePath"].as_str()?);
    let line = usize::try_from(v["startLine"].as_u64()?).ok()?;
    (symbol(name) && line > 0 && line <= 1_048_576 && work_path(&path))
        .then(|| (path, line, name.into()))
}

/// 同名定义或模糊命中不得合并为一条确定的调用链。
pub fn single(results: &Value, name: &str) -> bool {
    results.as_array().is_some_and(|rows| {
        rows.len() < 20 && rows.iter().filter(|r| r["node"]["name"] == name).count() == 1
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    /// 模拟独立工具报告的字段，不依赖任何实际索引。
    fn complete() -> Value {
        json!({"initialized":true,"projectPath":"/tree","indexPath":"/tree/.codegraph","lastIndexed":"2026-01-01T00:00:00Z","worktreeMismatch":null,"pendingChanges":{"added":0,"removed":0,"modified":0},"index":{"state":"complete","pendingRefs":0,"reindexRecommended":false}})
    }
    /// 用户工作树增量优先于看似干净的外部状态。
    #[test]
    fn wrong_root_or_uncommitted() {
        let root = Path::new("/tree");
        assert_eq!(gap(root, &complete(), 0), None);
        assert!(gap(root, &complete(), 1).is_some());
        assert!(gap(Path::new("/other"), &complete(), 0).is_some());
        let mut s = complete();
        s["worktreeMismatch"] = json!({});
        assert!(gap(root, &s, 0).is_some());
    }
    /// 同步遗漏、构建中断、版本漂移分别触发降级。
    #[test]
    fn pending_or_unknown() {
        for key in ["state", "pendingRefs", "reindexRecommended"] {
            let mut s = complete();
            s["index"][key] = Value::Null;
            assert!(gap(Path::new("/tree"), &s, 0).is_some());
        }
        let mut s = complete();
        s["pendingChanges"]["added"] = json!(1);
        assert!(gap(Path::new("/tree"), &s, 0).is_some());
    }
    /// 不允许同名符号或索引注入指向仓外的路径。
    #[test]
    fn constrain_hits() {
        assert!(symbol("parse_file"));
        assert!(!symbol("--path"));
        assert!(location(&json!({"name":"parse","filePath":"../a","startLine":1})).is_none());
        assert!(!single(
            &json!([{"node":{"name":"f"}},{"node":{"name":"f"}}]),
            "f"
        ));
        assert!(single(&json!([{"node":{"name":"f"}}]), "f"));
    }
}
