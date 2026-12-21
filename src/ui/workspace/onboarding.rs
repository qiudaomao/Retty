use super::*;

impl WorkspaceView {
    pub(super) fn refresh_local_probe(&mut self, reconnect_offline: bool, cx: &mut Context<Self>) {
        if reconnect_offline {
            self.onboarding_feedback = None;
            for h in self.snapshots.iter() {
                if !matches!(h.status, ConnStatus::Online) {
                    self.backend.send(HostCommand::Reconnect {
                        host_id: h.config.id.clone(),
                    });
                }
            }
        }
        cx.spawn(async move |this, cx| {
            let (probe, hc_running) = cx
                .background_executor()
                .spawn(async move { (probe_local_daemons(), local_herdr_available()) })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.local_probe = probe;
                if reconnect_offline
                    && hc_running
                    && !v
                        .snapshots
                        .iter()
                        .any(|h| h.config.is_local_herdr_core())
                {
                    v.backend.send(HostCommand::AddHost {
                        config: HostConfig::local_herdr_core(),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn start_local_daemon(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        if self.onboarding_starting.is_some() {
            return;
        }
        let bin = match kind {
            "rex" => self.local_probe.rex_bin.clone(),
            "herdr-core" => self.local_probe.herdr_core_bin.clone(),
            _ => None,
        };
        let Some(bin) = bin else {
            return;
        };
        self.onboarding_starting = Some(kind);
        self.onboarding_feedback = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match kind {
                        "rex" => start_local_rex(&bin),
                        _ => start_local_herdr_core(&bin),
                    }
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.onboarding_starting = None;
                match res {
                    Ok(msg) => {
                        v.onboarding_feedback = Some((false, msg));
                        if kind == "rex" {
                            if let Some(local_rex) =
                                v.snapshots.iter().find(|h| h.config.is_local_rex())
                            {
                                v.backend.send(HostCommand::Reconnect {
                                    host_id: local_rex.config.id.clone(),
                                });
                            } else {
                                v.backend.send(HostCommand::AddHost {
                                    config: HostConfig::local_default(),
                                });
                            }
                        } else if let Some(local_hc) =
                            v.snapshots.iter().find(|h| h.config.is_local_herdr_core())
                        {
                            v.backend.send(HostCommand::Reconnect {
                                host_id: local_hc.config.id.clone(),
                            });
                        } else {
                            v.backend.send(HostCommand::AddHost {
                                config: HostConfig::local_herdr_core(),
                            });
                        }
                    }
                    Err(err) => {
                        v.onboarding_feedback = Some((true, err));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn copy_onboarding_command(&mut self, key: &'static str, cmd: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(cmd.to_string()));
        self.onboarding_copied = Some(key);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_secs(2))
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.onboarding_copied == Some(key) {
                    v.onboarding_copied = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn render_empty_workspace(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = self.theme;
        let lang = self.lang();
        let any_connecting = self
            .snapshots
            .iter()
            .any(|h| matches!(h.status, ConnStatus::Connecting));
        let online_host = self
            .snapshots
            .iter()
            .find(|h| matches!(h.status, ConnStatus::Online))
            .cloned();

        // 1. Online host exists, just no session yet -> crisp quick-start card.
        if let Some(host) = online_host {
            let hid = host.config.id.clone();
            let host_label = host.config.label.clone();
            return div()
                .size_full()
                .rounded(px(PANE_CORNER_RADIUS))
                .bg(rgb(t.pane_bg))
                .border_1()
                .border_color(rgb(t.border_subtle))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .p(px(24.0))
                .child(retty_dino_icon(40.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child(lang.pick("No active sessions", "当前没有活跃会话")),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text_dim))
                        .child(format!(
                            "{} · {}",
                            host_label,
                            lang.pick("Create a session to get started", "新建一个会话即可开始")
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .mt(px(4.0))
                        .child(
                            div()
                                .id("empty-new-session-btn")
                                .px(px(14.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(t.accent))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xFFFFFF))
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.9))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pending_focus_new_session = Some(hid.clone());
                                    let shell = this.default_shell_for_host(&hid);
                                    this.backend.send(HostCommand::NewSession {
                                        host_id: hid.clone(),
                                        label: None,
                                        shell,
                                    });
                                    cx.notify();
                                }))
                                .child(lang.pick("+ New Session", "+ 新建会话")),
                        )
                        .child(
                            div()
                                .id("empty-add-host-btn")
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(8.0))
                                .bg(rgb(t.sidebar_hover))
                                .border_1()
                                .border_color(rgb(t.border_subtle))
                                .text_size(px(12.5))
                                .text_color(rgb(t.text))
                                .cursor_pointer()
                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                .on_click(cx.listener(|this, _, w, cx| {
                                    this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                }))
                                .child(lang.pick("Add Remote Host", "添加远程主机")),
                        ),
                )
                .into_any_element();
        }

        // 2. Startup grace period or still connecting -> quiet connecting state (no setup flash).
        if !self.onboarding_grace_done || any_connecting {
            return div()
                .size_full()
                .rounded(px(PANE_CORNER_RADIUS))
                .bg(rgb(t.pane_bg))
                .border_1()
                .border_color(rgb(t.border_subtle))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .child(retty_dino_icon(38.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.text))
                        .child("Retty"),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(rgb(t.text_dim))
                        .child(lang.pick("Connecting…", "正在连接…")),
                )
                .into_any_element();
        }

        // 3. No host online after initial probe -> friendly, non-forcing onboarding guide.
        let rex_installed = self.local_probe.rex_bin.is_some();
        let hc_installed = self.local_probe.herdr_core_bin.is_some();
        let starting_rex = self.onboarding_starting == Some("rex");
        let starting_hc = self.onboarding_starting == Some("herdr-core");
        let copied_rex = self.onboarding_copied == Some("rex");
        let copied_hc = self.onboarding_copied == Some("herdr-core");
        let rex_cmd = rex_install_command();
        let hc_cmd = herdr_core_install_command();
        let card_bg = t.sidebar_bg;
        let cmd_bg = if t.dark { 0x16181D } else { 0xF1F3F6 };

        div()
            .id("onboarding-scroll")
            .size_full()
            .rounded(px(PANE_CORNER_RADIUS))
            .bg(rgb(t.pane_bg))
            .border_1()
            .border_color(rgb(t.border_subtle))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(28.0))
            .child(
                div()
                    .w_full()
                    .max_w(px(640.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(16.0))
                    // Header
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(8.0))
                            .child(retty_dino_icon(44.0))
                            .child(
                                div()
                                    .text_size(px(19.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text))
                                    .child(lang.pick("Welcome to Retty", "欢迎使用 Retty")),
                            )
                            .child(
                                div()
                                    .max_w(px(520.0))
                                    .text_center()
                                    .text_size(px(12.5))
                                    .line_height(px(18.5))
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Retty is a pure client — a local server is optional. Connect straight to a remote server over SSH, or enable a local server below for local terminals.",
                                        "Retty 是纯客户端，本机不强制安装服务端。你可以直接通过 SSH 连接远程主机；如需在本机开终端，再按需启用以下任一本地服务端。",
                                    )),
                            ),
                    )
                    // Primary CTA row: remote SSH first + Re-check
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .id("onboarding-add-remote")
                                    .px(px(15.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.accent))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xFFFFFF))
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.open_add_host_popup(AddHostPopupTab::Discover, None, w, cx);
                                    }))
                                    .child(lang.pick("+ Connect Remote SSH Host", "+ 连接远程 SSH 主机")),
                            )
                            .child(
                                div()
                                    .id("onboarding-recheck")
                                    .px(px(13.0))
                                    .py(px(8.0))
                                    .rounded(px(8.0))
                                    .bg(rgb(t.sidebar_hover))
                                    .border_1()
                                    .border_color(rgb(t.border_subtle))
                                    .text_size(px(12.5))
                                    .text_color(rgb(t.text))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.refresh_local_probe(true, cx);
                                    }))
                                    .child(lang.pick("Re-check", "重新检测")),
                            ),
                    )
                    // Section divider for optional local servers
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .gap(px(10.0))
                            .mt(px(4.0))
                            .child(div().flex_1().h(px(1.0)).bg(rgb(t.border_subtle)))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.text_dim))
                                    .child(lang.pick(
                                        "Optional · Local Server (for local terminals)",
                                        "可选 · 本地服务端（仅本机终端需要）",
                                    )),
                            )
                            .child(div().flex_1().h(px(1.0)).bg(rgb(t.border_subtle))),
                    )
                    // Side-by-side Rex Server & herdr-core setup cards
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(12.0))
                            // Card 1: Rex Server
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .p(px(14.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(card_bg))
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
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(program_badge("rex", &t))
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .child("Rex Server"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgba(if rex_installed {
                                                        (t.blocked << 8) | 0x24
                                                    } else {
                                                        (t.text_dim << 8) | 0x1E
                                                    }))
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(if rex_installed {
                                                        t.blocked
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .child(if rex_installed {
                                                        lang.pick("Installed · Stopped", "已安装 · 未启动")
                                                    } else {
                                                        lang.pick("Recommended", "推荐")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(16.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Full-featured local & remote terminal server with native splits, floating panes, and sync.",
                                                "完整原生服务端，支持分屏、悬浮窗格、多机同步与主题透传。",
                                            )),
                                    )
                                    .when(rex_installed, |el| {
                                        el.child(
                                            div()
                                                .id("onboarding-start-rex")
                                                .w_full()
                                                .py(px(7.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(t.accent))
                                                .text_center()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(0xFFFFFF))
                                                .cursor_pointer()
                                                .hover(|s| s.opacity(0.9))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_local_daemon("rex", cx);
                                                }))
                                                .child(if starting_rex {
                                                    lang.pick("Starting Rex Server…", "正在启动 Rex Server…")
                                                } else {
                                                    lang.pick("Start Local Rex Server", "一键启动本地 Rex Server")
                                                }),
                                        )
                                    })
                                    .when(!rex_installed, |el| {
                                        el.child(
                                            div()
                                                .w_full()
                                                .p(px(8.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(cmd_bg))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .flex()
                                                .flex_col()
                                                .gap(px(6.0))
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_family(self.config.font_family.clone())
                                                        .text_color(rgb(t.text))
                                                        .child(rex_cmd),
                                                )
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .justify_between()
                                                        .gap(px(6.0))
                                                        .child(
                                                            div()
                                                                .id("onboarding-rex-docs")
                                                                .text_size(px(11.0))
                                                                .text_color(rgb(t.accent))
                                                                .cursor_pointer()
                                                                .hover(|s| s.underline())
                                                                .on_click(|_, _, cx| {
                                                                    cx.open_url(
                                                                        retty_core::state::host::REX_INSTALL_GUIDE_URL,
                                                                    );
                                                                })
                                                                .child(lang.pick("Official Guide ↗", "官网指南 ↗")),
                                                        )
                                                        .child(
                                                            div()
                                                                .id("onboarding-copy-rex")
                                                                .px(px(8.0))
                                                                .py(px(3.0))
                                                                .rounded(px(5.0))
                                                                .bg(rgb(t.sidebar_hover))
                                                                .text_size(px(11.0))
                                                                .text_color(rgb(if copied_rex {
                                                                    t.online
                                                                } else {
                                                                    t.text
                                                                }))
                                                                .cursor_pointer()
                                                                .hover(move |s| {
                                                                    s.bg(rgb(t.sidebar_active))
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, _, cx| {
                                                                        this.copy_onboarding_command(
                                                                            "rex", rex_cmd, cx,
                                                                        );
                                                                    },
                                                                ))
                                                                .child(if copied_rex {
                                                                    lang.pick("Copied ✓", "已复制 ✓")
                                                                } else {
                                                                    lang.pick("Copy Command", "复制安装命令")
                                                                }),
                                                        ),
                                                ),
                                        )
                                    }),
                            )
                            // Card 2: herdr-core
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .p(px(14.0))
                                    .rounded(px(10.0))
                                    .bg(rgb(card_bg))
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
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_center()
                                                    .gap(px(7.0))
                                                    .child(
                                                        div()
                                                            .w(px(19.0))
                                                            .h(px(19.0))
                                                            .rounded(px(5.0))
                                                            .bg(rgba((t.accent << 8) | 0x28))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .text_size(px(9.5))
                                                            .font_weight(FontWeight::BOLD)
                                                            .text_color(rgb(t.accent))
                                                            .child("hc"),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_size(px(13.0))
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .text_color(rgb(t.text))
                                                            .child("herdr-core"),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(2.0))
                                                    .rounded(px(999.0))
                                                    .bg(rgba(if hc_installed {
                                                        (t.blocked << 8) | 0x24
                                                    } else {
                                                        (t.text_dim << 8) | 0x1E
                                                    }))
                                                    .text_size(px(10.5))
                                                    .text_color(rgb(if hc_installed {
                                                        t.blocked
                                                    } else {
                                                        t.text_dim
                                                    }))
                                                    .child(if hc_installed {
                                                        lang.pick("Installed · Stopped", "已安装 · 未启动")
                                                    } else if hc_cmd.is_none() {
                                                        lang.pick("Linux / macOS / WSL", "Linux / macOS / WSL")
                                                    } else {
                                                        lang.pick("Alternative", "轻量可选")
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .line_height(px(16.0))
                                            .text_color(rgb(t.text_dim))
                                            .child(lang.pick(
                                                "Lightweight persistent agent runtime compatible with Herdr / Sheprd workflows.",
                                                "轻量持久化 Agent 终端运行时，兼容 Herdr / Sheprd 生态。",
                                            )),
                                    )
                                    .when(hc_installed, |el| {
                                        el.child(
                                            div()
                                                .id("onboarding-start-hc")
                                                .w_full()
                                                .py(px(7.0))
                                                .rounded(px(7.0))
                                                .bg(rgb(t.sidebar_hover))
                                                .border_1()
                                                .border_color(rgb(t.border_subtle))
                                                .text_center()
                                                .text_size(px(12.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(rgb(t.text))
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(rgb(t.sidebar_active)))
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    this.start_local_daemon("herdr-core", cx);
                                                }))
                                                .child(if starting_hc {
                                                    lang.pick("Starting herdr-core…", "正在启动 herdr-core…")
                                                } else {
                                                    lang.pick("Start Local herdr-core", "一键启动本地 herdr-core")
                                                }),
                                        )
                                    })
                                    .when(!hc_installed, |el| {
                                        if let Some(cmd) = hc_cmd {
                                            el.child(
                                                div()
                                                    .w_full()
                                                    .p(px(8.0))
                                                    .rounded(px(7.0))
                                                    .bg(rgb(cmd_bg))
                                                    .border_1()
                                                    .border_color(rgb(t.border_subtle))
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(6.0))
                                                    .child(
                                                        div()
                                                            .text_size(px(11.0))
                                                            .font_family(self.config.font_family.clone())
                                                            .text_color(rgb(t.text))
                                                            .child(cmd),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex()
                                                            .items_center()
                                                            .justify_between()
                                                            .gap(px(6.0))
                                                            .child(
                                                                div()
                                                                    .id("onboarding-hc-docs")
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(t.accent))
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.underline())
                                                                    .on_click(|_, _, cx| {
                                                                        cx.open_url(
                                                                            retty_core::state::host::HERDR_CORE_INSTALL_GUIDE_URL,
                                                                        );
                                                                    })
                                                                    .child(lang.pick("Official Guide ↗", "官网指南 ↗")),
                                                            )
                                                            .child(
                                                                div()
                                                                    .id("onboarding-copy-hc")
                                                                    .px(px(8.0))
                                                                    .py(px(3.0))
                                                                    .rounded(px(5.0))
                                                                    .bg(rgb(t.sidebar_hover))
                                                                    .text_size(px(11.0))
                                                                    .text_color(rgb(if copied_hc {
                                                                        t.online
                                                                    } else {
                                                                        t.text
                                                                    }))
                                                                    .cursor_pointer()
                                                                    .hover(move |s| {
                                                                        s.bg(rgb(t.sidebar_active))
                                                                    })
                                                                    .on_click(cx.listener(
                                                                        move |this, _, _, cx| {
                                                                            this.copy_onboarding_command(
                                                                                "herdr-core", cmd, cx,
                                                                            );
                                                                        },
                                                                    ))
                                                                    .child(if copied_hc {
                                                                        lang.pick("Copied ✓", "已复制 ✓")
                                                                    } else {
                                                                        lang.pick("Copy Command", "复制安装命令")
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                        } else {
                                            el.child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .line_height(px(16.0))
                                                    .text_color(rgb(t.text_dim))
                                                    .child(lang.pick(
                                                        "Runs natively on Linux / macOS / WSL. Use “Connect Remote SSH Host” above to attach.",
                                                        "原生运行于 Linux / macOS / WSL，可直接通过上方“连接远程 SSH 主机”接入。",
                                                    )),
                                            )
                                        }
                                    }),
                            ),
                    )
                    // Optional status / error feedback line
                    .when_some(self.onboarding_feedback.clone(), |el, (is_err, msg)| {
                        el.child(
                            div()
                                .w_full()
                                .px(px(12.0))
                                .py(px(7.0))
                                .rounded(px(7.0))
                                .bg(rgba(if is_err {
                                    (t.error << 8) | 0x1E
                                } else {
                                    (t.online << 8) | 0x1E
                                }))
                                .text_size(px(11.5))
                                .text_color(rgb(if is_err { t.error } else { t.online }))
                                .child(msg),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_dim))
                            .opacity(0.8)
                            .child(lang.pick(
                                "Retty automatically detects newly started local servers every few seconds.",
                                "在外部终端安装并启动后，Retty 会在几秒内自动发现并接入，无需重启。",
                            )),
                    ),
            )
            .into_any_element()
    }
}
