//! 窗口壳层与基础设计系统兼容门面（真实实现按职责拆分于 `crate::ui::*`）。

pub use crate::ui::{
    artwork::*, chrome::*, controls::*, file_icons::*, motion::*, overlays::*, prefs::*, tokens::*,
};
