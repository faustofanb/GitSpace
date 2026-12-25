//! GitSpace 领域对象。发现仅产生预览，不持有 I/O、界面或 Git 命令。

pub mod checkpoints;
pub mod cicd;
pub mod delivery;
pub mod discovery;
pub mod documents;
pub mod editor;
pub mod history;
pub mod jobs;
pub mod policy;
pub mod remote;
pub mod review;
pub mod services;
pub mod spec_versions;
pub mod trees;

use discovery::{DiscoveryConfig, Evidence};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

/// 首次确认登记时分配。名称相同或分支改变都不会改变工作区边界。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialOrd, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceKey(pub Uuid);

impl WorkspaceKey {
    /// 生成新的随机工作区键。
    pub fn fresh() -> Self {
        Self(Uuid::new_v4())
    }
}

/// 规范路径加文件系统身份。路径被另一个目录替代后不能沿用原登记。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryIdentity {
    /// 真实绝对目录，不将显示用的有损字符串用作身份。
    pub path: PathBuf,
    /// 目录文件号。平台无法提供时为零。
    pub inode: u64,
    /// 文件系统提供的创建时刻，排除目录 mtime 随分支变化的影响。
    pub created: Option<SystemTime>,
}

/// 仓的物理身份由公共目录给出。业务键始终附带工作区。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepoKey {
    /// 唯一归属。
    pub workspace: WorkspaceKey,
    /// 主仓与全部关联工作树共用。
    pub common: DirectoryIdentity,
}

/// 登记的检出位置。分支、提交和工具链是可变事实，不参与稳定标识。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutIdentity {
    /// 物理仓及其归属。
    pub repo: RepoKey,
    /// 此检出位置自己的 Git 目录。
    pub git_dir: PathBuf,
    /// 客户根目录下的相对位置，根本身用点表示。
    pub relative_path: PathBuf,
}

/// 标记分类。只有核实的独立仓可登记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RepositoryState {
    /// 根仓或独立子仓。
    Independent(Box<Repository>),
    /// 来自独立仓注册表的占用，不读取其业务文件。
    Linked(Occupancy),
    /// 未能关联到已核实注册的 Git 指针。
    Indirect,
    /// 同一 common dir 的其他路径。
    Duplicate(PathBuf),
    /// 普通目录，不是仓。
    Directory,
    /// 权限、身份或 Git 实况无法核对。
    Unavailable(String),
}

/// Git 原生工作树注册，仅作占用证据，不赋予操作权。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Occupancy {
    /// Git 报告的检出路径，可能已离线。
    pub path: PathBuf,
    /// 游离或未知分支时也保留注册。
    pub head: Option<Head>,
    /// Git 报告锁定。
    pub locked: bool,
    /// Git 报告注册可能失效，不能据此清理。
    pub prunable: bool,
}

/// 一个独立仓在预览时的完整只读证据。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Repository {
    /// 真实 common dir。
    pub common: DirectoryIdentity,
    /// 当前检出位置的 Git 目录。
    pub git_dir: PathBuf,
    /// 本地分支或游离对象。
    pub head: Head,
    /// 已有提交时的完整对象名。
    pub oid: Option<String>,
    /// 只显示远端名称，绝不取远端地址。
    pub remotes: Vec<String>,
    /// 其他检出位置，包含外部与待核项。
    pub occupied: Vec<Occupancy>,
    /// 白名单文件事实、配置结果与来源。
    pub evidence: Evidence,
}

/// 当前检出位置。游离 HEAD 不属于任何本地分支。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Head {
    /// 分支名，包括尚无提交的初始分支。
    Branch(String),
    /// 已确认的提交对象标识。
    Detached(String),
}

/// 只读结果中的单个位置。原生路径独立于用于展示的文字。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// 相对工作区的位置。
    pub relative_path: PathBuf,
    /// 本次探测分类。
    pub state: RepositoryState,
}

impl Observation {
    /// 详情、筛选和登记使用同一资格判断。
    pub fn repository(&self) -> Option<&Repository> {
        match &self.state {
            RepositoryState::Independent(repo) => Some(repo),
            _ => None,
        }
    }

    /// 根仓单独标明，仍然需要勾选。
    pub fn is_root(&self) -> bool {
        self.relative_path == Path::new(".")
    }
}

/// 一次扫描的只读快照，包括影响预览的差量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    /// 已规范化的客户根。
    pub root: DirectoryIdentity,
    /// 所见仓库、普通目录和不可核实项。
    pub entries: Vec<Observation>,
    /// 捕获本次配置，发布前重新读取并核对。
    pub config: DiscoveryConfig,
}

impl Preview {
    /// 未知项和间接标记不计入独立仓。
    pub fn independent_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|row| row.repository().is_some())
            .count()
    }
}

/// 清除输出中的 ANSI 转义序列（CSI / OSC / 双字符 ESC）以及不可见控制字符，保留 UTF-8 字符、制表符与换行符。
pub fn strip_ansi_and_control(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                b'[' => {
                    // CSI: ESC [ params intermediate final(@-~)
                    i += 1;
                    while i < bytes.len() {
                        let c = bytes[i];
                        i += 1;
                        if (0x40..=0x7e).contains(&c) {
                            break;
                        }
                    }
                }
                b']' => {
                    // OSC: ESC ] ... (BEL | ESC \)
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                0x40..=0x5f | b'-' => {
                    i += 1;
                }
                _ => {}
            }
            continue;
        }
        if matches!(b, 0x00 | 0x07 | 0x08 | 0x0b | 0x0c) {
            i += 1;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            if !ch.is_control() || matches!(ch, '\t' | '\n') {
                out.push(ch);
            }
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::strip_ansi_and_control;

    #[test]
    fn strip_ansi_and_control_cleans_sequences_and_preserves_utf8() {
        let raw = "\x1b[31m错误\x1b[0m\t路径\n\x1b]0;标题\x07\x08\x00\x1b(B\x1b]8;;https://example.invalid\x1b\\详情";
        assert_eq!(strip_ansi_and_control(raw), "错误\t路径\n(B详情");
    }
}
