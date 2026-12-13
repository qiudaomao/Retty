use crate::config::AppAction;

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
        #[cfg(target_os = "macos")]
        {
            if let Ok(out) = std::process::Command::new("defaults")
                .args(["read", "-g", "AppleLanguages"])
                .output()
            {
                let text = String::from_utf8_lossy(&out.stdout);
                if let Some(first) = text.lines().find(|l| l.contains('"')) {
                    if first.to_ascii_lowercase().contains("zh") {
                        return Self::Zh;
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
        Self::En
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
            AppAction::SplitRight => self.pick("Split Pane Right", "向右分屏"),
            AppAction::SplitDown => self.pick("Split Pane Down", "向下分屏"),
            AppAction::ZoomPane => self.pick("Zoom / Restore Pane", "最大化 / 还原窗格"),
            AppAction::ClosePane => self.pick("Close Pane", "关闭窗格"),
            AppAction::CloseTab => self.pick("Close Tab", "关闭标签页"),
            AppAction::NextTab => self.pick("Next Tab", "下一个标签页"),
            AppAction::PrevTab => self.pick("Previous Tab", "上一个标签页"),
            AppAction::NewSession => self.pick("New Session", "新建会话"),
            AppAction::SyncHosts => self.pick("Sync Hosts from Rex", "从 Rex 同步主机"),
            AppAction::ManageHosts => self.pick("Manage Hosts", "管理主机"),
            AppAction::FontIncrease => self.pick("Increase Font Size", "增大字体"),
            AppAction::FontDecrease => self.pick("Decrease Font Size", "减小字体"),
            AppAction::FontReset => self.pick("Reset Font Size", "重置字体大小"),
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
