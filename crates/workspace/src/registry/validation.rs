//! 交付门禁复用现有任务、流水线和 Git 读取，无新缓存或联网操作。
use crate::LocalWorkspace;
use gitspace_application::{jobs, remote, validation::Results};
use gitspace_domain::{history::Oid, trees::Binding};
use std::{collections::BTreeSet, io, path::PathBuf};

impl Results for LocalWorkspace {
    /// 建树凭据独立于同名路径和当前前台选择。
    fn job(&self, tree: &Binding, id: &str) -> io::Result<Option<jobs::Record>> {
        self.registry.tree_job(tree, id)
    }
    /// 读取已核对的最后结果，未配置或缺失不补造。
    fn pipeline(&self, tree: &Binding, id: &str) -> io::Result<Option<remote::Record>> {
        self.registry.tree_pipeline(tree, id)
    }
    /// 只从原轮保留点对应的提交中重建测试文件清单，不执行或变更原分支。
    fn test_paths(
        &self,
        tree: &Binding,
        base: &Oid,
        tip: &Oid,
        tests: &[Oid],
    ) -> io::Result<Vec<PathBuf>> {
        let task = tree
            .owner
            .as_ref()
            .ok_or_else(|| io::Error::other("缺少原仓绑定"))?;
        let root = self.checkout_root(&task.primary)?;
        let candidates = gitspace_git::delivery::candidates(&root, base, tip)?;
        let mut paths = BTreeSet::new();
        for test in tests {
            let source = candidates
                .iter()
                .find(|c| c.oid == *test)
                .ok_or_else(|| io::Error::other("历史测试已不可达"))?;
            paths.extend(source.paths.iter().cloned());
        }
        Ok(paths.into_iter().collect())
    }
}
