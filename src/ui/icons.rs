use gpui::{div, px, rgb, IntoElement, ParentElement, Styled};

/// Crisp geometric icons drawn directly with GPUI primitives — zero missing Unicode glyphs on macOS or Windows.

pub fn icon_sidebar(color: u32) -> impl IntoElement {
    div()
        .w(px(14.0))
        .h(px(11.0))
        .rounded(px(2.5))
        .border_1()
        .border_color(rgb(color))
        .flex()
        .flex_row()
        .child(
            div()
                .w(px(4.5))
                .h_full()
                .border_r_1()
                .border_color(rgb(color)),
        )
}

pub fn icon_split_right(color: u32) -> impl IntoElement {
    div()
        .w(px(13.0))
        .h(px(11.0))
        .rounded(px(2.5))
        .border_1()
        .border_color(rgb(color))
        .flex()
        .items_center()
        .justify_center()
        .child(div().w(px(1.0)).h_full().bg(rgb(color)))
}

pub fn icon_split_down(color: u32) -> impl IntoElement {
    div()
        .w(px(13.0))
        .h(px(11.0))
        .rounded(px(2.5))
        .border_1()
        .border_color(rgb(color))
        .flex()
        .items_center()
        .justify_center()
        .child(div().h(px(1.0)).w_full().bg(rgb(color)))
}

/// Maximize (expand corners) / Restore (stacked squares) geometric icon.
pub fn icon_zoom(zoomed: bool, color: u32) -> impl IntoElement {
    if zoomed {
        // Restore: two overlapping mini-squares
        div()
            .relative()
            .w(px(12.0))
            .h(px(12.0))
            .child(
                div()
                    .absolute()
                    .top(px(0.5))
                    .right(px(0.5))
                    .w(px(7.5))
                    .h(px(7.5))
                    .rounded(px(1.5))
                    .border_1()
                    .border_color(rgb(color)),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(0.5))
                    .left(px(0.5))
                    .w(px(7.5))
                    .h(px(7.5))
                    .rounded(px(1.5))
                    .border_1()
                    .border_color(rgb(color)),
            )
    } else {
        // Maximize: crisp 4-corner expand brackets
        div()
            .relative()
            .w(px(11.0))
            .h(px(11.0))
            // Top-right corner
            .child(
                div()
                    .absolute()
                    .top(px(0.5))
                    .right(px(0.5))
                    .w(px(4.5))
                    .h(px(4.5))
                    .border_t_1()
                    .border_r_1()
                    .border_color(rgb(color)),
            )
            // Bottom-left corner
            .child(
                div()
                    .absolute()
                    .bottom(px(0.5))
                    .left(px(0.5))
                    .w(px(4.5))
                    .h(px(4.5))
                    .border_b_1()
                    .border_l_1()
                    .border_color(rgb(color)),
            )
    }
}
