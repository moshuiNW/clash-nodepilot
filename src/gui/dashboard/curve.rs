//! Use the same sampling scale for the compact table line and the detail plot.
use super::*;

fn sample_at(fraction: f32, len: usize) -> usize {
    (fraction.clamp(0., 1.) * len.saturating_sub(1) as f32).round() as usize
}

pub(in crate::gui) fn draw(ui: &mut Ui, row: &NodeResult, prefs: &UiPrefs, p: Palette, size: Vec2) {
    let values = &row.curve_bps;
    if values.is_empty() {
        return;
    }
    let large = size.y > 40.;
    let (frame, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    if !ui.is_rect_visible(frame) {
        return;
    }
    let painter = ui.painter();
    let rect = if large {
        painter.rect_filled(frame, 6, p.card_alt);
        let mut area = frame.shrink2(Vec2::new(10., 10.));
        area.min.x += 60.;
        area
    } else {
        frame.shrink(2.)
    };
    let max = values
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(1_f64, f64::max);
    let y = |v: f64| rect.bottom() - rect.height() * (v.max(0.) / max).min(1.) as f32;
    let point = |i: usize| {
        let x = if values.len() == 1 {
            rect.center().x
        } else {
            rect.left() + rect.width() * i as f32 / (values.len() - 1) as f32
        };
        egui::pos2(x, y(values[i]))
    };
    if large {
        for level in [0., 0.5, 1.] {
            let value = max * level;
            painter.hline(rect.x_range(), y(value), Stroke::new(1_f32, p.border));
            painter.text(
                egui::pos2(rect.left() - 8., y(value)),
                egui::Align2::RIGHT_CENTER,
                prefs.unit.format(value),
                egui::FontId::monospace(11.),
                p.muted,
            );
        }
        if let Some(stable) = row.stable_bps {
            painter.hline(
                rect.x_range(),
                y(stable),
                Stroke::new(1_f32, p.ok.gamma_multiply(0.65)),
            );
        }
    }
    let stroke = Stroke::new(if large { 2_f32 } else { 1.5_f32 }, p.accent);
    if values.len() > 1 {
        painter.add(egui::Shape::line(
            (0..values.len()).map(point).collect(),
            stroke,
        ));
    }
    let index = response
        .hover_pos()
        .map(|pos| sample_at((pos.x - rect.left()) / rect.width(), values.len()));
    let pos = point(index.unwrap_or(values.len() - 1));
    if let Some(i) = index {
        if large {
            painter.vline(pos.x, rect.y_range(), Stroke::new(1_f32, p.muted));
        }
        response.on_hover_text(format!(
            "采样 {} / {}   {}",
            i + 1,
            values.len(),
            prefs.unit.speed(values[i])
        ));
    }
    painter.circle_filled(pos, if large { 3. } else { 1.8 }, p.accent);
}

#[cfg(test)]
mod tests {
    #[test]
    fn hover_hits_nearest_sample_including_short_transfers() {
        assert_eq!(super::sample_at(-0.1, 4), 0);
        assert_eq!(super::sample_at(0.6, 4), 2);
        assert_eq!(super::sample_at(1.1, 4), 3);
        assert_eq!(super::sample_at(1., 1), 0);
    }
}
