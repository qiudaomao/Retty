use crate::ui::i18n::Lang;
use gpui::{actions, App, KeyBinding, Menu, MenuItem, OsAction, SystemMenuType};

actions!(
    retty,
    [
        Quit,
        AboutRetty,
        CheckForUpdates,
        Hide,
        HideOthers,
        ShowAll,
        Minimize,
        ZoomWindow,
        ToggleFullscreen,
        OpenSettings,
        OpenActionMenu,
        ShowWaiting,
        ToggleSidebar,
        NewSession,
        NewTab,
        NewFloatingPane,
        ToggleFloatPane,
        SplitRight,
        SplitDown,
        ZoomPane,
        FindInTerminal,
        ClearTerminal,
        ClosePane,
        CloseTab,
        NextPane,
        PrevPane,
        NextTab,
        PrevTab,
        FontIncrease,
        FontDecrease,
        FontReset,
        CopyText,
        PasteText,
    ]
);

/// Register global app-level menu actions and standard macOS shortcuts (`⌘Q`, `⌘H`, `⌥⌘H`, `⌘M`).
pub fn init_app_menu_handlers(cx: &mut App) {
    cx.on_action(|_: &Quit, cx| cx.quit());
    #[cfg(target_os = "macos")]
    {
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-h", Hide, None),
            KeyBinding::new("cmd-alt-h", HideOthers, None),
            KeyBinding::new("cmd-m", Minimize, None),
            KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None),
        ]);
    }
    #[cfg(not(target_os = "macos"))]
    {
        cx.bind_keys([
            KeyBinding::new("alt-f4", Quit, None),
            KeyBinding::new("f11", ToggleFullscreen, None),
        ]);
    }
}

/// Install / refresh the standard native macOS application menu bar in the active language.
pub fn apply_menus(lang: Lang, cx: &mut App) {
    cx.set_menus(vec![
        Menu {
            name: "Retty".into(),
            disabled: false,
            items: vec![
                MenuItem::action(lang.pick("About Retty", "关于 Retty"), AboutRetty),
                MenuItem::action(
                    lang.pick("Check for Updates…", "检查更新…"),
                    CheckForUpdates,
                ),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Settings…", "设置…"), OpenSettings),
                MenuItem::separator(),
                MenuItem::os_submenu(lang.pick("Services", "服务"), SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Hide Retty", "隐藏 Retty"), Hide),
                MenuItem::action(lang.pick("Hide Others", "隐藏其他"), HideOthers),
                MenuItem::action(lang.pick("Show All", "全部显示"), ShowAll),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Quit Retty", "退出 Retty"), Quit),
            ],
        },
        Menu {
            name: lang.pick("File", "文件").into(),
            disabled: false,
            items: vec![
                MenuItem::action(lang.pick("New Session", "新建会话"), NewSession),
                MenuItem::action(lang.pick("New Tab", "新建标签页"), NewTab),
                MenuItem::action(lang.pick("New Floating Pane", "新建悬浮窗格"), NewFloatingPane),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Split Pane Right", "向右分屏"), SplitRight),
                MenuItem::action(lang.pick("Split Pane Down", "向下分屏"), SplitDown),
                MenuItem::action(lang.pick("Float / Tile Pane", "悬浮 / 停靠窗格"), ToggleFloatPane),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Close Pane", "关闭窗格"), ClosePane),
                MenuItem::action(lang.pick("Close Tab", "关闭标签页"), CloseTab),
            ],
        },
        Menu {
            name: lang.pick("Edit", "编辑").into(),
            disabled: false,
            items: vec![
                MenuItem::os_action(lang.pick("Copy", "拷贝"), CopyText, OsAction::Copy),
                MenuItem::os_action(lang.pick("Paste", "粘贴"), PasteText, OsAction::Paste),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Find in Terminal…", "在终端中搜索…"), FindInTerminal),
                MenuItem::action(lang.pick("Clear Terminal", "清除终端"), ClearTerminal),
            ],
        },
        Menu {
            name: lang.pick("View", "视图").into(),
            disabled: false,
            items: vec![
                MenuItem::action(lang.pick("Toggle Sidebar", "切换侧边栏"), ToggleSidebar),
                MenuItem::action(lang.pick("Waiting Agents", "等待中的任务"), ShowWaiting),
                MenuItem::action(lang.pick("Action Menu…", "操作菜单…"), OpenActionMenu),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Zoom / Restore Pane", "最大化 / 还原窗格"), ZoomPane),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Increase Font Size", "增大字体"), FontIncrease),
                MenuItem::action(lang.pick("Decrease Font Size", "减小字体"), FontDecrease),
                MenuItem::action(lang.pick("Reset Font Size", "重置字体大小"), FontReset),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Toggle Full Screen", "进入 / 退出全屏"), ToggleFullscreen),
            ],
        },
        Menu {
            name: lang.pick("Window", "窗口").into(),
            disabled: false,
            items: vec![
                MenuItem::action(lang.pick("Minimize", "最小化"), Minimize),
                MenuItem::action(lang.pick("Zoom", "缩放"), ZoomWindow),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Previous Pane", "上一个窗格"), PrevPane),
                MenuItem::action(lang.pick("Next Pane", "下一个窗格"), NextPane),
                MenuItem::separator(),
                MenuItem::action(lang.pick("Previous Tab", "上一个标签页"), PrevTab),
                MenuItem::action(lang.pick("Next Tab", "下一个标签页"), NextTab),
            ],
        },
    ]);
}
