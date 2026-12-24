use super::*;

#[cfg(target_os = "macos")]
const FONT_CHOICES: &[&str] = &["Menlo", "SF Mono", "JetBrains Mono", "Fira Code", "Hack"];
#[cfg(target_os = "windows")]
const FONT_CHOICES: &[&str] = &["Cascadia Mono", "Consolas", "JetBrains Mono", "Fira Code", "Hack"];
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const FONT_CHOICES: &[&str] = &[
    "Noto Sans Mono",
    "Fira Code",
    "Hack",
    "JetBrains Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Adwaita Mono",
];

impl WorkspaceView {
    // ---- Settings Modal (Appearance/Themes + Host Management) ----

    pub(super) fn render_settings_modal(&self, tab: SettingsTab, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let first_online_rex_host = self
            .snapshots
            .iter()
            .find(|h| h.status == ConnStatus::Online && h.config.backend == HostBackend::Rex)
            .map(|h| h.config.id.clone());
        let show_add_local_herdr = local_herdr_available()
            && !self.snapshots.iter().any(|h| {
                h.config.backend == HostBackend::HerdrCore && h.config.url.starts_with("local://")
            });

        let content: AnyElement = match tab {
            SettingsTab::General => {
                let current_lang = self.config.language.clone();
                let copy_on_select = self.config.copy_on_select;
                let lang_open = self.language_dropdown_open;
                let lang_options = [
                    ("auto", lang.pick("Auto (System)", "跟随系统")),
                    ("en", "English"),
                    ("zh", "简体中文"),
                ];
                let active_lang_label = lang_options
                    .iter()
                    .find(|(code, _)| *code == current_lang.as_str())
                    .map(|(_, lbl)| *lbl)
                    .unwrap_or_else(|| lang.pick("Auto (System)", "跟随系统"));

                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .child(
                        div()
                            .id("settings-general-scroll")
                            .size_full()
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(20.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            // Language dropdown row
                            .child(
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Language", "语言")),
                                    )
                                    .child(
                                        div()
                                            .id("lang-dropdown-trigger")
                                            .min_w(px(148.0))
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(if lang_open { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.language_dropdown_open = !this.language_dropdown_open;
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(t.text))
                                                    .child(active_lang_label),
                                            )
                                            .child(icon_arrow_down(t.text_dim, 12.0)),
                                    ),
                            )
                            // Copy on select toggle
                            .child(
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick("Copy on select", "选中时自动复制")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically copy selected terminal text to clipboard",
                                                        "鼠标拖动选中终端文本后自动复制到剪贴板",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("toggle-copy-on-select")
                                            .flex_shrink_0()
                                            .w(px(40.0))
                                            .h(px(22.0))
                                            .p(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(if copy_on_select { t.accent } else { t.sidebar_active }))
                                            .border_1()
                                            .border_color(rgb(if copy_on_select { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .when(copy_on_select, |el| el.justify_end())
                                            .when(!copy_on_select, |el| el.justify_start())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.toggle_copy_on_select(cx);
                                            }))
                                            .child(
                                                div()
                                                    .w(px(16.0))
                                                    .h(px(16.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0xFFFFFF))
                                                    .shadow_xs(),
                                            ),
                                    ),
                            )
                            // Auto-switch to Agent Chat card
                            .child({
                                let auto_chat = self.config.auto_switch_agent_chat;
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Auto-switch to Chat Mode",
                                                        "自动切换为 Agent 对话模式",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically open Chat UI when Claude Code, Codex, Antigravity, OpenCode, Hermes, OMP, or Pi starts in a pane",
                                                        "检测到窗格内新启动 Claude Code、Codex、Antigravity、OpenCode、Hermes、OMP 或 Pi 时自动切换为对话视图",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("toggle-auto-switch-agent-chat")
                                            .flex_shrink_0()
                                            .w(px(40.0))
                                            .h(px(22.0))
                                            .p(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(if auto_chat { t.accent } else { t.sidebar_active }))
                                            .border_1()
                                            .border_color(rgb(if auto_chat { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .when(auto_chat, |el| el.justify_end())
                                            .when(!auto_chat, |el| el.justify_start())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.config.auto_switch_agent_chat = !this.config.auto_switch_agent_chat;
                                                let _ = this.config.save();
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .w(px(16.0))
                                                    .h(px(16.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0xFFFFFF))
                                                    .shadow_xs(),
                                            ),
                                    )
                            })
                            // Always follow latest reply in Agent Chat
                            .child({
                                let follow_latest = self.config.chat_follow_latest;
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Always follow latest reply",
                                                        "对话始终保持显示最新",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically scroll Chat Mode to the bottom whenever new replies stream in",
                                                        "有新回复或流式输出时自动滚动到底部",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .id("toggle-chat-follow-latest")
                                            .flex_shrink_0()
                                            .w(px(40.0))
                                            .h(px(22.0))
                                            .p(px(2.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(if follow_latest { t.accent } else { t.sidebar_active }))
                                            .border_1()
                                            .border_color(rgb(if follow_latest { t.accent } else { t.border }))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .when(follow_latest, |el| el.justify_end())
                                            .when(!follow_latest, |el| el.justify_start())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.config.chat_follow_latest = !this.config.chat_follow_latest;
                                                let _ = this.config.save();
                                                cx.notify();
                                            }))
                                            .child(
                                                div()
                                                    .w(px(16.0))
                                                    .h(px(16.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(0xFFFFFF))
                                                    .shadow_xs(),
                                            ),
                                    )
                            })
                            // Sidebar Host CPU/MEM Utilization Indicator
                            .child({
                                use retty_core::config::HostMetricsStyle;
                                let cur_style = HostMetricsStyle::from_str_lossy(
                                    &self.config.host_metrics_style,
                                );
                                let options: [(HostMetricsStyle, &str, &str); 3] = [
                                    (HostMetricsStyle::Off, "Off", "无"),
                                    (HostMetricsStyle::Ring, "Rings", "独立圆环"),
                                    (HostMetricsStyle::Bars, "Bars", "垂直进度条"),
                                ];
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Sidebar host CPU & memory meter",
                                                        "侧边栏主机 CPU / 内存监控",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Show live CPU & memory load on the right of each online host (Off disables polling)",
                                                        "在侧边栏在线主机右侧显示实时 CPU 与内存利用率（选「无」完全停止采样）",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .p(px(2.5))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .children(options.into_iter().map(|(st, en, zh)| {
                                                let active = cur_style == st;
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "host-metrics-opt-{}",
                                                        st.as_str()
                                                    )))
                                                    .px(px(9.0))
                                                    .py(px(4.0))
                                                    .rounded(px(6.0))
                                                    .cursor_pointer()
                                                    .text_size(px(11.5))
                                                    .font_weight(if active {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::NORMAL
                                                    })
                                                    .text_color(rgb(if active {
                                                        t.accent
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .when(active, |el| {
                                                        el.bg(rgb(t.pane_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border_subtle))
                                                    })
                                                    .when(!active, |el| {
                                                        el.hover(move |s| s.text_color(rgb(t.text)))
                                                    })
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.config.host_metrics_style =
                                                            st.as_str().to_string();
                                                        let _ = this.config.save();
                                                        this.backend.set_host_metrics_enabled(
                                                            st != HostMetricsStyle::Off,
                                                        );
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick(en, zh))
                                            })),
                                    )
                            })
                            // Desktop Notifications card
                            .child({
                                let notify_blocked = self.config.notify_on_blocked;
                                let notify_done = self.config.notify_on_done;
                                div()
                                    .w_full()
                                    .p(px(12.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick(
                                                                "Notify when agent needs input",
                                                                "Agent 等待确认时发送系统通知",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Send a desktop notification when unfocused and an agent asks a question",
                                                                "窗口处于后台时，Agent 提问或需要审批时弹出桌面通知",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-notify-blocked")
                                                    .flex_shrink_0()
                                                    .w(px(40.0))
                                                    .h(px(22.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if notify_blocked { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if notify_blocked { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(notify_blocked, |el| el.justify_end())
                                                    .when(!notify_blocked, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.notify_on_blocked = !this.config.notify_on_blocked;
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child(div().w_full().h(px(1.0)).bg(rgb(t.border_subtle)))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick(
                                                                "Notify when task completes",
                                                                "任务完成时发送系统通知",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Send a desktop notification when unfocused and an agent finishes",
                                                                "窗口处于后台时，Agent 完成任务时弹出桌面通知",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-notify-done")
                                                    .flex_shrink_0()
                                                    .w(px(40.0))
                                                    .h(px(22.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if notify_done { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if notify_done { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(notify_done, |el| el.justify_end())
                                                    .when(!notify_done, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.notify_on_done = !this.config.notify_on_done;
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(16.0))
                                                            .h(px(16.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                            })
                            // Software Update (GitHub OTA) card
                            .child({
                                let auto_update = self.config.auto_check_updates;
                                let ignore_tls = self.config.update_ignore_tls_errors;
                                let update_repo = self.config.update_repo.clone();
                                let upd_status = self.update_status.clone();
                                let busy = matches!(
                                    upd_status,
                                    UpdateStatus::Checking
                                        | UpdateStatus::Installing(_)
                                        | UpdateStatus::DownloadingOnly(_)
                                );
                                let (status_text, status_color) = match &upd_status {
                                    UpdateStatus::Idle => (
                                        format!(
                                            "{} v{CURRENT_VERSION} · {update_repo}",
                                            lang.pick("Current version", "当前版本")
                                        ),
                                        t.text_dim,
                                    ),
                                    UpdateStatus::Checking => (
                                        lang.pick(
                                            "Checking GitHub Releases…",
                                            "正在从 GitHub Releases 检查更新…",
                                        )
                                        .to_string(),
                                        t.text_dim,
                                    ),
                                    UpdateStatus::UpToDate { latest } => (
                                        format!(
                                            "{} (v{latest})",
                                            lang.pick("You're up to date", "已是最新版本")
                                        ),
                                        t.online,
                                    ),
                                    UpdateStatus::Available(u) => {
                                        let mb = (u.asset_size as f64) / (1024.0 * 1024.0);
                                        let sz = if u.asset_size > 0 {
                                            format!(" · {mb:.1} MB")
                                        } else {
                                            String::new()
                                        };
                                        (
                                            format!(
                                                "{} v{} ({}{sz})",
                                                lang.pick("Update available:", "发现新版本："),
                                                u.version,
                                                u.asset_name
                                            ),
                                            t.accent,
                                        )
                                    }
                                    UpdateStatus::Installing(stage) => {
                                        let s = match stage {
                                            UpdateInstallStage::Downloading => lang.pick(
                                                "Downloading update from GitHub…",
                                                "正在从 GitHub 下载更新包…",
                                            ),
                                            UpdateInstallStage::Verifying => lang.pick(
                                                "Verifying SHA-256 checksum…",
                                                "正在校验 SHA-256 完整性…",
                                            ),
                                            UpdateInstallStage::Extracting => lang.pick(
                                                "Extracting update archive…",
                                                "正在解压更新包…",
                                            ),
                                            UpdateInstallStage::Installing => lang.pick(
                                                "Installing update and restarting…",
                                                "正在安装更新并重启 Retty…",
                                            ),
                                        };
                                        (s.to_string(), t.accent)
                                    }
                                    UpdateStatus::DownloadingOnly(stage) => {
                                        let s = match stage {
                                            UpdateInstallStage::Verifying => lang.pick(
                                                "Verifying SHA-256 checksum…",
                                                "正在校验 SHA-256 完整性…",
                                            ),
                                            _ => lang.pick(
                                                "Downloading installer to Downloads…",
                                                "正在下载安装包至「下载」目录…",
                                            ),
                                        };
                                        (s.to_string(), t.accent)
                                    }
                                    UpdateStatus::Downloaded(dl) => {
                                        let fname = dl
                                            .saved_path
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .map(String::from)
                                            .unwrap_or_else(|| dl.saved_path.display().to_string());
                                        if dl.auto_opened {
                                            (
                                                if matches!(lang, Lang::Zh) {
                                                    format!(
                                                        "已下载至「下载」/{fname}（已尝试自动打开，请点击继续安装）"
                                                    )
                                                } else {
                                                    format!(
                                                        "Downloaded {fname} — opened for manual install"
                                                    )
                                                },
                                                t.online,
                                            )
                                        } else {
                                            (
                                                if matches!(lang, Lang::Zh) {
                                                    format!(
                                                        "已下载至「下载」/{fname}（自动打开失败，请点击下方按钮手动打开）"
                                                    )
                                                } else {
                                                    format!(
                                                        "Downloaded {fname} (auto-open failed; open manually below)"
                                                    )
                                                },
                                                t.blocked,
                                            )
                                        }
                                    }
                                    UpdateStatus::Error(err) => (err.clone(), t.error),
                                };
                                let available_update = match &upd_status {
                                    UpdateStatus::Available(u) => Some(u.clone()),
                                    _ => None,
                                };
                                let downloaded_update = match &upd_status {
                                    UpdateStatus::Downloaded(dl) => Some(dl.clone()),
                                    _ => None,
                                };
                                let error_fallback_update = match &upd_status {
                                    UpdateStatus::Error(_) => self.last_available_update.clone(),
                                    _ => None,
                                };
                                let notes_source = available_update
                                    .as_ref()
                                    .or_else(|| downloaded_update.as_ref().map(|d| &d.update))
                                    .or(error_fallback_update.as_ref());
                                let release_notes = notes_source
                                    .map(|u| {
                                        crate::updater::select_localized_release_notes(
                                            &u.notes,
                                            matches!(lang, Lang::Zh),
                                        )
                                    })
                                    .filter(|n| !n.is_empty());

                                div()
                                    .w_full()
                                    .rounded(px(12.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(12.0))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(12.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(t.text))
                                                            .child(lang.pick("Software Update", "软件更新 (OTA)")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(status_color))
                                                            .child(status_text),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .id("btn-recent-updates")
                                                            .px(px(10.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .on_click(cx.listener(|this, _, _, cx| {
                                                                this.open_recent_updates(cx);
                                                            }))
                                                            .child(lang.pick("Recent Updates", "更新日志")),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("btn-check-updates")
                                                            .px(px(10.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(if busy { t.text_faint } else { t.text }))
                                                            .when(!busy, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                                        this.check_for_updates(false, cx);
                                                                    }))
                                                            })
                                                            .child(if matches!(upd_status, UpdateStatus::Checking) {
                                                                lang.pick("Checking…", "检查中…")
                                                            } else {
                                                                lang.pick("Check Now", "检查更新")
                                                            }),
                                                    ),
                                            ),
                                    )
                                    .when_some(available_update, |el, upd| {
                                        let (manual_name, _, manual_url, _) = upd.preferred_manual_asset();
                                        let manual_tip = if matches!(lang, Lang::Zh) {
                                            format!(
                                                "下载 {manual_name} 至「下载」目录并自动打开，由您手动点击安装（适合公司安全拦截 OTA 时使用）"
                                            )
                                        } else {
                                            format!(
                                                "Download {manual_name} to Downloads and open it for manual install"
                                            )
                                        };
                                        let browser_url = if !manual_url.is_empty() {
                                            manual_url.to_string()
                                        } else {
                                            upd.html_url.clone()
                                        };
                                        let upd_install = upd.clone();
                                        let upd_dl = upd.clone();
                                        el.child(
                                            div()
                                                .px(px(14.0))
                                                .pb(px(10.0))
                                                .flex()
                                                .items_center()
                                                .flex_wrap()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .id("btn-install-update")
                                                        .px(px(11.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.accent))
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.install_available_update(
                                                                upd_install.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Download & Install", "下载并安装")),
                                                )
                                                .child(
                                                    div()
                                                        .id("btn-download-only")
                                                        .px(px(10.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.sidebar_bg))
                                                        .border_1()
                                                        .border_color(rgb(t.border))
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(t.text))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .tooltip(hover_tooltip(manual_tip, None, t))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.download_available_update_only(
                                                                upd_dl.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Download Only", "仅下载安装包")),
                                                )
                                                .when(!browser_url.is_empty(), |row| {
                                                    row.child(
                                                        div()
                                                            .id("btn-browser-download")
                                                            .px(px(9.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .cursor_pointer()
                                                            .hover(move |s| {
                                                                s.bg(rgb(t.sidebar_hover))
                                                                    .text_color(rgb(t.text))
                                                            })
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    cx.open_url(&browser_url);
                                                                },
                                                            ))
                                                            .child(lang.pick("Browser ↗", "浏览器下载 ↗")),
                                                    )
                                                }),
                                        )
                                    })
                                    .when_some(downloaded_update, |el, dl| {
                                        let open_path = dl.saved_path.clone();
                                        let reveal_path = dl.saved_path.clone();
                                        let (_, _, manual_url, _) = dl.update.preferred_manual_asset();
                                        let browser_url = if !manual_url.is_empty() {
                                            manual_url.to_string()
                                        } else {
                                            dl.update.html_url.clone()
                                        };
                                        el.child(
                                            div()
                                                .px(px(14.0))
                                                .pb(px(10.0))
                                                .flex()
                                                .items_center()
                                                .flex_wrap()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .id("btn-open-downloaded")
                                                        .px(px(11.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.accent))
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.open_downloaded_update_file(
                                                                open_path.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Open Installer", "打开安装包")),
                                                )
                                                .child(
                                                    div()
                                                        .id("btn-reveal-downloaded")
                                                        .px(px(10.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.sidebar_bg))
                                                        .border_1()
                                                        .border_color(rgb(t.border))
                                                        .text_size(px(11.5))
                                                        .text_color(rgb(t.text))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.reveal_downloaded_update_file(
                                                                reveal_path.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Show in Folder", "打开所在目录")),
                                                )
                                                .when(!browser_url.is_empty(), |row| {
                                                    row.child(
                                                        div()
                                                            .id("btn-browser-download-done")
                                                            .px(px(9.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .cursor_pointer()
                                                            .hover(move |s| {
                                                                s.bg(rgb(t.sidebar_hover))
                                                                    .text_color(rgb(t.text))
                                                            })
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    cx.open_url(&browser_url);
                                                                },
                                                            ))
                                                            .child(lang.pick("Browser ↗", "浏览器下载 ↗")),
                                                    )
                                                }),
                                        )
                                    })
                                    .when_some(error_fallback_update, |el, upd| {
                                        let (_, _, manual_url, _) = upd.preferred_manual_asset();
                                        let browser_url = if !manual_url.is_empty() {
                                            manual_url.to_string()
                                        } else {
                                            upd.html_url.clone()
                                        };
                                        let upd_dl = upd.clone();
                                        let upd_retry = upd.clone();
                                        el.child(
                                            div()
                                                .px(px(14.0))
                                                .pb(px(10.0))
                                                .flex()
                                                .items_center()
                                                .flex_wrap()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .id("btn-download-only-fallback")
                                                        .px(px(11.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.accent))
                                                        .text_size(px(11.5))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(rgb(0xFFFFFF))
                                                        .cursor_pointer()
                                                        .hover(|s| s.opacity(0.9))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.download_available_update_only(
                                                                upd_dl.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Download Only", "仅下载安装包")),
                                                )
                                                .when(!browser_url.is_empty(), |row| {
                                                    row.child(
                                                        div()
                                                            .id("btn-browser-download-fallback")
                                                            .px(px(10.0))
                                                            .py(px(5.0))
                                                            .rounded(px(7.0))
                                                            .bg(rgb(t.sidebar_bg))
                                                            .border_1()
                                                            .border_color(rgb(t.border))
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .on_click(cx.listener(
                                                                move |_, _, _, cx| {
                                                                    cx.open_url(&browser_url);
                                                                },
                                                            ))
                                                            .child(lang.pick("Browser ↗", "浏览器下载 ↗")),
                                                    )
                                                })
                                                .child(
                                                    div()
                                                        .id("btn-retry-ota")
                                                        .px(px(10.0))
                                                        .py(px(5.0))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(t.sidebar_bg))
                                                        .border_1()
                                                        .border_color(rgb(t.border))
                                                        .text_size(px(11.5))
                                                        .text_color(rgb(t.text_dim))
                                                        .cursor_pointer()
                                                        .hover(move |s| {
                                                            s.bg(rgb(t.sidebar_hover))
                                                                .text_color(rgb(t.text))
                                                        })
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            this.install_available_update(
                                                                upd_retry.clone(),
                                                                cx,
                                                            );
                                                        }))
                                                        .child(lang.pick("Retry OTA", "重试自动安装")),
                                                ),
                                        )
                                    })
                                    .when_some(release_notes, |el, notes| {
                                        let mono_font = SharedString::from(self.config.font_family.clone());
                                        el.child(
                                            div()
                                                .id("settings-update-notes")
                                                .px(px(14.0))
                                                .py(px(8.0))
                                                .max_h(px(190.0))
                                                .overflow_y_scroll()
                                                .border_t_1()
                                                .border_color(rgb(t.border_subtle))
                                                .child(agent_chat::render_compact_markdown(
                                                    &notes,
                                                    t,
                                                    mono_font,
                                                )),
                                        )
                                    })
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Automatically check for updates on startup",
                                                        "启动时自动检查 GitHub 新版本",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-auto-update")
                                                    .flex_shrink_0()
                                                    .w(px(36.0))
                                                    .h(px(20.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if auto_update { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if auto_update { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(auto_update, |el| el.justify_end())
                                                    .when(!auto_update, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_auto_check_updates(cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .h(px(14.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick(
                                                                "Ignore TLS certificate checks",
                                                                "检查/下载更新时忽略证书校验",
                                                            )),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(lang.pick(
                                                                "Bypass SSL/revocation errors behind corporate MITM proxies",
                                                                "适用于公司代理 / MITM SSL 解密证书环境（跳过证书与吊销检查）",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .id("toggle-update-ignore-tls")
                                                    .flex_shrink_0()
                                                    .w(px(36.0))
                                                    .h(px(20.0))
                                                    .p(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgb(if ignore_tls { t.accent } else { t.sidebar_active }))
                                                    .border_1()
                                                    .border_color(rgb(if ignore_tls { t.accent } else { t.border }))
                                                    .cursor_pointer()
                                                    .flex()
                                                    .items_center()
                                                    .when(ignore_tls, |el| el.justify_end())
                                                    .when(!ignore_tls, |el| el.justify_start())
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.toggle_update_ignore_tls_errors(cx);
                                                    }))
                                                    .child(
                                                        div()
                                                            .w(px(14.0))
                                                            .h(px(14.0))
                                                            .rounded(px(999.0))
                                                            .bg(rgb(0xFFFFFF))
                                                            .shadow_xs(),
                                                    ),
                                            ),
                                    )
                                    .child({
                                        let has_proxy = self
                                            .config
                                            .update_proxy
                                            .as_deref()
                                            .is_some_and(|s| !s.trim().is_empty());
                                        div()
                                            .px(px(14.0))
                                            .py(px(10.0))
                                            .border_t_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(lang.pick("HTTP Proxy", "HTTP 代理")),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_faint))
                                                            .child(lang.pick(
                                                                "Proxy for checking & downloading updates (empty = system default)",
                                                                "检查与下载更新时使用的代理（留空则使用系统默认）",
                                                            )),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .w(px(228.0))
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w(px(0.0))
                                                            .child(self.update_proxy_input.clone()),
                                                    )
                                                    .when(has_proxy, |el| {
                                                        el.child(
                                                            div()
                                                                .id("clear-update-proxy")
                                                                .flex_shrink_0()
                                                                .w(px(22.0))
                                                                .h(px(22.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Clear proxy", "清空代理"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.clear_update_proxy(cx);
                                                                }))
                                                                .child(icon_close(t.text_dim, 10.5)),
                                                        )
                                                    }),
                                            )
                                    })
                            }),
                    )
                    // Floating language dropdown menu
                    .when(lang_open, |el| {
                        el.child(
                            div()
                                .id("lang-dropdown-backdrop")
                                .absolute()
                                .inset_0()
                                .occlude()
                                .on_scroll(|_, _, cx| cx.stop_propagation())
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.language_dropdown_open = false;
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    div()
                                        .id("lang-dropdown-menu")
                                        .absolute()
                                        .top(px(66.0))
                                        .right(px(32.0))
                                        .w(px(164.0))
                                        .p(px(4.0))
                                        .rounded(px(10.0))
                                        .bg(rgb(t.sidebar_bg))
                                        .border_1()
                                        .border_color(rgb(t.border))
                                        .shadow_lg()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .children(lang_options.into_iter().map(|(code, label)| {
                                            let active = current_lang == code;
                                            div()
                                                .id(SharedString::from(format!("lang-opt-{code}")))
                                                .px(px(10.0))
                                                .py(px(6.5))
                                                .rounded(px(7.0))
                                                .cursor_pointer()
                                                .when(active, |e| e.bg(rgb(t.sidebar_active)))
                                                .when(!active, |e| e.hover(move |s| s.bg(rgb(t.sidebar_hover))))
                                                .flex()
                                                .items_center()
                                                .justify_between()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.language_dropdown_open = false;
                                                    this.select_language(code, cx);
                                                }))
                                                .child(
                                                    div()
                                                        .text_size(px(12.0))
                                                        .font_weight(if active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                                        .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                        .child(label),
                                                )
                                                .when(active, |e| {
                                                    e.child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.accent))
                                                            .child("✓"),
                                                    )
                                                })
                                        })),
                                ),
                        )
                    })
                    .into_any_element()
            }
            SettingsTab::Appearance => {
                let current_appearance = self.config.appearance.clone();
                let current_light_id = self.config.light_theme.clone();
                let current_dark_id = self.config.dark_theme.clone();
                let window_opacity = crate::config::clamp_window_opacity(self.config.window_opacity);
                let window_opacity_pct = (window_opacity * 100.0).round() as i32;
                let opacity_fill = ((window_opacity - crate::config::WINDOW_OPACITY_MIN)
                    / (crate::config::WINDOW_OPACITY_MAX - crate::config::WINDOW_OPACITY_MIN))
                    .clamp(0.0, 1.0);
                let window_blur = crate::config::clamp_window_blur(self.config.window_blur);
                let blur_fill = (window_blur as f32 / crate::config::WINDOW_BLUR_MAX as f32)
                    .clamp(0.0, 1.0);
                let supports_custom_blur = crate::supports_custom_blur_radius();
                let opacity_is_solid = window_opacity >= 0.995;
                let font_size = self.config.font_size;
                let current_font = self.config.font_family.clone();
                let pane_icon_cutout = self.config.pane_icon_cutout;
                let vertical_tabs = self.config.vertical_tabs;
                let working_effect = self.config.working_icon_effect;
                let current_app_icon = self.config.app_icon;
                let can_change_app_icon = crate::app_icon::is_supported_on_current_platform();

                let render_theme_card =
                    |th: Theme, active: bool, is_dark_slot: bool, t: Theme, cx: &mut Context<Self>| {
                        div()
                            .id(SharedString::from(format!("theme-card-{}", th.id)))
                            .w(px(142.0))
                            .p(px(8.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(if active { t.accent } else { t.border }))
                            .cursor_pointer()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if is_dark_slot {
                                    this.select_dark_theme(th, cx);
                                } else {
                                    this.select_light_theme(th, cx);
                                }
                            }))
                            .child(
                                div()
                                    .h(px(44.0))
                                    .w_full()
                                    .rounded(px(7.0))
                                    .bg(rgb(th.sidebar_bg))
                                    .border_1()
                                    .border_color(rgb(th.border_subtle))
                                    .p(px(4.0))
                                    .flex()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h_full()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(6.0)).w_full().rounded(px(3.0)).bg(rgb(th.sidebar_active)))
                                            .child(div().h(px(5.0)).w(px(22.0)).rounded(px(2.0)).bg(rgb(th.sidebar_hover))),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .h_full()
                                            .rounded(px(5.0))
                                            .bg(rgb(th.pane_bg))
                                            .p(px(4.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.0))
                                            .child(div().h(px(4.0)).w(px(46.0)).rounded(px(2.0)).bg(rgb(th.accent)))
                                            .child(div().h(px(4.0)).w(px(64.0)).rounded(px(2.0)).bg(rgb(th.text_dim))),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .text_color(rgb(t.text))
                                            .child(th.name),
                                    )
                                    .when(active, |el| {
                                        el.child(div().text_size(px(11.0)).text_color(rgb(t.accent)).child("✓"))
                                    }),
                            )
                    };

                div()
                    .id("settings-appearance-scroll")
                    .flex_1()
                    .h_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(20.0))
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    // Appearance mode selector (Auto / Light / Dark)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Appearance", "外观模式")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(
                                        [
                                            ("auto", lang.pick("Auto (System)", "跟随系统")),
                                            ("light", lang.pick("☀  Light", "☀  浅色")),
                                            ("dark", lang.pick("☾  Dark", "☾  深色")),
                                        ]
                                        .into_iter()
                                        .map(|(mode, label)| {
                                            let active = current_appearance == mode;
                                            div()
                                                .id(SharedString::from(format!("appear-{mode}")))
                                                .px(px(11.0))
                                                .py(px(6.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                                .border_1()
                                                .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                                .text_size(px(12.0))
                                                .text_color(rgb(if active { t.text } else { t.text_dim }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_appearance(mode, cx);
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Separate Light Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Light Theme", "浅色主题")),
                                    )
                                    .when(!self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::LIGHT_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_light_id, false, t, cx)
                                    })),
                            ),
                    )
                    // Separate Dark Theme picker
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Dark Theme", "深色主题")),
                                    )
                                    .when(self.theme.dark, |el| {
                                        el.child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(rgba(t.accent_soft))
                                                .text_size(px(10.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick("Active", "当前使用")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .children(Theme::DARK_THEMES.iter().copied().map(|th| {
                                        render_theme_card(th, th.id == current_dark_id, true, t, cx)
                                    })),
                            ),
                    )
                    // Window & sidebar opacity control
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Window & sidebar opacity",
                                                        "窗口与侧边栏不透明度",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Adjust sidebar backdrop translucency · 100% disables blur for deeper darks",
                                                        "调节侧边栏与窗口背景不透明度 · 100% 关闭毛玻璃透底，暗色更深邃",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .id("opacity-dec")
                                                    .w(px(28.0))
                                                    .h(px(26.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_color(rgb(t.text))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.step_window_opacity(-0.05, window, cx);
                                                    }))
                                                    .child("−"),
                                            )
                                            .child(
                                                div()
                                                    .w(px(44.0))
                                                    .flex()
                                                    .justify_center()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(format!("{window_opacity_pct}%")),
                                            )
                                            .child(
                                                div()
                                                    .id("opacity-inc")
                                                    .w(px(28.0))
                                                    .h(px(26.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .flex()
                                                    .items_center()
                                                    .justify_center()
                                                    .text_color(rgb(t.text))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, window, cx| {
                                                        this.step_window_opacity(0.05, window, cx);
                                                    }))
                                                    .child("+"),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(opacity_fill))
                                            .rounded(px(999.0))
                                            .bg(rgb(t.accent)),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap(px(6.0))
                                    .children(
                                        [
                                            (0.70_f32, "opacity-70", lang.pick("70% Frosted", "70% 通透")),
                                            (0.85_f32, "opacity-85", lang.pick("85% Soft", "85% 柔和")),
                                            (0.90_f32, "opacity-90", lang.pick("90% Default", "90% 默认")),
                                            (0.95_f32, "opacity-95", lang.pick("95% Deep", "95% 深邃")),
                                            (1.00_f32, "opacity-100", lang.pick("100% Opaque", "100% 不透明")),
                                        ]
                                        .into_iter()
                                        .map(|(preset, id, label)| {
                                            let active = (window_opacity - preset).abs() < 0.005;
                                            div()
                                                .id(id)
                                                .px(px(9.0))
                                                .py(px(4.5))
                                                .rounded(px(7.0))
                                                .bg(rgb(if active {
                                                    t.sidebar_active
                                                } else {
                                                    t.sidebar_hover
                                                }))
                                                .border_1()
                                                .border_color(rgb(if active {
                                                    t.accent
                                                } else {
                                                    t.border_subtle
                                                }))
                                                .text_size(px(11.0))
                                                .font_weight(if active {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(rgb(if active {
                                                    t.text
                                                } else {
                                                    t.text_dim
                                                }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    this.set_window_opacity(preset, window, cx);
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            )
                            // Gaussian blur divider + control
                            .child(
                                div()
                                    .w_full()
                                    .pt(px(10.0))
                                    .border_t_1()
                                    .border_color(rgb(t.border_subtle))
                                    .when(opacity_is_solid, |el| el.opacity(0.6))
                                    .flex()
                                    .flex_col()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(12.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .child(if supports_custom_blur {
                                                                        lang.pick(
                                                                            "Gaussian blur radius",
                                                                            "高斯模糊强度",
                                                                        )
                                                                    } else {
                                                                        lang.pick(
                                                                            "Backdrop blur",
                                                                            "背景模糊样式",
                                                                        )
                                                                    }),
                                                            )
                                                            .when(opacity_is_solid, |el| {
                                                                el.child(
                                                                    div()
                                                                        .px(px(6.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(99.0))
                                                                        .bg(rgb(t.sidebar_hover))
                                                                        .text_size(px(10.0))
                                                                        .text_color(rgb(t.text_dim))
                                                                        .child(lang.pick(
                                                                            "Paused at 100% opacity",
                                                                            "100% 不透明时暂停",
                                                                        )),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .child(if supports_custom_blur {
                                                                lang.pick(
                                                                    "Control background Gaussian blur strength (0 = clear transparency, 80 = heavy frost)",
                                                                    "调节窗口背后的高斯模糊半径（0 为纯透明无模糊，80 为重度磨砂）",
                                                                )
                                                            } else if cfg!(target_os = "windows") {
                                                                lang.pick(
                                                                    "Switch between clear transparency, Windows Mica, or Acrylic blur",
                                                                    "在纯透明、Windows Mica 材质与 Acrylic 模糊之间切换",
                                                                )
                                                            } else {
                                                                lang.pick(
                                                                    "Toggle compositor backdrop blur behind translucent window regions",
                                                                    "开关半透明窗口背后的合成器背景模糊",
                                                                )
                                                            }),
                                                    ),
                                            )
                                            .when(supports_custom_blur, |el| {
                                                el.child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .id("blur-dec")
                                                                .w(px(28.0))
                                                                .h(px(26.0))
                                                                .rounded(px(7.0))
                                                                .bg(rgb(t.sidebar_hover))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_color(rgb(t.text))
                                                                .cursor_pointer()
                                                                .on_click(cx.listener(|this, _, window, cx| {
                                                                    this.step_window_blur(-5, window, cx);
                                                                }))
                                                                .child("−"),
                                                        )
                                                        .child(
                                                            div()
                                                                .w(px(48.0))
                                                                .flex()
                                                                .justify_center()
                                                                .text_size(px(12.5))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(rgb(t.text))
                                                                .child(if window_blur == 0 {
                                                                    lang.pick("Off", "关闭").to_string()
                                                                } else {
                                                                    format!("{window_blur} px")
                                                                }),
                                                        )
                                                        .child(
                                                            div()
                                                                .id("blur-inc")
                                                                .w(px(28.0))
                                                                .h(px(26.0))
                                                                .rounded(px(7.0))
                                                                .bg(rgb(t.sidebar_hover))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .text_color(rgb(t.text))
                                                                .cursor_pointer()
                                                                .on_click(cx.listener(|this, _, window, cx| {
                                                                    this.step_window_blur(5, window, cx);
                                                                }))
                                                                .child("+"),
                                                        ),
                                                )
                                            }),
                                    )
                                    .when(supports_custom_blur, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .h(px(5.0))
                                                .rounded(px(999.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(blur_fill))
                                                        .rounded(px(999.0))
                                                        .bg(rgb(t.accent)),
                                                ),
                                        )
                                    })
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap(px(6.0))
                                            .children({
                                                let presets: Vec<(u32, &'static str, &'static str)> =
                                                    if supports_custom_blur {
                                                        vec![
                                                            (0, "blur-0", lang.pick("0 Off", "0 无模糊")),
                                                            (10, "blur-10", lang.pick("10 Light", "10 轻柔")),
                                                            (20, "blur-20", lang.pick("20 Default", "20 默认")),
                                                            (40, "blur-40", lang.pick("40 Strong", "40 较强")),
                                                            (65, "blur-65", lang.pick("65 Heavy", "65 重度")),
                                                        ]
                                                    } else if cfg!(target_os = "windows") {
                                                        vec![
                                                            (0, "blur-0", lang.pick("Off (Clear)", "关闭（纯透明）")),
                                                            (20, "blur-20", lang.pick("Mica", "Mica 材质")),
                                                            (45, "blur-45", lang.pick("Acrylic Blur", "Acrylic 模糊")),
                                                        ]
                                                    } else {
                                                        vec![
                                                            (0, "blur-0", lang.pick("Off", "关闭")),
                                                            (20, "blur-20", lang.pick("Blur", "开启模糊")),
                                                        ]
                                                    };
                                                presets.into_iter().map(|(preset, id, label)| {
                                                    let active = if supports_custom_blur {
                                                        window_blur == preset
                                                    } else if cfg!(target_os = "windows") {
                                                        (preset == 0 && window_blur == 0)
                                                            || (preset == 20 && (1..=25).contains(&window_blur))
                                                            || (preset == 45 && window_blur > 25)
                                                    } else {
                                                        (preset == 0 && window_blur == 0)
                                                            || (preset > 0 && window_blur > 0)
                                                    };
                                                    div()
                                                        .id(id)
                                                        .px(px(9.0))
                                                        .py(px(4.5))
                                                        .rounded(px(7.0))
                                                        .bg(rgb(if active {
                                                            t.sidebar_active
                                                        } else {
                                                            t.sidebar_hover
                                                        }))
                                                        .border_1()
                                                        .border_color(rgb(if active {
                                                            t.accent
                                                        } else {
                                                            t.border_subtle
                                                        }))
                                                        .text_size(px(11.0))
                                                        .font_weight(if active {
                                                            FontWeight::MEDIUM
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(rgb(if active {
                                                            t.text
                                                        } else {
                                                            t.text_dim
                                                        }))
                                                        .cursor_pointer()
                                                        .on_click(cx.listener(move |this, _, window, cx| {
                                                            this.set_window_blur(preset, window, cx);
                                                        }))
                                                        .child(label)
                                                })
                                            }),
                                    ),
                            ),
                    )
                    // App Icon selector (Classic vs Triceratops variants)
                    .when(can_change_app_icon, |el| {
                        el.child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(t.text))
                                                .child(lang.pick("App Icon", "应用图标")),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_dim))
                                                .child(lang.pick(
                                                    "Choose the Retty icon shown in the Dock, switcher, or taskbar",
                                                    "选择在程序坞、应用切换器或任务栏中显示的 Retty 图标",
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(10.0))
                                        .children(AppIconStyle::ALL.iter().copied().map(|style| {
                                            let active = current_app_icon == style;
                                            let label = match style {
                                                AppIconStyle::Classic => {
                                                    lang.pick("Classic", "经典终端")
                                                }
                                                AppIconStyle::Triceratops => {
                                                    lang.pick("Triceratops", "纯三角龙")
                                                }
                                                AppIconStyle::TriceratopsDark => {
                                                    lang.pick("Dino Dark", "深色三角龙")
                                                }
                                                AppIconStyle::TriceratopsLight => {
                                                    lang.pick("Dino Light", "浅色三角龙")
                                                }
                                            };
                                            div()
                                                .id(SharedString::from(format!(
                                                    "app-icon-card-{}",
                                                    style.id()
                                                )))
                                                .w(px(118.0))
                                                .p(px(10.0))
                                                .rounded(px(10.0))
                                                .bg(rgb(t.pane_bg))
                                                .border_1()
                                                .border_color(rgb(if active {
                                                    t.accent
                                                } else {
                                                    t.border
                                                }))
                                                .cursor_pointer()
                                                .hover(move |s| {
                                                    s.bg(rgb(if active {
                                                        t.pane_bg
                                                    } else {
                                                        t.sidebar_hover
                                                    }))
                                                })
                                                .flex()
                                                .flex_col()
                                                .items_center()
                                                .gap(px(8.0))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.select_app_icon(style, cx);
                                                }))
                                                .child(app_icon_preview(style, 56.0))
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(px(4.0))
                                                        .child(
                                                            div()
                                                                .text_size(px(11.5))
                                                                .font_weight(if active {
                                                                    FontWeight::SEMIBOLD
                                                                } else {
                                                                    FontWeight::NORMAL
                                                                })
                                                                .text_color(rgb(t.text))
                                                                .child(label),
                                                        )
                                                        .when(active, |el| {
                                                            el.child(
                                                                div()
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(t.accent))
                                                                    .child("✓"),
                                                            )
                                                        }),
                                                )
                                        })),
                                ),
                        )
                    })
                    // Tab layout (Horizontal Tabs vs Vertical Tabs in Sidebar)
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Tab layout", "标签页布局")),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Show vertical tabs in the sidebar and hide the top horizontal tab bar",
                                                "在侧边栏中纵向显示标签页并隐藏顶部横向标签栏",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .p(px(2.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .gap(px(2.0))
                                    .children(
                                        [
                                            (
                                                false,
                                                "tab-layout-horizontal",
                                                lang.pick("Horizontal Tabs", "横向标签栏"),
                                            ),
                                            (
                                                true,
                                                "tab-layout-vertical",
                                                lang.pick("Vertical Tabs", "侧边栏纵向"),
                                            ),
                                        ]
                                        .into_iter()
                                        .map(|(is_vertical, id, label)| {
                                            let active = vertical_tabs == is_vertical;
                                            div()
                                                .id(id)
                                                .px(px(9.0))
                                                .py(px(4.5))
                                                .rounded(px(6.0))
                                                .when(active, |el| el.bg(rgb(t.pane_bg)).shadow_xs())
                                                .text_size(px(11.5))
                                                .font_weight(if active {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(rgb(if active {
                                                    t.text
                                                } else {
                                                    t.text_dim
                                                }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    if this.config.vertical_tabs != is_vertical {
                                                        this.config.vertical_tabs = is_vertical;
                                                        let _ = this.config.save();
                                                        cx.notify();
                                                    }
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Pane corner cutout toggle
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick(
                                                "Pane corner icon cutout",
                                                "窗格左上角图标绕行",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Curve the pane border smoothly around the top-left icon",
                                                "窗格边框与阴影绕过左上角图标，关闭则使用常规圆角标题栏",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("toggle-pane-cutout")
                                    .flex_shrink_0()
                                    .w(px(38.0))
                                    .h(px(22.0))
                                    .p(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(rgb(if pane_icon_cutout {
                                        t.accent
                                    } else {
                                        t.sidebar_hover
                                    }))
                                    .flex()
                                    .items_center()
                                    .when(pane_icon_cutout, |el| el.justify_end())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.pane_icon_cutout =
                                            !this.config.pane_icon_cutout;
                                        let _ = this.config.save();
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .w(px(18.0))
                                            .h(px(18.0))
                                            .rounded(px(999.0))
                                            .bg(rgb(0xFFFFFF))
                                            .shadow_xs(),
                                    ),
                            ),
                    )
                    // Working icon glow style (Orbiting Comet / Breathing Ring / Off)
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick(
                                                "Working icon glow",
                                                "运行态图标光效",
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Animated brand-colored indicator around active pane icons",
                                                "窗格运行中时图标外圈的品牌色动态光效",
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .p(px(2.5))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .gap(px(2.0))
                                    .children(
                                        [
                                            (
                                                WorkingIconEffect::Comet,
                                                "glow-comet",
                                                lang.pick("Comet", "旋转光尾"),
                                            ),
                                            (
                                                WorkingIconEffect::Breathe,
                                                "glow-breathe",
                                                lang.pick("Breathing", "整圈呼吸灯"),
                                            ),
                                            (
                                                WorkingIconEffect::Off,
                                                "glow-off",
                                                lang.pick("Off", "关闭"),
                                            ),
                                        ]
                                        .into_iter()
                                        .map(|(mode, id, label)| {
                                            let active = working_effect == mode;
                                            div()
                                                .id(id)
                                                .px(px(9.0))
                                                .py(px(4.5))
                                                .rounded(px(6.0))
                                                .when(active, |el| el.bg(rgb(t.pane_bg)).shadow_xs())
                                                .text_size(px(11.5))
                                                .font_weight(if active {
                                                    FontWeight::MEDIUM
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(rgb(if active {
                                                    t.text
                                                } else {
                                                    t.text_dim
                                                }))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.working_icon_effect = mode;
                                                    let _ = this.config.save();
                                                    cx.notify();
                                                }))
                                                .child(label)
                                        }),
                                    ),
                            ),
                    )
                    // Font size stepper
                    .child(
                        div()
                            .w_full()
                            .p(px(12.0))
                            .rounded(px(10.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(t.text)).child(lang.pick("Font size", "字体大小")))
                                    .child(div().text_size(px(11.0)).text_color(rgb(t.text_dim)).child(lang.pick("Use ⌘+ / ⌘- anytime to zoom", "随时可用 ⌘+ / ⌘- 缩放"))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id("font-dec")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(-1.0, cx)))
                                            .child("−"),
                                    )
                                    .child(
                                        div()
                                            .w(px(44.0))
                                            .flex()
                                            .justify_center()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(t.text))
                                            .child(format!("{} px", font_size.round() as i32)),
                                    )
                                    .child(
                                        div()
                                            .id("font-inc")
                                            .w(px(28.0))
                                            .h(px(26.0))
                                            .rounded(px(7.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(rgb(t.text))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, _, cx| this.step_font_size(1.0, cx)))
                                            .child("+"),
                                    ),
                            ),
                    )
                    // Font family pills
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Terminal Font", "终端字体")),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .children(FONT_CHOICES.iter().copied().map(|fam| {
                                        let active = current_font == fam;
                                        div()
                                            .id(SharedString::from(format!("font-{fam}")))
                                            .px(px(11.0))
                                            .py(px(6.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                            .border_1()
                                            .border_color(rgb(if active { t.accent } else { t.border_subtle }))
                                            .text_size(px(12.0))
                                            .text_color(rgb(if active { t.text } else { t.text_dim }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.select_font_family(fam, cx);
                                            }))
                                            .child(fam)
                                    })),
                            ),
                    )
                    .into_any_element()
            }
            SettingsTab::Shortcuts => {
                let recording = self.recording_shortcut;
                let conflict = self.shortcut_conflict.clone();
                let categories = ["Tabs & Panes", "Sessions & Hosts", "View & App"];

                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Header with Reset Defaults button
                    .child(
                        div()
                            .px(px(20.0))
                            .pt(px(16.0))
                            .pb(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Keyboard Shortcuts", "快捷键")),
                                    )
                                    .when(recording.is_some(), |el| {
                                        el.child(
                                            div()
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.accent))
                                                .child(lang.pick(
                                                    "Press key combo · ⌫ Remove · Esc Cancel",
                                                    "按下组合键 · ⌫ 删除 · Esc 取消",
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("settings-reset-shortcuts")
                                    .px(px(9.0))
                                    .py(px(5.0))
                                    .rounded(px(7.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(11.5))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.config.keybindings.clear();
                                        this.recording_shortcut = None;
                                        this.shortcut_conflict = None;
                                        let mut disk = AppConfig::load();
                                        disk.keybindings.clear();
                                        let _ = disk.save();
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Reset Defaults", "恢复默认")),
                            ),
                    )
                    // Inline conflict banner when newly recorded shortcut collides
                    .when_some(conflict, |el, pending| {
                        let conflict_names: String = pending
                            .conflicts
                            .iter()
                            .map(|a| lang.action_title(*a))
                            .collect::<Vec<_>>()
                            .join(", ");
                        let sc_display = pending.shortcut.display_caps().join("");
                        let p_ok = pending.clone();
                        el.child(
                            div()
                                .mx(px(20.0))
                                .mt(px(10.0))
                                .px(px(12.0))
                                .py(px(9.0))
                                .rounded(px(9.0))
                                .bg(rgba((t.blocked << 8) | 0x1A))
                                .border_1()
                                .border_color(rgba((t.blocked << 8) | 0x60))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .text_size(px(11.5))
                                        .text_color(rgb(t.text))
                                        .child(if lang == Lang::Zh {
                                            format!("{sc_display} 已被「{conflict_names}」占用，是否替换？")
                                        } else {
                                            format!("{sc_display} is already used by {conflict_names}. Replace?")
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            div()
                                                .id("settings-conflict-cancel")
                                                .px(px(8.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.pane_bg))
                                                .text_size(px(11.0))
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Cancel", "取消")),
                                        )
                                        .child(
                                            div()
                                                .id("settings-conflict-confirm")
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .bg(rgb(t.accent))
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    this.config.assign_shortcut(
                                                        p_ok.target_action,
                                                        p_ok.replace_idx,
                                                        p_ok.shortcut.clone(),
                                                        true,
                                                    );
                                                    let _ = this.config.save();
                                                    this.shortcut_conflict = None;
                                                    cx.notify();
                                                }))
                                                .child(lang.pick("Replace", "替换绑定")),
                                        ),
                                ),
                        )
                    })
                    // Scrollable categorized action rows
                    .child(
                        div()
                            .id("settings-shortcuts-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .px(px(20.0))
                            .py(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            // Windows/Linux shortcut preset selector (Rex default vs Mac-like Alt) — hidden on macOS
                            .when(!cfg!(target_os = "macos"), |el| {
                                el.child({
                                    let cur_preset = self.config.windows_shortcut_preset;
                                div()
                                    .w_full()
                                    .px(px(12.0))
                                    .py(px(10.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(12.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(rgb(t.text))
                                                    .child(lang.pick(
                                                        "Windows / Linux Shortcut Preset",
                                                        "Windows / Linux 快捷键预设",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Rex Default uses Ctrl+Shift; Alt preset replaces Cmd with Alt (Alt+T, Alt+W, Alt+1–9, Alt+C/V) to avoid terminal Ctrl conflicts",
                                                        "默认与 Rex Windows 一致（Ctrl+Shift）；Alt 方案将 Cmd 映射为 Alt（Alt+T/W/1~9/C/V），避免终端 Ctrl 冲突并与 macOS 保持一致",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .p(px(2.5))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.sidebar_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(2.0))
                                            .children(
                                                [
                                                    (
                                                        WindowsShortcutPreset::Rex,
                                                        lang.pick("Rex Default", "Rex 默认"),
                                                        "win-preset-rex",
                                                    ),
                                                    (
                                                        WindowsShortcutPreset::Alt,
                                                        lang.pick("Alt (Mac-like)", "Alt (类 Mac)"),
                                                        "win-preset-alt",
                                                    ),
                                                ]
                                                .into_iter()
                                                .map(|(preset, lbl, id)| {
                                                    let active = cur_preset == preset;
                                                    div()
                                                        .id(id)
                                                        .px(px(9.0))
                                                        .py(px(4.0))
                                                        .rounded(px(6.0))
                                                        .when(active, |el| {
                                                            el.bg(rgb(t.pane_bg))
                                                                .border_1()
                                                                .border_color(rgb(t.border_subtle))
                                                                .shadow_xs()
                                                        })
                                                        .when(!active, |el| {
                                                            el.hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                        })
                                                        .cursor_pointer()
                                                        .text_size(px(11.0))
                                                        .font_weight(if active {
                                                            FontWeight::SEMIBOLD
                                                        } else {
                                                            FontWeight::NORMAL
                                                        })
                                                        .text_color(rgb(if active {
                                                            t.text
                                                        } else {
                                                            t.text_dim
                                                        }))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            if this.config.windows_shortcut_preset != preset {
                                                                this.config.windows_shortcut_preset = preset;
                                                                for term in this.terminals.values() {
                                                                    term.update(cx, |tv, _| {
                                                                        tv.windows_shortcut_preset = preset;
                                                                    });
                                                                }
                                                                let mut disk = AppConfig::load();
                                                                disk.windows_shortcut_preset = preset;
                                                                let _ = disk.save();
                                                                cx.notify();
                                                            }
                                                        }))
                                                        .child(lbl)
                                                }),
                                            ),
                                    )
                                })
                            })
                            .children(categories.into_iter().map(|cat| {
                                let cat_label = match cat {
                                    "Tabs & Panes" => lang.pick("Tabs & Panes", "标签页与窗格"),
                                    "Sessions & Hosts" => lang.pick("Sessions & Hosts", "会话与主机"),
                                    _ => lang.pick("View & App", "视图与应用"),
                                };
                                let actions: Vec<AppAction> = AppAction::ALL
                                    .iter()
                                    .copied()
                                    .filter(|a| a.category() == cat)
                                    .collect();
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .px(px(4.0))
                                            .pb(px(2.0))
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text_dim))
                                            .child(cat_label),
                                    )
                                    .children(actions.into_iter().map(|action| {
                                        let shortcuts = self.config.shortcuts_for(action);
                                        let is_rec_add = recording == Some((action, None));
                                        let has_any = !shortcuts.is_empty();
                                        let row_group = SharedString::from(format!("sc-set-row-{}", action.id()));
                                        div()
                                            .id(SharedString::from(format!("sc-set-{}", action.id())))
                                            .group(row_group.clone())
                                            .w_full()
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(9.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .text_color(rgb(t.text))
                                                    .child(lang.action_title(action)),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .justify_end()
                                                    .gap(px(5.0))
                                                    .children(shortcuts.into_iter().enumerate().map(|(sidx, sc)| {
                                                        let is_rec_slot = recording == Some((action, Some(sidx)));
                                                        let caps = sc.display_caps();
                                                        div()
                                                            .id(SharedString::from(format!("sc-set-cap-{}-{sidx}", action.id())))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(2.0))
                                                            .px(px(6.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(if is_rec_slot { t.accent } else { t.sidebar_hover }))
                                                            .border_1()
                                                            .border_color(rgb(if is_rec_slot { t.accent } else { t.border_subtle }))
                                                            .cursor_pointer()
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.shortcut_conflict = None;
                                                                this.recording_shortcut = Some((action, Some(sidx)));
                                                                cx.notify();
                                                            }))
                                                            .when(is_rec_slot, |el| {
                                                                el.child(
                                                                    div()
                                                                        .text_size(px(10.5))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(rgb(0xFFFFFF))
                                                                        .child(lang.pick("Press keys…", "请按键…")),
                                                                )
                                                            })
                                                            .when(!is_rec_slot, |el| {
                                                                el.children(caps.into_iter().map(|c| {
                                                                    div()
                                                                        .text_size(px(11.0))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(rgb(t.text))
                                                                        .child(c)
                                                                }))
                                                                .child(
                                                                    div()
                                                                        .id(SharedString::from(format!("sc-set-del-{}-{sidx}", action.id())))
                                                                        .ml(px(3.0))
                                                                        .w(px(14.0))
                                                                        .h(px(14.0))
                                                                        .rounded(px(4.0))
                                                                        .flex()
                                                                        .items_center()
                                                                        .justify_center()
                                                                        .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                                            cx.stop_propagation();
                                                                            this.config.remove_shortcut_at(action, sidx);
                                                                            let _ = this.config.save();
                                                                            cx.notify();
                                                                        }))
                                                                        .child(icon_close(t.text_faint, 9.5)),
                                                                )
                                                            })
                                                    }))
                                                    .child(if is_rec_add {
                                                        div()
                                                            .px(px(7.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.accent))
                                                            .text_size(px(10.5))
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .text_color(rgb(0xFFFFFF))
                                                            .child(lang.pick("Press keys…", "请按键…"))
                                                            .into_any_element()
                                                    } else {
                                                        div()
                                                            .id(SharedString::from(format!("sc-set-add-{}", action.id())))
                                                            .px(px(6.0))
                                                            .py(px(2.5))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .border_1()
                                                            .border_color(rgb(t.border_subtle))
                                                            .cursor_pointer()
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(3.0))
                                                            .when(has_any, |el| {
                                                                el.opacity(0.0)
                                                                    .group_hover(row_group.clone(), |s| s.opacity(1.0))
                                                            })
                                                            .hover(move |s| s.border_color(rgb(t.accent)))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                cx.stop_propagation();
                                                                this.shortcut_conflict = None;
                                                                this.recording_shortcut = Some((action, None));
                                                                cx.notify();
                                                            }))
                                                            .child(icon_plus(t.text_dim, 10.5))
                                                            .when(!has_any, |el| {
                                                                el.child(
                                                                    div()
                                                                        .text_size(px(10.5))
                                                                        .text_color(rgb(t.text_faint))
                                                                        .child(lang.pick("Add", "添加")),
                                                                )
                                                            })
                                                            .into_any_element()
                                                    }),
                                            )
                                    }))
                            })),
                    )
                    .into_any_element()
            }
            SettingsTab::Hosts => {
                let snaps = self.snapshots.clone();
                let host_count = snaps.len();
                let editing_id = self.editing_host_id.clone();
                let popup_open = self.add_host_popup.is_some();
                let copied_err_id = self.copied_host_error_id.clone();
                let mono_font = self.config.font_family.clone();

                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .h_full()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    // Fixed top Hosts header with "+ Add ▾" popup trigger
                    .child(
                        div()
                            .flex_shrink_0()
                            .w_full()
                            .min_w(px(0.0))
                            .px(px(20.0))
                            .pt(px(16.0))
                            .pb(px(11.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.0))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(t.text))
                                            .child(lang.pick("Hosts", "主机列表")),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.0))
                                            .rounded(px(99.0))
                                            .bg(rgb(t.sidebar_hover))
                                            .text_size(px(10.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(format!("{host_count}")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .when_some(first_online_rex_host.clone(), |el, hid| {
                                        el.child(
                                            div()
                                                .id("hosts-sync-rex-btn")
                                                .flex_shrink_0()
                                                .h(px(28.0))
                                                .px(px(10.0))
                                                .rounded(px(8.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .flex()
                                                .items_center()
                                                .gap(px(5.0))
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text_dim))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)).text_color(rgb(t.text)))
                                                .tooltip(hover_tooltip(
                                                    lang.pick("Sync Hosts from Rex", "从 Rex 同步主机"),
                                                    None,
                                                    t,
                                                ))
                                                .on_click(cx.listener(move |this, _, _, _| {
                                                    this.backend.send(HostCommand::ImportHosts {
                                                        from_host_id: hid.clone(),
                                                    });
                                                }))
                                                .child(icon_refresh(t.text_dim, 12.5))
                                                .child(lang.pick("Sync from Rex", "从 Rex 同步")),
                                        )
                                    })
                                    .child(
                                        div()
                                            .id("hosts-add-menu-btn")
                                            .flex_shrink_0()
                                            .h(px(28.0))
                                            .px(px(11.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(if popup_open { t.sidebar_active } else { t.accent }))
                                            .flex()
                                            .items_center()
                                            .gap(px(5.0))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(if popup_open { t.text } else { 0xFFFFFF }))
                                            .cursor_pointer()
                                            .tooltip(hover_tooltip(
                                                lang.pick(
                                                    "Add host manually or discover remotes",
                                                    "手动添加主机或发现远端主机",
                                                ),
                                                None,
                                                t,
                                            ))
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                if this.add_host_popup.is_some() {
                                                    this.add_host_popup = None;
                                                    this.host_form = None;
                                                    cx.notify();
                                                } else {
                                                    this.open_add_host_popup(AddHostPopupTab::Manual, None, w, cx);
                                                }
                                            }))
                                            .child(icon_plus(
                                                if popup_open { t.text } else { 0xFFFFFF },
                                                13.0,
                                            ))
                                            .child(lang.pick("Add ▾", "添加 ▾")),
                                    ),
                            ),
                    )
                    // Full-height bottom-aligned Configured Hosts card with internal smooth vertical scroll
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .size_full()
                                    .min_w(px(0.0))
                                    .min_h(px(0.0))
                                    .overflow_hidden()
                                    .rounded(px(10.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .id("settings-hosts-scroll")
                                            .flex_1()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .min_h(px(0.0))
                                            .overflow_y_scroll()
                                            .overflow_x_hidden()
                                            .flex()
                                            .flex_col()
                                            .children(snaps.iter().enumerate().map(|(i, h)| {
                                let hid_drag = h.config.id.clone();
                                let hid_chk = h.config.id.clone();
                                let hid_up = h.config.id.clone();
                                let hid_dn = h.config.id.clone();
                                let hid_disc = h.config.id.clone();
                                let hid_re = h.config.id.clone();
                                let hid_rm = h.config.id.clone();
                                let hid_err_copy = h.config.id.clone();
                                let cfg_edit = h.config.clone();
                                let is_editing = editing_id.as_deref() == Some(h.config.id.as_str());
                                let is_hc = h.config.backend == HostBackend::HerdrCore;
                                let is_online = h.status == ConnStatus::Online;
                                let can_up = i > 0;
                                let can_dn = i + 1 < host_count;
                                let dot_color = match h.status {
                                    ConnStatus::Online => t.online,
                                    ConnStatus::Connecting => t.text_faint,
                                    ConnStatus::Offline => t.blocked,
                                };
                                let jump_hops = h.config.effective_jump_hops();
                                let jump_summary = if jump_hops.is_empty() {
                                    None
                                } else {
                                    Some(
                                        jump_hops
                                            .iter()
                                            .map(|hp| hp.host.as_str())
                                            .collect::<Vec<_>>()
                                            .join(" → "),
                                    )
                                };
                                let has_any_pw = h.config.has_any_ssh_password();
                                let host_err = h.error.clone().filter(|_| h.status != ConnStatus::Online);
                                let err_copied = copied_err_id.as_deref() == Some(h.config.id.as_str());
                                let mono_err = mono_font.clone();
                                let drag_payload = DragHost {
                                    host_id: hid_drag.clone(),
                                    label: h.config.label.clone(),
                                };
                                let subtitle_drag = lang.pick("Drop onto another host to reorder", "拖放到其他主机以调整顺序");

                                div()
                                    .flex_shrink_0()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .when(i > 0, |el| el.border_t_1().border_color(rgb(t.border_subtle)))
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .id(SharedString::from(format!("host-row-{hid_drag}")))
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(12.0))
                                            .py(px(9.0))
                                            .when(is_editing, |el| el.bg(rgba(t.accent_soft)))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .cursor_grab()
                                            .on_drag(drag_payload, move |drag, _, _, cx| {
                                                cx.new(|_| DragGhostView {
                                                    title: drag.label.clone().into(),
                                                    subtitle: subtitle_drag.into(),
                                                    program: None,
                                                    theme: t,
                                                })
                                            })
                                            .drag_over::<DragHost>(move |style, drag, _, _| {
                                                if drag.host_id != hid_chk {
                                                    style.border_t_2().border_color(rgb(t.accent))
                                                } else {
                                                    style
                                                }
                                            })
                                            .on_drop(cx.listener(move |this, drag: &DragHost, _, _| {
                                                if drag.host_id != hid_drag {
                                                    this.backend.send(HostCommand::MoveHost {
                                                        host_id: drag.host_id.clone(),
                                                        to_index: i,
                                                    });
                                                }
                                            }))
                                            .child(div().w(px(7.0)).h(px(7.0)).flex_shrink_0().rounded(px(99.0)).bg(rgb(dot_color)))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(h.config.label.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .flex_shrink_0()
                                                                    .px(px(5.0))
                                                                    .py(px(1.0))
                                                                    .rounded(px(4.0))
                                                                    .bg(rgb(t.sidebar_hover))
                                                                    .text_size(px(9.5))
                                                                    .text_color(rgb(if is_hc { t.accent } else { t.text_faint }))
                                                                    .child(if is_hc { "herdr-core" } else { "rex" }),
                                                            )
                                                            .when_some(jump_summary, |el, j| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(150.0))
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            })
                                                            .when(h.using_backup && h.status == ConnStatus::Online, |el| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba((t.working << 8) | if t.dark { 0x26 } else { 0x1A }))
                                                                        .text_size(px(9.5))
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(rgb(t.working))
                                                                        .child(lang.pick("Backup", "备用")),
                                                                )
                                                            })
                                                            .when(has_any_pw, |el| {
                                                                el.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .px(px(5.0))
                                                                        .py(px(1.0))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgb(t.sidebar_hover))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.text_dim))
                                                                        .child(lang.pick("password", "密码")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(11.0))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(h.config.url.clone()),
                                                    )
                                                    .when_some(h.config.backup_url.clone().filter(|s| !s.trim().is_empty()), |el, b_url| {
                                                        el.child(
                                                            div()
                                                                .w_full()
                                                                .text_size(px(10.5))
                                                                .text_color(rgb(if h.using_backup && h.status == ConnStatus::Online {
                                                                    t.working
                                                                } else {
                                                                    t.text_faint
                                                                }))
                                                                .truncate()
                                                                .child(format!(
                                                                    "{}: {b_url}",
                                                                    lang.pick("Backup", "备用")
                                                                )),
                                                        )
                                                    }),
                                            )
                                            // Reorder up/down + Edit + Discover + Reconnect + Delete (uniform SVG icons + tooltips)
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(2.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-up-{hid_up}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Up", "上移"), None, t))
                                                            .when(can_up, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_up.clone(),
                                                                            to_index: i.saturating_sub(1),
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_up, |el| el.opacity(0.28))
                                                            .child(icon_arrow_up(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-dn-{hid_dn}")))
                                                            .w(px(22.0))
                                                            .h(px(22.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .tooltip(hover_tooltip(lang.pick("Move Down", "下移"), None, t))
                                                            .when(can_dn, |el| {
                                                                el.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                    .on_click(cx.listener(move |this, _, _, _| {
                                                                        this.backend.send(HostCommand::MoveHost {
                                                                            host_id: hid_dn.clone(),
                                                                            to_index: i + 1,
                                                                        });
                                                                    }))
                                                            })
                                                            .when(!can_dn, |el| el.opacity(0.28))
                                                            .child(icon_arrow_down(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-edit-{}", cfg_edit.id)))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .when(is_editing, |el| el.bg(rgb(t.sidebar_active)))
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Edit Host", "编辑主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, w, cx| {
                                                                if this.editing_host_id.as_deref() == Some(cfg_edit.id.as_str()) {
                                                                    this.editing_host_id = None;
                                                                    this.host_form = None;
                                                                    this.add_host_error = None;
                                                                    cx.notify();
                                                                } else {
                                                                    this.start_edit_host(&cfg_edit, w, cx);
                                                                }
                                                            }))
                                                            .child(icon_edit(if is_editing { t.accent } else { t.text_dim }, 13.0)),
                                                    )
                                                    .when(is_online, |el| {
                                                        el.child(
                                                            div()
                                                                .id(SharedString::from(format!("host-disc-{hid_disc}")))
                                                                .w(px(24.0))
                                                                .h(px(24.0))
                                                                .rounded(px(6.0))
                                                                .flex()
                                                                .items_center()
                                                                .justify_center()
                                                                .cursor_pointer()
                                                                .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                                .tooltip(hover_tooltip(
                                                                    lang.pick("Discover Remotes from This Host", "从此主机发现更多远端"),
                                                                    None,
                                                                    t,
                                                                ))
                                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                                .on_click(cx.listener(move |this, _, w, cx| {
                                                                    this.open_add_host_popup(
                                                                        AddHostPopupTab::Discover,
                                                                        Some(hid_disc.clone()),
                                                                        w,
                                                                        cx,
                                                                    );
                                                                }))
                                                                .child(icon_search(t.text_dim, 13.0)),
                                                        )
                                                    })
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-recon-{hid_re}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Reconnect", "重新连接"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, _| {
                                                                this.backend.send(HostCommand::Reconnect {
                                                                    host_id: hid_re.clone(),
                                                                });
                                                            }))
                                                            .child(icon_refresh(t.text_dim, 13.0)),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("host-del-{hid_rm}")))
                                                            .w(px(24.0))
                                                            .h(px(24.0))
                                                            .rounded(px(6.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                            .tooltip(hover_tooltip(
                                                                lang.pick("Delete Host", "删除主机"),
                                                                None,
                                                                t,
                                                            ))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                if this.editing_host_id.as_deref() == Some(hid_rm.as_str()) {
                                                                    this.editing_host_id = None;
                                                                    this.host_form = None;
                                                                }
                                                                if this.snapshots.iter().any(|h| {
                                                                    h.config.id == hid_rm && h.config.is_local_herdr_core()
                                                                }) {
                                                                    this.config.dismissed_local_herdr_core = true;
                                                                }
                                                                this.backend.send(HostCommand::RemoveHost {
                                                                    host_id: hid_rm.clone(),
                                                                });
                                                                cx.notify();
                                                            }))
                                                            .child(icon_close(t.text_dim, 13.0)),
                                                    ),
                                            ),
                                    )
                                    // Full multi-line scrollable SSH / connection error log box
                                    .when_some(host_err, |el, err| {
                                        let err_for_copy = err.clone();
                                        let is_missing_server = retty_core::state::host::is_server_not_installed_error(&err);
                                        let hid_for_guide = hid_err_copy.clone();
                                        let lines: Vec<String> = err
                                            .lines()
                                            .map(|l| l.to_string())
                                            .collect();
                                        let err_bg = rgba((t.error << 8) | if t.dark { 0x1A } else { 0x12 });
                                        let err_border = rgba((t.error << 8) | if t.dark { 0x4A } else { 0x3D });
                                        el.child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .px(px(12.0))
                                                .pb(px(9.0))
                                                .child(
                                                    div()
                                                        .w_full()
                                                        .min_w(px(0.0))
                                                        .rounded(px(7.0))
                                                        .bg(err_bg)
                                                        .border_1()
                                                        .border_color(err_border)
                                                        .overflow_hidden()
                                                        .flex()
                                                        .flex_col()
                                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                        .child(
                                                            div()
                                                                .w_full()
                                                                .px(px(8.0))
                                                                .py(px(4.0))
                                                                .border_b_1()
                                                                .border_color(err_border)
                                                                .flex()
                                                                .items_center()
                                                                .justify_between()
                                                                .gap(px(6.0))
                                                                .child(
                                                                    div()
                                                                        .text_size(px(10.0))
                                                                        .font_weight(FontWeight::SEMIBOLD)
                                                                        .text_color(rgb(t.error))
                                                                        .child(lang.pick("Connection Log", "连接错误日志")),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .flex()
                                                                        .items_center()
                                                                        .gap(px(5.0))
                                                                        .when(is_missing_server, |row| {
                                                                            row.child(
                                                                                div()
                                                                                    .id(SharedString::from(format!("host-err-guide-{hid_for_guide}")))
                                                                                    .px(px(6.5))
                                                                                    .py(px(1.5))
                                                                                    .rounded(px(4.0))
                                                                                    .bg(rgb(t.accent))
                                                                                    .text_size(px(10.0))
                                                                                    .font_weight(FontWeight::MEDIUM)
                                                                                    .text_color(rgb(0xFFFFFF))
                                                                                    .cursor_pointer()
                                                                                    .hover(|s| s.opacity(0.9))
                                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                                        if let Some(snap) = this.snapshots.iter().find(|h| h.config.id == hid_for_guide).cloned() {
                                                                                            this.open_server_install_guide_for_host(&snap, cx);
                                                                                        }
                                                                                    }))
                                                                                    .child(lang.pick("Install Guide ↗", "安装指南 ↗")),
                                                                            )
                                                                        })
                                                                        .child(
                                                                            div()
                                                                                .id(SharedString::from(format!("host-err-copy-{hid_err_copy}")))
                                                                                .px(px(6.0))
                                                                                .py(px(1.5))
                                                                                .rounded(px(4.0))
                                                                                .bg(rgb(t.pane_bg))
                                                                                .border_1()
                                                                                .border_color(err_border)
                                                                                .text_size(px(10.0))
                                                                                .text_color(rgb(if err_copied { t.online } else { t.text_dim }))
                                                                                .cursor_pointer()
                                                                                .hover(move |s| s.text_color(rgb(t.text)))
                                                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                                                    cx.write_to_clipboard(ClipboardItem::new_string(err_for_copy.clone()));
                                                                                    this.copied_host_error_id = Some(hid_err_copy.clone());
                                                                                    cx.notify();
                                                                                    let expected = hid_err_copy.clone();
                                                                                    cx.spawn(async move |weak, cx| {
                                                                                        cx.background_executor().timer(Duration::from_secs(2)).await;
                                                                                        let _ = weak.update(cx, |this, cx| {
                                                                                            if this.copied_host_error_id.as_deref() == Some(expected.as_str()) {
                                                                                                this.copied_host_error_id = None;
                                                                                                cx.notify();
                                                                                            }
                                                                                        });
                                                                                    })
                                                                                    .detach();
                                                                                }))
                                                                                .child(if err_copied {
                                                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                                                } else {
                                                                                    lang.pick("Copy Log", "复制日志")
                                                                                }),
                                                                        ),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .id(SharedString::from(format!("host-err-log-{i}")))
                                                                .w_full()
                                                                .max_h(px(116.0))
                                                                .overflow_y_scroll()
                                                                .px(px(8.0))
                                                                .py(px(6.0))
                                                                .flex()
                                                                .flex_col()
                                                                .gap(px(2.0))
                                                                .font_family(mono_err)
                                                                .text_size(px(10.5))
                                                                .line_height(px(14.5))
                                                                .text_color(rgb(t.error))
                                                                .children(lines.into_iter().map(|line| {
                                                                    div().w_full().min_w(px(0.0)).child(line)
                                                                })),
                                                        ),
                                                ),
                                        )
                                    })
                                    // Inline Edit Host panel when editing this host
                                    .when(is_editing, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .min_w(px(0.0))
                                                .px(px(12.0))
                                                .py(px(10.0))
                                                .bg(rgb(t.sidebar_bg))
                                                .border_t_1()
                                                .border_color(rgb(t.border_subtle))
                                                .child(self.render_host_form_fields(true, cx)),
                                        )
                                    })
                            })),
                                    ),
                            ),
                    )
                    .into_any_element()
            }
        };

        div()
            .id("settings-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000077))
            .flex()
            .items_center()
            .justify_center()
            .track_focus(&self.modal_focus)
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.settings_open = None;
                    this.language_dropdown_open = false;
                    this.add_host_popup = None;
                    this.editing_host_id = None;
                    this.host_form = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .relative()
                    .w(px(680.0))
                    .max_w(px(680.0))
                    .h(px(520.0))
                    .rounded(px(14.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Left settings navigation rail (macOS / Rex Settings style)
                    .child(
                        div()
                            .w(px(156.0))
                            .flex_shrink_0()
                            .h_full()
                            .p(px(12.0))
                            .border_r_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Settings", "设置")),
                            )
                            .child(settings_nav_item(
                                "nav-general",
                                icon_settings(if tab == SettingsTab::General { t.text } else { t.text_dim }),
                                lang.pick("General", "通用"),
                                tab == SettingsTab::General,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::General);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-appearance",
                                icon_sun(if tab == SettingsTab::Appearance { t.text } else { t.text_dim }),
                                lang.pick("Appearance", "外观"),
                                tab == SettingsTab::Appearance,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Appearance);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-shortcuts",
                                icon_command(if tab == SettingsTab::Shortcuts { t.text } else { t.text_dim }),
                                lang.pick("Shortcuts", "快捷键"),
                                tab == SettingsTab::Shortcuts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Shortcuts);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.editing_host_id = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(settings_nav_item(
                                "nav-hosts",
                                icon_globe(if tab == SettingsTab::Hosts { t.text } else { t.text_dim }, 14.5),
                                lang.pick("Hosts", "主机"),
                                tab == SettingsTab::Hosts,
                                t,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_open = Some(SettingsTab::Hosts);
                                    this.language_dropdown_open = false;
                                    this.add_host_popup = None;
                                    this.recording_shortcut = None;
                                    this.shortcut_conflict = None;
                                    cx.notify();
                                }),
                            ))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .id("settings-close")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .text_size(px(12.0))
                                    .text_color(rgb(t.text_dim))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)).text_color(rgb(t.text)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.settings_open = None;
                                        this.add_host_popup = None;
                                        this.editing_host_id = None;
                                        this.host_form = None;
                                        cx.notify();
                                    }))
                                    .child(lang.pick("Done", "完成")),
                            ),
                    )
                    // Right settings body
                    .child(content)
                    // Floating "+ Add ▾" popup menu (Manual Add + Discover Remotes + Quick Actions)
                    .when_some(self.add_host_popup, |el, popup_tab| {
                        el.child(self.render_add_host_popup(
                            popup_tab,
                            show_add_local_herdr,
                            first_online_rex_host,
                            cx,
                        ))
                    }),
            )
    }

    /// Reusable host editor form (used both for inline Edit Host and inside the "+ Add ▾" popup),
    /// backed by full cursor/selection/IME `TextInputView` fields and line-by-line multi-hop jump rows.
    pub(super) fn render_host_form_fields(&self, is_edit: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let add_backend = self.add_host_backend;
        let Some(ref form) = self.host_form else {
            return div().into_any_element();
        };
        let label_inp = form.label.clone();
        let addr_inp = form.address.clone();
        let backup_inp = form.backup_address.clone();
        let pw_inp = form.password.clone();
        let hops: Vec<(usize, u64, Entity<TextInputView>, Entity<TextInputView>)> = form
            .hops
            .iter()
            .enumerate()
            .map(|(idx, r)| (idx, r.id, r.host.clone(), r.password.clone()))
            .collect();

        div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            // Backend protocol toggle
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_dim))
                            .child(lang.pick("Backend", "后端类型")),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(3.0))
                            .p(px(2.0))
                            .rounded(px(8.0))
                            .bg(rgb(t.pane_bg))
                            .border_1()
                            .border_color(rgb(t.border_subtle))
                            .children(
                                [
                                    (HostBackend::Rex, "Rex"),
                                    (HostBackend::HerdrCore, "herdr-core"),
                                ]
                                .into_iter()
                                .map(|(bk, lbl)| {
                                    let active = add_backend == bk;
                                    div()
                                        .id(SharedString::from(format!("form-bk-{is_edit}-{lbl}")))
                                        .px(px(9.0))
                                        .py(px(3.0))
                                        .rounded(px(6.0))
                                        .bg(rgb(if active { t.sidebar_active } else { t.pane_bg }))
                                        .text_size(px(11.0))
                                        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                        .text_color(rgb(if active { t.text } else { t.text_dim }))
                                        .cursor_pointer()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.add_host_backend = bk;
                                            this.add_host_error = None;
                                            if let Some(ref f) = this.host_form {
                                                let lang = this.lang();
                                                let ph: SharedString = if bk == HostBackend::HerdrCore {
                                                    lang.pick("ssh://user@host, alias, or local://", "ssh://user@host、SSH 别名或 local://").into()
                                                } else {
                                                    lang.pick("ssh://user@host, Tailscale, HTTP, or local://", "ssh://user@host、Tailscale、HTTP 或 local://").into()
                                                };
                                                let b_ph: SharedString = if bk == HostBackend::HerdrCore {
                                                    lang.pick(
                                                        "Backup connection (optional, e.g. ssh://user@tailscale-host)",
                                                        "备用连接（可选，如 ssh://user@tailscale-host）",
                                                    ).into()
                                                } else {
                                                    lang.pick(
                                                        "Backup connection (optional, e.g. Tailscale https:// or ssh://)",
                                                        "备用连接（可选，如 Tailscale https:// 或 ssh://）",
                                                    ).into()
                                                };
                                                f.address.update(cx, |inp, cx| {
                                                    inp.placeholder = ph;
                                                    cx.notify();
                                                });
                                                f.backup_address.update(cx, |inp, cx| {
                                                    inp.placeholder = b_ph;
                                                    cx.notify();
                                                });
                                            }
                                            cx.notify();
                                        }))
                                        .child(lbl)
                                }),
                            ),
                    ),
            )
            // Name / Label input
            .child(label_inp)
            // Address / URL input
            .child(addr_inp)
            // Optional Backup / Failover URL input
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(backup_inp)
                    .child(
                        div()
                            .px(px(2.0))
                            .text_size(px(10.0))
                            .text_color(rgb(t.text_faint))
                            .child(lang.pick(
                                "Auto-failover when primary is unreachable (e.g. Tailscale backup for LAN SSH)",
                                "主连接不可达时自动切换（例如为局域网 SSH 配置 Tailscale 备用地址）",
                            )),
                    ),
            )
            // Target SSH Password input
            .child(pw_inp)
            // Line-by-line Multi-hop SSH Jump section (with optional per-hop password)
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(8.0))
                    .bg(rgba((t.sidebar_hover << 8) | if t.dark { 0x45 } else { 0x55 }))
                    .border_1()
                    .border_color(rgb(t.border_subtle))
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "SSH Jump Hops (multi-hop)",
                                        "SSH 跳板机（支持多级与逐级密码）",
                                    )),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("form-add-hop-{is_edit}")))
                                    .px(px(8.0))
                                    .py(px(2.5))
                                    .rounded(px(6.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.accent))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.add_jump_hop_row(w, cx);
                                    }))
                                    .child(lang.pick("+ Add Hop", "+ 添加跳板")),
                            ),
                    )
                    .when(hops.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(rgb(t.text_faint))
                                .child(lang.pick(
                                    "Direct connection — click \"+ Add Hop\" to chain bastion hosts",
                                    "直连目标主机 — 点击「+ 添加跳板」按顺序添加一级或多级跳板机",
                                )),
                        )
                    })
                    .children(hops.into_iter().map(|(idx, row_id, host_inp, pw_inp)| {
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(18.0))
                                    .h(px(18.0))
                                    .flex_shrink_0()
                                    .rounded(px(99.0))
                                    .bg(rgba(t.accent_soft))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.accent))
                                    .child(format!("{}", idx + 1)),
                            )
                            .child(div().flex_1().min_w(px(0.0)).child(host_inp))
                            .child(div().w(px(148.0)).flex_shrink_0().child(pw_inp))
                            .child(
                                div()
                                    .id(SharedString::from(format!("hop-rm-{is_edit}-{row_id}")))
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .flex_shrink_0()
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(lang.pick("Remove Hop", "移除跳板"), None, t))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_jump_hop_row(row_id, cx);
                                    }))
                                    .child(icon_close(t.text_dim, 12.0)),
                            )
                    })),
            )
            .when_some(self.add_host_error.clone(), |el, err| {
                el.child(div().w_full().text_size(px(11.0)).text_color(rgb(t.error)).child(err))
            })
            // Cancel & Save / Add buttons
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id(SharedString::from(format!("form-cancel-{is_edit}")))
                            .h(px(28.0))
                            .px(px(11.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.sidebar_hover))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .text_color(rgb(t.text_dim))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.cancel_host_form(cx);
                            }))
                            .child(lang.pick("Cancel", "取消")),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("form-submit-{is_edit}")))
                            .h(px(28.0))
                            .px(px(14.0))
                            .rounded(px(7.0))
                            .bg(rgb(t.accent))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(0xFFFFFF))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit_add_host(cx)))
                            .child(if is_edit {
                                lang.pick("Save", "保存")
                            } else {
                                lang.pick("Add Host", "添加主机")
                            }),
                    ),
            )
            .into_any_element()
    }

    /// Floating "+ Add ▾" popup menu inside Settings -> Hosts (Manual Add + Quick Actions + Discover Remotes).
    pub(super) fn render_add_host_popup(
        &self,
        popup_tab: AddHostPopupTab,
        show_add_local_herdr: bool,
        first_online_rex_host: Option<String>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.theme;
        let lang = self.lang();
        let snaps = self.snapshots.clone();
        let discovered = self.backend.discovered_remotes();
        let discovering = self.backend.is_discovering();

        div()
            .id("add-host-popup-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .bg(rgba(0x00000044))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.add_host_popup = None;
                    this.host_form = None;
                    this.add_host_error = None;
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(46.0))
                    .right(px(18.0))
                    .w(px(476.0))
                    .max_h(px(456.0))
                    .rounded(px(12.0))
                    .bg(rgb(t.sidebar_bg))
                    .border_1()
                    .border_color(rgb(t.border))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    // Popup header tabs: Manual Add | Discover Remotes
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(12.0))
                            .py(px(10.0))
                            .border_b_1()
                            .border_color(rgb(t.border_subtle))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.0))
                                    .p(px(2.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.pane_bg))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .child(
                                        div()
                                            .id("popup-tab-manual")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Manual {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Manual {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_add_host_popup(AddHostPopupTab::Manual, None, w, cx);
                                            }))
                                            .child(lang.pick("Manual Add", "手动添加")),
                                    )
                                    .child(
                                        div()
                                            .id("popup-tab-discover")
                                            .px(px(10.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .bg(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.sidebar_active
                                            } else {
                                                t.pane_bg
                                            }))
                                            .text_size(px(11.5))
                                            .font_weight(if popup_tab == AddHostPopupTab::Discover {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(rgb(if popup_tab == AddHostPopupTab::Discover {
                                                t.text
                                            } else {
                                                t.text_dim
                                            }))
                                            .cursor_pointer()
                                            .on_click(cx.listener(|this, _, w, cx| {
                                                this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                            }))
                                            .child(lang.pick("Discover Remotes", "发现远端")),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-close")
                                    .w(px(24.0))
                                    .h(px(24.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                    .tooltip(hover_tooltip(lang.pick("Close", "关闭"), Some("Esc".into()), t))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.add_host_popup = None;
                                        this.host_form = None;
                                        this.add_host_error = None;
                                        cx.notify();
                                    }))
                                    .child(icon_close(t.text_dim, 13.0)),
                            ),
                    )
                    // Popup body
                    .child(match popup_tab {
                        AddHostPopupTab::Manual => div()
                            .id("popup-manual-scroll")
                            .flex_1()
                            .min_h(px(0.0))
                            .max_h(px(400.0))
                            .overflow_y_scroll()
                            .overflow_x_hidden()
                            .p(px(14.0))
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            // Quick add chips (Local herdr-core / Sync rex hosts)
                            .when(show_add_local_herdr || first_online_rex_host.is_some(), |el| {
                                el.child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(6.0))
                                        .when(show_add_local_herdr, |e| {
                                            e.child(
                                                div()
                                                    .id("popup-add-local-herdr")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.config.dismissed_local_herdr_core = false;
                                                        this.backend.send(HostCommand::AddHost {
                                                            config: HostConfig::local_herdr_core(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("+ Local herdr-core", "+ 本地 herdr-core")),
                                            )
                                        })
                                        .when_some(first_online_rex_host, |e, hid| {
                                            e.child(
                                                div()
                                                    .id("popup-sync-rex")
                                                    .px(px(9.0))
                                                    .py(px(4.5))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(t.pane_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .text_size(px(11.5))
                                                    .text_color(rgb(t.accent))
                                                    .cursor_pointer()
                                                    .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.backend.send(HostCommand::ImportHosts {
                                                            from_host_id: hid.clone(),
                                                        });
                                                        this.add_host_popup = None;
                                                        cx.notify();
                                                    }))
                                                    .child(lang.pick("Sync rex hosts", "同步 rex hosts")),
                                            )
                                        }),
                                )
                            })
                            .child(self.render_host_form_fields(false, cx))
                            .into_any_element(),
                        AddHostPopupTab::Discover => div()
                            .flex_1()
                            .min_h(px(220.0))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .px(px(12.0))
                                    .py(px(8.0))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(rgb(t.text_dim))
                                            .child(if discovering {
                                                lang.pick("Scanning remote hosts & ~/.ssh/config…", "正在扫描远端主机与 ~/.ssh/config…").to_string()
                                            } else {
                                                format!(
                                                    "{} ({})",
                                                    lang.pick("Discovered Remotes", "发现的远端主机"),
                                                    discovered.len()
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .id("popup-disc-refresh")
                                            .w(px(24.0))
                                            .h(px(24.0))
                                            .rounded(px(6.0))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(rgb(t.sidebar_hover)))
                                            .tooltip(hover_tooltip(lang.pick("Rescan All", "重新扫描"), None, t))
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.backend.send(HostCommand::DiscoverRemotes {
                                                    from_host_id: None,
                                                });
                                            }))
                                            .child(icon_refresh(t.text_dim, 13.0)),
                                    ),
                            )
                            .child(
                                div()
                                    .id("popup-discover-scroll")
                                    .flex_1()
                                    .max_h(px(330.0))
                                    .overflow_y_scroll()
                                    .overflow_x_hidden()
                                    .px(px(10.0))
                                    .pb(px(10.0))
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .when(discovered.is_empty() && !discovering, |el| {
                                        el.child(
                                            div()
                                                .py(px(28.0))
                                                .flex()
                                                .justify_center()
                                                .text_size(px(12.0))
                                                .text_color(rgb(t.text_faint))
                                                .child(lang.pick("No remotes discovered", "未发现可添加的远端主机")),
                                        )
                                    })
                                    .children(discovered.into_iter().map(|rem| {
                                        let already_rex = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::Rex
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_hc = snaps.iter().any(|h| {
                                            h.config.backend == HostBackend::HerdrCore
                                                && h.config.url.eq_ignore_ascii_case(&rem.url)
                                                && h.config.jump_host == rem.jump_host
                                        });
                                        let already_default = if rem.backend == HostBackend::HerdrCore {
                                            already_hc
                                        } else {
                                            already_rex
                                        };
                                        let rem_rex = rem.clone();
                                        let rem_hc = rem.clone();
                                        let rem_single = rem.clone();
                                        let id_base = rem.id.clone();

                                        div()
                                            .w_full()
                                            .min_w(px(0.0))
                                            .px(px(10.0))
                                            .py(px(7.0))
                                            .rounded(px(8.0))
                                            .bg(rgb(t.pane_bg))
                                            .border_1()
                                            .border_color(rgb(t.border_subtle))
                                            .flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w(px(0.0))
                                                    .overflow_hidden()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(1.5))
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .min_w(px(0.0))
                                                            .flex()
                                                            .items_center()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .text_size(px(12.0))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(rgb(t.text))
                                                                    .truncate()
                                                                    .child(rem.label.clone()),
                                                            )
                                                            .when_some(rem.jump_host.clone(), |e, j| {
                                                                e.child(
                                                                    div()
                                                                        .flex_shrink_0()
                                                                        .max_w(px(110.0))
                                                                        .px(px(5.0))
                                                                        .py(px(0.5))
                                                                        .rounded(px(4.0))
                                                                        .bg(rgba(t.accent_soft))
                                                                        .text_size(px(9.5))
                                                                        .text_color(rgb(t.accent))
                                                                        .truncate()
                                                                        .child(format!("via {j}")),
                                                                )
                                                            }),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(t.text_dim))
                                                            .truncate()
                                                            .child(format!("{} · {}", rem.url, rem.source_label)),
                                                    ),
                                            )
                                            .child(if rem.supports_both_backends {
                                                div()
                                                    .flex_shrink_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-rex-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_rex { t.text_faint } else { t.text }))
                                                            .when(!already_rex, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_rex, Some(HostBackend::Rex), cx);
                                                                    }))
                                                            })
                                                            .child(if already_rex { "Rex ✓" } else { "+ Rex" }),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(SharedString::from(format!("disc-hc-{id_base}")))
                                                            .px(px(7.0))
                                                            .py(px(3.0))
                                                            .rounded(px(6.0))
                                                            .bg(rgb(t.sidebar_hover))
                                                            .text_size(px(10.5))
                                                            .text_color(rgb(if already_hc { t.text_faint } else { t.accent }))
                                                            .when(!already_hc, |e| {
                                                                e.cursor_pointer()
                                                                    .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                        this.add_discovered_remote(&rem_hc, Some(HostBackend::HerdrCore), cx);
                                                                    }))
                                                            })
                                                            .child(if already_hc { "hc ✓" } else { "+ hc" }),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                div()
                                                    .id(SharedString::from(format!("disc-add-{id_base}")))
                                                    .flex_shrink_0()
                                                    .px(px(9.0))
                                                    .py(px(3.0))
                                                    .rounded(px(6.0))
                                                    .bg(rgb(t.sidebar_hover))
                                                    .text_size(px(11.0))
                                                    .text_color(rgb(if already_default { t.text_faint } else { t.accent }))
                                                    .when(!already_default, |e| {
                                                        e.cursor_pointer()
                                                            .hover(move |s| s.bg(rgb(t.accent)).text_color(rgb(0xFFFFFF)))
                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                this.add_discovered_remote(&rem_single, None, cx);
                                                            }))
                                                    })
                                                    .child(if already_default {
                                                        lang.pick("Added ✓", "已添加 ✓")
                                                    } else {
                                                        lang.pick("+ Add", "+ 添加")
                                                    })
                                                    .into_any_element()
                                            })
                                    })),
                            )
                            .into_any_element(),
                    }),
            )
    }
}

pub(super) fn settings_nav_item(
    id: &'static str,
    icon: impl IntoElement,
    label: &'static str,
    active: bool,
    t: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(7.0))
        .rounded(px(9.0))
        .when(active, |el| el.bg(rgb(t.sidebar_active)))
        .when(!active, |el| el.hover(move |s| s.bg(rgb(t.sidebar_hover))))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(12.5))
        .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
        .text_color(rgb(if active { t.text } else { t.text_dim }))
        .cursor_pointer()
        .on_click(on_click)
        .child(
            div()
                .w(px(16.0))
                .h(px(16.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon),
        )
        .child(label)
}
