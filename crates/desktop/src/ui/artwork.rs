//! 主题水墨/青绿山水艺术底图缓存、分层渲染与东方诗词装饰组件（朱文/白文方印、丹青装裱光丝、金石微角饰）。

use super::tokens::{ThemePreset, ThemeSurfaceStyle, active_style, mix_hsla, type_scale};
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::{
    App, Div, Hsla, Image, ImageFormat, ImageSource, ObjectFit, ParentElement, Resource, Styled,
    StyledImage, div, img, linear_color_stop, linear_gradient, prelude::FluentBuilder, px,
    transparent_black,
};
use std::{
    path::Path,
    sync::{Arc, OnceLock},
};

/// 声明编译期内嵌的 `.webp` 主题底图并惰性构造可复用 `Arc<Image>` 缓存。
macro_rules! embedded_art {
    ($fn_name:ident, $rel_path:literal) => {
        fn $fn_name() -> Arc<Image> {
            static CELL: OnceLock<Arc<Image>> = OnceLock::new();
            Arc::clone(CELL.get_or_init(|| {
                let bytes: &'static [u8] = include_bytes!($rel_path);
                Arc::new(Image::from_bytes(ImageFormat::Webp, bytes.to_vec()))
            }))
        }
    };
}

embedded_art!(art_snow_clear, "../../assets/themes/snow-clear.webp");
embedded_art!(
    art_snow_vermilion,
    "../../assets/themes/snow-vermilion.webp"
);
embedded_art!(
    art_changsha_autumn,
    "../../assets/themes/changsha-autumn.webp"
);
embedded_art!(art_huichang_jade, "../../assets/themes/huichang-jade.webp");
embedded_art!(art_loushan_mist, "../../assets/themes/loushan-mist.webp");
embedded_art!(art_plum_blossom, "../../assets/themes/plum-blossom.webp");
embedded_art!(art_youyan_dawn, "../../assets/themes/youyan-dawn.webp");
embedded_art!(art_loushan_dusk, "../../assets/themes/loushan-dusk.webp");
embedded_art!(art_swimming_jade, "../../assets/themes/swimming-jade.webp");
embedded_art!(
    art_jinggang_torch,
    "../../assets/themes/jinggang-torch.webp"
);
embedded_art!(art_kunlun_night, "../../assets/themes/kunlun-night.webp");
embedded_art!(art_chishui_ink, "../../assets/themes/chishui-ink.webp");

/// 按内置底图键返回惰性缓存的 `Arc<Image>`（零磁盘 I/O 复用）。
pub fn builtin_backdrop_image(key: &str) -> Option<Arc<Image>> {
    match key.trim() {
        "snow-clear" => Some(art_snow_clear()),
        "snow-vermilion" => Some(art_snow_vermilion()),
        "changsha-autumn" => Some(art_changsha_autumn()),
        "huichang-jade" => Some(art_huichang_jade()),
        "loushan-mist" => Some(art_loushan_mist()),
        "plum-blossom" => Some(art_plum_blossom()),
        "youyan-dawn" => Some(art_youyan_dawn()),
        "loushan-dusk" => Some(art_loushan_dusk()),
        "swimming-jade" => Some(art_swimming_jade()),
        "jinggang-torch" => Some(art_jinggang_torch()),
        "kunlun-night" => Some(art_kunlun_night()),
        "chishui-ink" => Some(art_chishui_ink()),
        _ => None,
    }
}

/// 解析主题当前生效的艺术底图来源：优先加载经校验的外部本地路径，其次匹配内置 `.webp` 底图。
pub fn preset_backdrop_source(preset: &ThemePreset) -> Option<ImageSource> {
    if let Some(path) = preset.backdrop.image_path.as_deref() {
        let arc_path: Arc<Path> = Arc::from(path);
        return Some(ImageSource::Resource(Resource::Path(arc_path)));
    }
    preset
        .backdrop
        .builtin_art
        .as_deref()
        .and_then(builtin_backdrop_image)
        .map(ImageSource::Image)
}

