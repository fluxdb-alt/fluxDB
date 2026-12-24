// 共享的 GitHub 风格 Markdown 渲染：知识库预览与内置 AI 对话共用同一套配色与排版。
//
// 样式按「明暗 × 正文字号」静态缓存，避免聊天列表重绘时为每条消息重复构造样式闭包。

use std::sync::OnceLock;

use gpui_kit::base::text::{TextView as MarkdownTextView, TextViewStyle as MarkdownTextViewStyle};

/// GitHub Markdown 预览配色：固定浅/深两套，不随应用主题的强调色漂移。
#[derive(Clone, Copy)]
struct GitHubMarkdownPalette {
    text: gpui::Hsla,
    muted: gpui::Hsla,
    link: gpui::Hsla,
    selection: gpui::Hsla,
    border: gpui::Hsla,
    code_bg: gpui::Hsla,
    inline_code_bg: gpui::Hsla,
    table_head_bg: gpui::Hsla,
}

fn github_markdown_palette(is_dark: bool) -> GitHubMarkdownPalette {
    if is_dark {
        GitHubMarkdownPalette {
            text: rgb(0xe6edf3).into(),
            muted: rgb(0x8d96a0).into(),
            link: rgb(0x4493f8).into(),
            // 选择层绘制在文字上方，必须半透明，否则会盖住选中文字。
            selection: gpui::Hsla::from(rgb(0x388bfd)).alpha(0.4),
            border: rgb(0x30363d).into(),
            code_bg: rgb(0x161b22).into(),
            inline_code_bg: rgb(0x343942).into(),
            table_head_bg: rgb(0x161b22).into(),
        }
    } else {
        GitHubMarkdownPalette {
            text: rgb(0x1f2328).into(),
            muted: rgb(0x656d76).into(),
            link: rgb(0x0969da).into(),
            selection: gpui::Hsla::from(rgb(0x54aeff)).alpha(0.4),
            border: rgb(0xd0d7de).into(),
            code_bg: rgb(0xf6f8fa).into(),
            inline_code_bg: rgb(0xeff1f3).into(),
            table_head_bg: rgb(0xf6f8fa).into(),
        }
    }
}

fn build_github_markdown_style(is_dark: bool, body_px: f32) -> MarkdownTextViewStyle {
    let palette = github_markdown_palette(is_dark);
    let heading_border = palette.border;
    // 标题尺寸以知识库 14px 正文为基准按比例缩放，AI 对话 12px 正文不会出现 28px 大标题。
    let scale = body_px / 14.;
    let code_block = gpui::StyleRefinement::default()
        .p(px(16.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border);
    let table = gpui::StyleRefinement::default().rounded(px(6.));
    let table_head = gpui::StyleRefinement::default()
        .bg(palette.table_head_bg)
        .text_color(palette.text)
        .font_weight(gpui::FontWeight::SEMIBOLD);
    let table_cell = gpui::StyleRefinement::default().px(px(12.)).py(px(6.));
    MarkdownTextViewStyle::default()
        .with_foreground(palette.text)
        .with_muted_foreground(palette.muted)
        .with_link(palette.link)
        .with_selection(palette.selection)
        .with_code_background(palette.code_bg)
        .with_border(palette.border)
        .with_paragraph_gap(ui_text_size(12. * scale))
        .with_heading(move |level| {
            let (size, line_height, rule) = match level {
                1 => (28., 36., true),
                2 => (21., 28., true),
                3 => (17.5, 25., false),
                4 => (14., 22., false),
                5 => (12.5, 20., false),
                _ => (12., 20., false),
            };
            let mut style = gpui::StyleRefinement::default()
                .text_size(ui_text_size(size * scale))
                .line_height(ui_text_size(line_height * scale))
                .font_weight(gpui::FontWeight::SEMIBOLD);
            if rule {
                style = style
                    .pb(px(6.))
                    .border_b_1()
                    .border_color(heading_border);
            }
            style
        })
        .with_code_block(code_block)
        .with_table(table)
        .with_table_head(table_head)
        .with_table_cell(table_cell)
        .with_inline_code(gpui::HighlightStyle {
            background_color: Some(palette.inline_code_bg),
            color: Some(palette.text),
            ..Default::default()
        })
        .with_dark(is_dark)
}

fn github_markdown_style(colors: UiColors, body_px: f32) -> MarkdownTextViewStyle {
    static LIGHT: [OnceLock<MarkdownTextViewStyle>; 2] = [OnceLock::new(), OnceLock::new()];
    static DARK: [OnceLock<MarkdownTextViewStyle>; 2] = [OnceLock::new(), OnceLock::new()];
    // 当前只有知识库 14px 与 AI 对话 12px 两档，按基准分桶缓存即可。
    let (index, canonical_px) = if body_px < 13. { (0, 12.) } else { (1, 14.) };
    let slot = if colors.is_dark {
        &DARK[index]
    } else {
        &LIGHT[index]
    };
    slot.get_or_init(|| build_github_markdown_style(colors.is_dark, canonical_px))
        .clone()
}

fn style_github_markdown_view(
    view: MarkdownTextView,
    colors: UiColors,
    body_px: f32,
    line_height_px: f32,
) -> MarkdownTextView {
    let palette = github_markdown_palette(colors.is_dark);
    view.style(github_markdown_style(colors, body_px))
        .selectable(true)
        .text_size(ui_text_size(body_px))
        .line_height(ui_text_size(line_height_px))
        .text_color(palette.text)
}

fn github_markdown_view(
    id: impl Into<gpui::ElementId>,
    source: impl Into<SharedString>,
    colors: UiColors,
    body_px: f32,
    line_height_px: f32,
) -> MarkdownTextView {
    style_github_markdown_view(
        MarkdownTextView::markdown(id, source),
        colors,
        body_px,
        line_height_px,
    )
}

#[cfg(test)]
mod github_markdown_tests {
    use super::*;

    #[test]
    fn markdown_selection_is_translucent() {
        for is_dark in [false, true] {
            let palette = github_markdown_palette(is_dark);
            assert!(
                palette.selection.a < 1.0,
                "selection layer paints above text, so it must stay translucent"
            );
        }
    }
}
