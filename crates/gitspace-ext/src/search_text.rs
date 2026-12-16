//! Consistent match highlighting for requirement and file searches.
use gitcomet_ui_kit::gpui::{prelude::*, rgb_to_hsla};
use gitcomet_ui_kit::theme::AppTheme;

/// Use original UTF-8 byte ranges, even if case conversion changes the byte count.
pub(crate) fn matched_text(text: String, query: &str, theme: AppTheme) -> impl IntoElement {
    use gitcomet_ui_kit::gpui::{HighlightStyle, StyledText};
    if query.is_empty() {
        return text.into_any_element();
    }
    let folded = text.to_lowercase();
    let hits = folded
        .match_indices(query)
        .filter_map(|(i, part)| {
            let range = i..i + part.len();
            let original = text.get(range.clone())?;
            (original.to_lowercase() == query).then_some((
                range,
                HighlightStyle {
                    background_color: Some(rgb_to_hsla(theme.colors.status.warning.background)),
                    color: Some(rgb_to_hsla(theme.colors.status.warning.foreground)),
                    ..Default::default()
                },
            ))
        })
        .collect::<Vec<_>>();
    StyledText::new(text)
        .with_highlights(hits)
        .into_any_element()
}
