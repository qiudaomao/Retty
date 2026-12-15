use crate::config::AppAction;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    En,
    Zh,
}

impl Lang {
    pub fn resolve(setting: &str) -> Self {
        match setting {
            "zh" | "zh-CN" | "zh-Hans" => Self::Zh,
            "en" => Self::En,
            _ => Self::detect_system(),
        }
    }

    fn detect_system() -> Self {
        static DETECTED: OnceLock<Lang> = OnceLock::new();
        *DETECTED.get_or_init(|| {
            // On macOS, GUI apps launched from a terminal often inherit `LANG=en_US.UTF-8`
            // even when System Settings prefers Chinese (`AppleLanguages = ("zh-Hans-CN", ...)`).
            // Check macOS `AppleLanguages` first so "Auto (System)" follows macOS System Settings!
            #[cfg(target_os = "macos")]
            {
                if let Ok(out) = std::process::Command::new("defaults")
                    .args(["read", "-g", "AppleLanguages"])
                    .output()
                {
                    let text = String::from_utf8_lossy(&out.stdout);
                    if let Some(first) = text.lines().find(|l| l.contains('"')) {
                        let lower = first.to_ascii_lowercase();
                        if lower.contains("zh") {
                            return Self::Zh;
                        }
                        if lower.contains("en") {
                            return Self::En;
                        }
                    }
                }
            }
            #[cfg(target_os = "windows")]
            {
                #[link(name = "kernel32")]
                extern "system" {
                    fn GetUserDefaultUILanguage() -> u16;
                }
                let lang_id = unsafe { GetUserDefaultUILanguage() };
                // Primary language ID 0x04 = LANG_CHINESE
                if (lang_id & 0x03FF) == 0x04 {
                    return Self::Zh;
                }
            }
            for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
                if let Ok(val) = std::env::var(var) {
                    let lower = val.to_ascii_lowercase();
                    if lower.starts_with("zh") {
                        return Self::Zh;
                    }
                    if lower.starts_with("en") {
                        return Self::En;
                    }
                }
            }
            Self::En
        })
    }

    #[inline]
    pub fn pick(self, en: &'static str, zh: &'static str) -> &'static str {
        match self {
            Self::En => en,
            Self::Zh => zh,
        }
    }

    pub fn action_title(self, action: AppAction) -> &'static str {
        match action {
            AppAction::ActionMenu => self.pick("Open Action Menu", "打开操作菜单"),
            AppAction::ShowWaiting => self.pick("Show Waiting Agents", "显示等待中的任务"),
            AppAction::ToggleSidebar => self.pick("Toggle Sidebar", "切换侧边栏"),
            AppAction::NewTab => self.pick("New Tab", "新建标签页"),
            AppAction::NewFloatingPane => self.pick("New Floating Pane", "新建悬浮窗格"),
            AppAction::ToggleFloatPane => self.pick("Float / Tile Pane", "悬浮 / 停靠窗格"),
            AppAction::SplitRight => self.pick("Split Pane Right", "向右分屏"),
            AppAction::SplitDown => self.pick("Split Pane Down", "向下分屏"),
            AppAction::ZoomPane => self.pick("Zoom / Restore Pane", "最大化 / 还原窗格"),
            AppAction::FindInTerminal => self.pick("Find in Terminal", "在终端中搜索"),
            AppAction::CopyCurrentPath => self.pick("Copy Current Path", "复制当前路径"),
            AppAction::ClearTerminal => self.pick("Clear Terminal", "清除终端"),
            AppAction::ClosePane => self.pick("Close Pane", "关闭窗格"),
            AppAction::CloseTab => self.pick("Close Tab", "关闭标签页"),
            AppAction::NextPane => self.pick("Next Pane", "下一个窗格"),
            AppAction::PrevPane => self.pick("Previous Pane", "上一个窗格"),
            AppAction::FocusPaneUp => self.pick("Focus Pane Up", "聚焦上方窗格"),
            AppAction::FocusPaneDown => self.pick("Focus Pane Down", "聚焦下方窗格"),
            AppAction::FocusPaneLeft => self.pick("Focus Pane Left", "聚焦左侧窗格"),
            AppAction::FocusPaneRight => self.pick("Focus Pane Right", "聚焦右侧窗格"),
            AppAction::NextTab => self.pick("Next Tab", "下一个标签页"),
            AppAction::PrevTab => self.pick("Previous Tab", "上一个标签页"),
            AppAction::SelectTab1 => self.pick("Switch to Tab 1", "切换到标签页 1"),
            AppAction::SelectTab2 => self.pick("Switch to Tab 2", "切换到标签页 2"),
            AppAction::SelectTab3 => self.pick("Switch to Tab 3", "切换到标签页 3"),
            AppAction::SelectTab4 => self.pick("Switch to Tab 4", "切换到标签页 4"),
            AppAction::SelectTab5 => self.pick("Switch to Tab 5", "切换到标签页 5"),
            AppAction::SelectTab6 => self.pick("Switch to Tab 6", "切换到标签页 6"),
            AppAction::SelectTab7 => self.pick("Switch to Tab 7", "切换到标签页 7"),
            AppAction::SelectTab8 => self.pick("Switch to Tab 8", "切换到标签页 8"),
            AppAction::SelectTab9 => self.pick("Switch to Last Tab", "切换到最后一个标签页"),
            AppAction::NewSession => self.pick("New Session", "新建会话"),
            AppAction::RenameSession => self.pick("Rename Session", "重命名会话"),
            AppAction::RenameTab => self.pick("Rename Tab", "重命名标签页"),
            AppAction::RenamePane => self.pick("Rename Pane", "重命名窗格"),
            AppAction::SyncHosts => self.pick("Sync Hosts from Rex", "从 Rex 同步主机"),
            AppAction::ManageHosts => self.pick("Manage Hosts", "管理主机"),
            AppAction::FontIncrease => self.pick("Increase Font Size", "增大字体"),
            AppAction::FontDecrease => self.pick("Decrease Font Size", "减小字体"),
            AppAction::FontReset => self.pick("Reset Font Size", "重置字体大小"),
            AppAction::CheckForUpdates => self.pick("Check for Updates", "检查更新"),
            AppAction::OpenSettings => self.pick("Open Settings", "打开设置"),
        }
    }

    pub fn action_category(self, action: AppAction) -> &'static str {
        match action.category() {
            "Tabs & Panes" => self.pick("Tabs & Panes", "标签页与窗格"),
            "Sessions & Hosts" => self.pick("Sessions & Hosts", "会话与主机"),
            _ => self.pick("View & App", "视图与应用"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_explicit_english_and_chinese_languages_and_rename_actions() {
        assert_eq!(Lang::resolve("en"), Lang::En);
        assert_eq!(Lang::resolve("zh"), Lang::Zh);
        assert_eq!(Lang::resolve("zh-CN"), Lang::Zh);
        assert_eq!(Lang::En.action_title(AppAction::RenameSession), "Rename Session");
        assert_eq!(Lang::Zh.action_title(AppAction::RenameSession), "重命名会话");
        assert_eq!(Lang::Zh.action_title(AppAction::RenameTab), "重命名标签页");
        assert_eq!(Lang::Zh.action_title(AppAction::RenamePane), "重命名窗格");
        // Rename actions intentionally have no default shortcuts
        assert!(AppAction::RenameSession.default_shortcuts().is_empty());
        assert!(AppAction::RenameTab.default_shortcuts().is_empty());
        assert!(AppAction::RenamePane.default_shortcuts().is_empty());
    }
}
