//! GitSpace CodeGraph: multi-repo incremental SQLite code knowledge graph.
//!
//! Indexes Java/Spring/MyBatis, Vue/TS/JS/UniApp, SQL/Flyway, Rust, and Python across
//! every sub-repository in an aggregated workspace, exposing one-shot `explore`,
//! `project_overview`, symbol search, and cross-repo impact analysis via MCP and desktop UI.

pub mod parser;
pub mod query;
pub mod store;

pub use parser::{ExtractedEdge, ExtractedSymbol, FileExtraction, Language, extract_file};
pub use query::{
    BlastRadiusSummary, ExploreResult, ExploredFileSlice, ImpactEdge, ProjectOverview,
    RepoOverviewSummary, RouteBridge, SqlTableSummary, SymbolHit, SymbolImpactReport,
    analyze_symbol_impact, build_project_overview, explore_codebase, list_rest_endpoints,
    list_sql_tables, render_impact_mermaid_markdown, render_overview_mermaid_markdown,
    search_symbols, tokenize_query,
};
pub use store::{CodeGraphStore, IndexStats, default_codegraph_db_path};

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use gitspace_workspace::{ResolvedRepoConfig, WorkspaceConfig};

    use super::*;

    fn sample_workspace() -> (TempDir, WorkspaceConfig) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        let backend = root.join("backend");
        let web = root.join("web");
        fs::create_dir_all(backend.join("src/main/java/com/ifc/mes")).unwrap();
        fs::create_dir_all(backend.join("src/main/resources/mapper")).unwrap();
        fs::create_dir_all(backend.join("src/main/resources/db/migration")).unwrap();
        fs::create_dir_all(web.join("src/api/mes")).unwrap();

        fs::write(
            backend.join("src/main/java/com/ifc/mes/WipAuditController.java"),
            r#"package com.ifc.mes;

import com.ifc.mes.WipAuditService;

/** 工序在制盘点审核接口 */
@RequestMapping("/mes/wip")
public class WipAuditController {
    private final WipAuditService wipAuditService;

    @PostMapping("/audit")
    public Result approveWipAudit(Long billId) {
        return wipAuditService.executeWipAudit(billId);
    }
}
"#,
        )
        .unwrap();

        fs::write(
            backend.join("src/main/java/com/ifc/mes/WipAuditService.java"),
            r#"package com.ifc.mes;

public class WipAuditService {
    public Result executeWipAudit(Long billId) {
        return wipAuditMapper.selectBillDetail(billId);
    }
}
"#,
        )
        .unwrap();

        fs::write(
            backend.join("src/main/resources/mapper/WipAuditMapper.xml"),
            r#"<mapper namespace="com.ifc.mes.WipAuditMapper">
  <select id="selectBillDetail">
    SELECT * FROM mes_wip_audit_bill WHERE id = #{billId}
  </select>
</mapper>
"#,
        )
        .unwrap();

        fs::write(
            backend.join("src/main/resources/db/migration/V20261213__wip_audit.sql"),
            "CREATE TABLE IF NOT EXISTS mes_wip_audit_bill (id BIGINT PRIMARY KEY, tenant_id BIGINT NOT NULL);\n",
        )
        .unwrap();

        fs::write(
            web.join("src/api/mes/wipAudit.ts"),
            r#"import { defHttp } from '/@/utils/http';

export function submitWipAudit(billId: number) {
  return defHttp.post({ url: '/mes/wip/audit', data: { billId } });
}
"#,
        )
        .unwrap();

        let cfg = WorkspaceConfig {
            id: "test_ws".to_string(),
            name: "测试聚合工作空间".to_string(),
            root_dir: root.clone(),
            worktree_root: root.join(".worktrees"),
            manifest_path: None,
            domains: vec!["mes".to_string(), "wms".to_string()],
            repositories: vec![
                ResolvedRepoConfig {
                    system_id: "test_ws".to_string(),
                    id: "backend".to_string(),
                    name: "后端服务".to_string(),
                    kind: "java-maven".to_string(),
                    rel_path: "backend".to_string(),
                    abs_path: backend,
                    template_worktree_path: root.join(".worktrees/.templates/backend"),
                    default_branch: Some("local".to_string()),
                    template_branches: vec!["develop".to_string()],
                    release_branches: vec!["prod".to_string()],
                    local_files: Vec::new(),
                    worktree_setup_commands: Vec::new(),
                    typecheck_commands: Vec::new(),
                },
                ResolvedRepoConfig {
                    system_id: "test_ws".to_string(),
                    id: "web".to_string(),
                    name: "管理端".to_string(),
                    kind: "pnpm-web".to_string(),
                    rel_path: "web".to_string(),
                    abs_path: web,
                    template_worktree_path: root.join(".worktrees/.templates/web"),
                    default_branch: Some("local".to_string()),
                    template_branches: vec!["develop".to_string()],
                    release_branches: Vec::new(),
                    local_files: Vec::new(),
                    worktree_setup_commands: Vec::new(),
                    typecheck_commands: Vec::new(),
                },
            ],
        };
        (dir, cfg)
    }

    #[test]
    fn indexes_multi_repo_links_rest_endpoints_sql_and_explores_verbatim() {
        let (tmp, cfg) = sample_workspace();
        let db = tmp.path().join("codegraph.db");
        let mut store = CodeGraphStore::open(&db).unwrap();

        // First run indexes all 5 files
        let st1 = store.index_workspace(&cfg, None, false).unwrap();
        assert_eq!(st1.indexed_files_this_run, 5);
        assert_eq!(st1.total_files, 5);
        assert!(st1.total_endpoints >= 1);
        assert!(st1.total_tables >= 1);

        // Second incremental run skips unchanged files
        let st2 = store.index_workspace(&cfg, None, false).unwrap();
        assert_eq!(st2.indexed_files_this_run, 0);
        assert_eq!(st2.skipped_unchanged_files, 5);

        // Project overview discovers frontend -> backend API bridge
        let overview = build_project_overview(&mut store, &cfg, false).unwrap();
        assert_eq!(overview.repositories.len(), 2);
        assert!(
            overview
                .cross_repo_api_bridges
                .iter()
                .any(|b| b.route_path == "/mes/wip/audit"
                    && b.frontend_repo == "web"
                    && b.backend_repo == "backend"),
            "expected cross-repo REST bridge: {:?}",
            overview.cross_repo_api_bridges
        );

        // Explore query returns verbatim source + cross-repo impact
        let explored = explore_codebase(&mut store, &cfg, "approveWipAudit /mes/wip/audit", None, 8)
            .unwrap();
        assert!(!explored.files.is_empty());
        assert!(
            explored.blast_radius.impacted_repos.contains(&"backend".to_string())
                && explored.blast_radius.impacted_repos.contains(&"web".to_string()),
            "expected both web and backend in blast radius: {:?}",
            explored.blast_radius
        );
        assert!(explored.markdown_context.contains("approveWipAudit"));

        // Impact analysis finds callers & SQL table
        let impact = analyze_symbol_impact(&mut store, &cfg, "executeWipAudit", None).unwrap();
        assert!(!impact.definitions.is_empty());
        assert!(
            impact
                .incoming_callers
                .iter()
                .any(|e| e.symbol.contains("approveWipAudit"))
        );
    }
}
