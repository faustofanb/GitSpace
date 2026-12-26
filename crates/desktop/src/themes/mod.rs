//! 东方诗词山水金石语义主题系统：内置 12 套预设、外部 `themes/*.json` 目录加载与 GPUI 令牌门面。

pub mod builtin;
pub mod catalog;

pub use crate::ui::tokens::*;
#[cfg(test)]
pub use builtin::builtin_themes;
pub use catalog::{export_theme_to_dir, load_theme_catalog_from_dir};