/// 渲染绝对定位、不阻塞交互的艺术底图层（`ObjectFit::Cover` 底图 + 水平左浓右透渐隐遮罩，保护左侧文字同时让右侧水墨画卷清澈呈现）。
pub fn backdrop_layer_for_preset(
    preset: &ThemePreset,
    intensity_scale: f32,
    veil_color: Hsla,
    veil_left_alpha: f32,
    veil_right_alpha: f32,
) -> Option<Div> {
    let img_alpha = (preset.backdrop.opacity_f32() * intensity_scale).clamp(0.0, 0.96);
    if img_alpha <= 0.005 {
        return None;
    }
    let src = preset_backdrop_source(preset)?;
    let veil_left = veil_color.opacity(veil_left_alpha.clamp(0.0, 1.0));
    let veil_right = veil_color.opacity(veil_right_alpha.clamp(0.0, 1.0));
    Some(
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                img(src)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .opacity(img_alpha),
            )
            .child(div().absolute().inset_0().bg(linear_gradient(
                90.,
                linear_color_stop(veil_left, 0.0),
                linear_color_stop(veil_right, 1.0),
            ))),
    )
}

/// 东方双细框方印组件（浅色为朱文宣纸印，深色为白文深釉印）。
pub fn seal_stamp(seal: &str, accent: Hsla, dark: bool, compact: bool, cx: &App) -> Div {
    let text = seal.trim();
    let t = cx.theme();
    let ts = type_scale(cx);
    let (bg, outer_border, inner_border, fg) = if dark {
        (
            mix_hsla(t.background, accent, 0.36),
            mix_hsla(t.background, accent, 0.72),
            t.foreground.opacity(0.28),
            t.foreground,
        )
    } else {
        (
            mix_hsla(t.popover, accent, 0.07),
            accent.opacity(0.76),
            accent.opacity(0.40),
            accent,
        )
    };
    let outer_pad = if compact { px(1.) } else { px(1.5) };
    let outer_radius = if compact { px(2.5) } else { px(3.5) };
    let inner_radius = if compact { px(1.5) } else { px(2.) };
    let inner_px = if compact { px(3.) } else { px(5.) };
    let inner_py = if compact { px(0.5) } else { px(1.5) };
    let font_size = if compact {
        (ts.micro - px(0.5)).max(px(8.5))
    } else {
        ts.micro
    };
    div()
        .flex_shrink_0()
        .p(outer_pad)
        .rounded(outer_radius)
        .border_1()
        .border_color(outer_border)
        .bg(bg)
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .px(inner_px)
                .py(inner_py)
                .rounded(inner_radius)
                .border_1()
                .border_color(inner_border)
                .text_size(font_size)
                .line_height((font_size + px(2.)).max(px(10.5)))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(fg)
                .whitespace_nowrap()
                .child(if text.is_empty() {
                    "印".to_owned()
                } else {
                    text.to_owned()
                }),
        )
}

/// 丹青装裱顶部光丝（1.5px 高，两端透明向中段主题主色与江水色渐变汇聚）。
pub fn accent_hairline(cx: &App) -> Div {
    let t = cx.theme();
    let style = active_style(cx);
    let alpha = match style.surface {
        ThemeSurfaceStyle::Lacquer => 0.85,
        ThemeSurfaceStyle::Engraved => 0.72,
        ThemeSurfaceStyle::Paper => 0.62,
        ThemeSurfaceStyle::Mist => 0.55,
    };
    let mid_left = t.primary.opacity(alpha);
    let mid_right = mix_hsla(t.primary, t.info, 0.45).opacity(alpha * 0.90);
    h_flex()
        .w_full()
        .h(px(1.5))
        .flex_shrink_0()
        .child(div().flex_1().h_full().bg(linear_gradient(
            90.,
            linear_color_stop(transparent_black(), 0.0),
            linear_color_stop(mid_left, 1.0),
        )))
        .child(div().flex_1().h_full().bg(linear_gradient(
            90.,
            linear_color_stop(mid_right, 0.0),
            linear_color_stop(transparent_black(), 1.0),
        )))
}

