//! 合并显式依赖与分支基线。迭代处理外部输入，不递归展开可配置的环。

use super::{BTreeMap, BTreeSet, Constraints, Effective};

impl Effective {
    /// 互斥双方、环和它们的依赖者不能生成参数，其他能力继续预览。
    pub(super) fn check_graph(&mut self, rules: &BTreeMap<String, Constraints>) {
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut errors = Vec::new();
        for (key, field) in &self.fields {
            if self.value(key).is_none() {
                continue;
            }
            let needs = edges.entry(key.clone()).or_default();
            if let Some(rule) = field.provider.as_ref().and_then(|id| rules.get(id)) {
                needs.extend(rule.depends_on.iter().cloned());
                for other in &rule.conflicts_with {
                    if self.value(other).is_some() {
                        errors.push((key.clone(), format!("与 {other} 互斥，请关闭其中一项")));
                        errors.push((other.clone(), format!("与 {key} 互斥，请关闭其中一项")));
                    }
                }
            }
            if key.starts_with("base.")
                && let Some(role) = self.value(key)
            {
                let next = format!("base.{role}");
                if self.fields.contains_key(&next) {
                    needs.insert(next);
                }
            }
        }
        for (key, reason) in errors {
            self.block(&key, reason);
        }
        // 先处理可达叶子。未被消除的边仅可能在环上或指向环。
        while !edges.is_empty() {
            let ready: Vec<_> = edges
                .iter()
                .filter(|(_, deps)| deps.iter().all(|dep| !edges.contains_key(dep)))
                .map(|(key, _)| key.clone())
                .collect();
            if ready.is_empty() {
                for (key, deps) in edges {
                    let next = deps.into_iter().collect::<Vec<_>>().join("、");
                    self.block(&key, format!("循环基线或依赖 · {key} → {next}，请断开环"));
                }
                break;
            }
            for key in ready {
                if let Some(deps) = edges.remove(&key)
                    && let Some(missing) = deps.iter().find(|dep| self.value(dep).is_none())
                {
                    self.block(&key, format!("缺少可用依赖 {missing}，请核对条件或禁用项"));
                }
            }
        }
    }
}
