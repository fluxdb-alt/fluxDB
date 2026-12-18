// 主题配色的成对约束：组件按 `tokens.accent` 画悬停底色、按 `accent_foreground` 画悬停
// 文字。两者只改一半就会同色——ghost 按钮（MongoDB 查询面板的「添加条件」「条件构建」）
// 悬停时文字直接消失。
//
// 只读 `gpui_component::init` 装好的浅色主题，不走 `Theme::change`：切换主题会触发字体
// 解析与全窗口刷新，在无头用例里把测试进程卡在平台层。

mod theme_tests {
    use gpui::TestAppContext;
    use gpui_component::Theme as ComponentTheme;

    use crate::{apply_component_theme_colors, extend_component_i18n};

    /// 粗粒度亮度：sRGB 分量加权，只用来判断「亮底配暗字」还是反过来。
    fn luminance(color: gpui::Hsla) -> f32 {
        let rgba: gpui::Rgba = color.into();
        0.2126 * rgba.r + 0.7152 * rgba.g + 0.0722 * rgba.b
    }

    #[gpui::test]
    fn ghost_hover_pairs_accent_with_readable_foreground(cx: &mut TestAppContext) {
        let contrast = cx.update(|cx| {
            extend_component_i18n();
            gpui_component::init(cx);
            apply_component_theme_colors(gpui_component::ThemeMode::Light, cx);

            let theme = ComponentTheme::global(cx);
            (luminance(theme.tokens.accent.color) - luminance(theme.accent_foreground)).abs()
        });

        assert!(
            contrast > 0.4,
            "ghost 悬停文字与底色太接近（Δ={contrast:.2}），悬停会看不见"
        );
    }

    /// JSON 编辑态 token 色必须真的落到 `highlight_theme` 上，否则编辑器会用
    /// 默认 Zed 配色（string 绿、number 蓝），与查看态 `JsonEditorTheme` 错位。
    /// key 走 tree-sitter 的 `@property`，漏掉这个 capture 时 key 会退回默认前景色。
    #[gpui::test]
    fn json_highlight_theme_overrides_defaults(cx: &mut TestAppContext) {
        let color = |cx: &mut TestAppContext, name: &'static str| {
            cx.update(|cx| {
                ComponentTheme::global(cx)
                    .highlight_theme
                    .style(name)
                    .and_then(|s| s.color)
            })
        };
        cx.update(|cx| {
            gpui_component::init(cx);
            apply_component_theme_colors(gpui_component::ThemeMode::Light, cx);
        });
        let expected = |hex: u32| -> gpui::Hsla { gpui::rgb(hex).into() };
        assert_eq!(color(cx, "string"), Some(expected(0xc7377e)));
        assert_eq!(color(cx, "number"), Some(expected(0x1a7f37)));
        assert_eq!(color(cx, "property"), Some(expected(0x7d5bb0)));
        // XML/HTML 请求体：标签与属性名各有配色，否则整段退回前景色。
        assert_eq!(color(cx, "tag"), Some(expected(0x7d5bb0)));
        assert_eq!(color(cx, "attribute"), Some(expected(0x0969da)));
    }
}