/// 金石碑刻/丹漆风格专用的四角利落 L 型微角饰（8px × 1.5px，绝对定位且不阻塞点击）。
pub fn corner_ornaments(accent: Hsla) -> Div {
    let ink = accent.opacity(0.68);
    let arm = px(8.);
    let thick = px(1.5);
    let inset = px(3.);
    div().absolute().inset_0().when(true, |root| {
        root
            // 左上
            .child(
                div()
                    .absolute()
                    .top(inset)
                    .left(inset)
                    .w(arm)
                    .h(thick)
                    .bg(ink),
            )
            .child(
                div()
                    .absolute()
                    .top(inset)
                    .left(inset)
                    .w(thick)
                    .h(arm)
                    .bg(ink),
            )
            // 右上
            .child(
                div()
                    .absolute()
                    .top(inset)
                    .right(inset)
                    .w(arm)
                    .h(thick)
                    .bg(ink),
            )
            .child(
                div()
                    .absolute()
                    .top(inset)
                    .right(inset)
                    .w(thick)
                    .h(arm)
                    .bg(ink),
            )
            // 左下
            .child(
                div()
                    .absolute()
                    .bottom(inset)
                    .left(inset)
                    .w(arm)
                    .h(thick)
                    .bg(ink),
            )
            .child(
                div()
                    .absolute()
                    .bottom(inset)
                    .left(inset)
                    .w(thick)
                    .h(arm)
                    .bg(ink),
            )
            // 右下
            .child(
                div()
                    .absolute()
                    .bottom(inset)
                    .right(inset)
                    .w(arm)
                    .h(thick)
                    .bg(ink),
            )
            .child(
                div()
                    .absolute()
                    .bottom(inset)
                    .right(inset)
                    .w(thick)
                    .h(arm)
                    .bg(ink),
            )
    })
}

/// 验证给定 `Image` 可通过 GPUI 内置解码器解出有效像素（供单元测试使用）。
#[cfg(test)]
fn decode_dimensions(image: &Image) -> Result<(i32, i32), String> {
    let renderer = gpui_kit::SvgRenderer::new(Arc::new(()));
    let render_img = image
        .to_image_data(renderer)
        .map_err(|e| format!("WebP 解码失败：{e}"))?;
    let sz = render_img.size(0);
    Ok((i32::from(sz.width), i32::from(sz.height)))
}

#[cfg(test)]
mod tests {
    use super::{builtin_backdrop_image, decode_dimensions};
    use gitspace_workspace::builtin_themes;

    #[test]
    fn all_twelve_builtin_webp_backdrops_decode_with_valid_dimensions() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 12);
        let mut total_bytes = 0usize;
        for spec in &themes {
            let Some(art_key) = spec.backdrop.builtin_art.as_deref() else {
                panic!("主题 {} 缺少 builtin_art 键", spec.id);
            };
            let Some(image) = builtin_backdrop_image(art_key) else {
                panic!("未能读取内置底图：{art_key}");
            };
            let len = image.bytes().len();
            assert!(len > 1024, "内置底图 {art_key} 体积过小：{len}");
            total_bytes += len;
            match decode_dimensions(&image) {
                Ok((w, h)) => {
                    assert!(w >= 800 && h >= 400, "内置底图 {art_key} 尺寸异常：{w}x{h}");
                }
                Err(err) => panic!("内置底图 {art_key} 校验失败：{err}"),
            }
        }
        assert!(
            total_bytes < 1_100_000,
            "12 幅内置底图总大小超出预算：{total_bytes} 字节"
        );
    }
}
