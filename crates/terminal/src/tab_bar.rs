//! Classic-mode tab bar geometry and drawing.

use super::*;

/// Classic tab bar height: one cell row, only while several tabs exist.
pub(super) fn tab_bar_height(tab_count: usize, cell_height: f32) -> u32 {
    chrome::top_bar_height(UiMode::Classic, tab_count, cell_height)
}

/// Classic pane area below the tab bar.
#[cfg(test)]
pub(super) fn tab_content_rect(window: Rect, tab_count: usize, cell_height: f32) -> Rect {
    chrome::content_rect(UiMode::Classic, window, tab_count, cell_height)
}

pub(super) fn tab_index_at(x: f64, width: u32, count: usize) -> Option<usize> {
    if !x.is_finite() || x < 0.0 || x >= f64::from(width) || count == 0 {
        return None;
    }
    Some(((x / f64::from(width) * count as f64).floor() as usize).min(count - 1))
}

pub(super) fn tab_style(active: bool) -> ([u8; 3], [u8; 3]) {
    if active {
        ([24, 86, 150], [255, 255, 255])
    } else {
        ([34, 39, 47], [174, 184, 196])
    }
}

/// The classic tab bar: equal-width tabs filling the window width, as drawn
/// before `nulix up` existed.
pub(super) fn classic_tab_bar_overlay(
    labels: &[String],
    active: usize,
    width: u32,
    bar_height: u32,
) -> (Vec<chrome::OverlayRect>, Vec<chrome::OverlayText>) {
    let count = labels.len();
    let tab_width = width as f32 / count as f32;
    let mut rects = Vec::with_capacity(count);
    let mut texts = Vec::with_capacity(count);
    for (index, label) in labels.iter().enumerate() {
        let left = index as f32 * tab_width;
        let right = if index + 1 == count {
            width as f32
        } else {
            (index + 1) as f32 * tab_width
        };
        let (background, foreground) = tab_style(index == active);
        rects.push(chrome::OverlayRect {
            x0: left,
            y0: 0.0,
            x1: right,
            y1: bar_height as f32,
            color: background,
        });
        texts.push(chrome::OverlayText {
            left: left + 5.0,
            top: 0.0,
            width: right - left - 10.0,
            height: bar_height as f32,
            clip: [0, 0, width as i32, bar_height as i32],
            text: label.clone(),
            color: foreground,
        });
    }
    (rects, texts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_bar_geometry_is_hidden_for_one_tab_and_reserves_one_cell_row_for_many() {
        let window = Rect::new(0, 0, 800, 600);
        assert_eq!(tab_bar_height(1, 20.0), 0);
        assert_eq!(tab_bar_height(2, 20.0), 20);
        assert_eq!(tab_content_rect(window, 1, 20.0), window);
        assert_eq!(
            tab_content_rect(window, 2, 20.0),
            Rect::new(0, 20, 800, 580)
        );
        assert_eq!(tab_index_at(0.0, 800, 2), Some(0));
        assert_eq!(tab_index_at(799.0, 800, 2), Some(1));
        assert_eq!(tab_index_at(800.0, 800, 2), None);
    }

    #[test]
    fn classic_tab_bar_overlay_keeps_equal_width_tabs_and_tab_styles() {
        let labels = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let (rects, texts) = super::classic_tab_bar_overlay(&labels, 1, 900, 20);
        let spans: Vec<_> = rects
            .iter()
            .map(|rect| (rect.x0, rect.x1, rect.y1))
            .collect();
        assert_eq!(
            spans,
            vec![
                (0.0, 300.0, 20.0),
                (300.0, 600.0, 20.0),
                (600.0, 900.0, 20.0)
            ]
        );
        assert_eq!(rects[1].color, tab_style(true).0);
        assert_eq!(rects[0].color, tab_style(false).0);
        assert_eq!((texts[1].left, texts[1].width), (305.0, 290.0));
        assert_eq!(texts[1].color, tab_style(true).1);
        assert_eq!(texts[2].clip, [0, 0, 900, 20]);
    }

    #[test]
    fn active_tab_style_has_clearer_contrast_than_inactive_style() {
        let active = tab_style(true);
        let inactive = tab_style(false);
        assert_ne!(active.0, inactive.0);
        assert_eq!(active.1, [255, 255, 255]);
        assert!(inactive.1[0] < active.1[0]);
    }
}
