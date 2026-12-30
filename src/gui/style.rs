use super::*;
#[derive(Clone, Copy)]
pub(super) struct Palette {
    pub(super) bg: Color32,
    pub(super) card: Color32,
    pub(super) card_alt: Color32,
    pub(super) border: Color32,
    pub(super) text: Color32,
    pub(super) muted: Color32,
    pub(super) accent: Color32,
    pub(super) accent_soft: Color32,
    pub(super) ok: Color32,
    pub(super) ok_bg: Color32,
    pub(super) warn: Color32,
    pub(super) bad: Color32,
    pub(super) bad_bg: Color32,
    pub(super) ink: Color32,
}

impl Palette {
    fn dark() -> Self {
        Self {
            bg: Color32::from_rgb(11, 17, 25),
            ink: Color32::from_rgb(8, 34, 51),
            card: Color32::from_rgb(17, 26, 37),
            card_alt: Color32::from_rgb(22, 33, 48),
            border: Color32::from_rgb(42, 57, 77),
            text: Color32::from_rgb(236, 241, 248),
            muted: Color32::from_rgb(160, 178, 198),
            accent: Color32::from_rgb(105, 211, 252),
            accent_soft: Color32::from_rgba_unmultiplied(105, 211, 252, 36),
            ok: Color32::from_rgb(98, 224, 179),
            ok_bg: Color32::from_rgb(17, 54, 49),
            warn: Color32::from_rgb(240, 196, 120),
            bad: Color32::from_rgb(255, 149, 143),
            bad_bg: Color32::from_rgb(61, 33, 40),
        }
    }

    fn light() -> Self {
        Self {
            bg: Color32::from_rgb(243, 246, 250),
            ink: Color32::WHITE,
            card: Color32::from_rgb(255, 255, 255),
            card_alt: Color32::from_rgb(247, 249, 252),
            border: Color32::from_rgb(218, 226, 237),
            text: Color32::from_rgb(23, 31, 46),
            muted: Color32::from_rgb(76, 94, 115),
            accent: Color32::from_rgb(1, 94, 155),
            accent_soft: Color32::from_rgba_unmultiplied(1, 94, 155, 28),
            ok: Color32::from_rgb(2, 113, 74),
            ok_bg: Color32::from_rgb(227, 246, 237),
            warn: Color32::from_rgb(149, 81, 3),
            bad: Color32::from_rgb(189, 33, 33),
            bad_bg: Color32::from_rgb(255, 236, 236),
        }
    }
}

impl NodePilotApp {
    pub(super) fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.theme_applied == Some(self.prefs.dark_mode) {
            return;
        }
        self.theme_applied = Some(self.prefs.dark_mode);
        let p = self.palette();
        let mut visuals = if self.prefs.dark_mode {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.panel_fill = p.bg;
        visuals.window_fill = p.card;
        visuals.extreme_bg_color = if self.prefs.dark_mode {
            Color32::from_rgb(15, 20, 28)
        } else {
            Color32::from_rgb(248, 250, 252)
        };
        visuals.faint_bg_color = p.card_alt;
        visuals.widgets.noninteractive.bg_fill = p.card;
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, p.text);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.inactive.bg_fill = p.card_alt;
        visuals.widgets.inactive.weak_bg_fill = p.card_alt;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, p.border);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(7);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.2_f32, p.accent);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(7);
        visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
        visuals.widgets.active.corner_radius = CornerRadius::same(7);
        visuals.selection.bg_fill = p.accent_soft;
        visuals.selection.stroke = Stroke::new(1.0_f32, p.accent);

        ctx.set_visuals(visuals);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(10.0, 5.0);
        style.spacing.text_edit_width = 240.0;
        style.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::new(14.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::new(13.5, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::new(18.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::new(12.0, FontFamily::Proportional),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::new(13.0, FontFamily::Monospace),
        );
        style.spacing.interact_size.y = 26.0;
        style.visuals.hyperlink_color = p.accent;
        ctx.set_style(style);
    }

    pub(super) fn palette(&self) -> Palette {
        if self.prefs.dark_mode {
            Palette::dark()
        } else {
            Palette::light()
        }
    }
}

pub(super) fn install_system_cjk_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let candidates: &[&str] = &[
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
        "/System/Library/Fonts/PingFang.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "cjk_primary".to_owned(),
                Arc::new(FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "cjk_primary".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("cjk_primary".to_owned());
            break;
        }
    }

    // Also add Segoe UI Symbol / Emoji fallback on Windows for crisp icons (⚡ 📋 💾 ✓)
    for (idx, sym) in [
        r"C:\Windows\Fonts\seguisym.ttf",
        r"C:\Windows\Fonts\seguiemj.ttf",
    ]
    .iter()
    .enumerate()
    {
        if let Ok(bytes) = std::fs::read(sym) {
            let key = format!("win_sym_{}", idx);
            fonts
                .font_data
                .insert(key.clone(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push(key);
        }
    }

    ctx.set_fonts(fonts);
}

impl Palette {
    pub(super) fn panel(self) -> Frame {
        Frame::new()
            .fill(self.card)
            .stroke(Stroke::new(1_f32, self.border))
            .inner_margin(Margin::symmetric(22, 12))
    }
}

pub(super) fn card(p: Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .inner_margin(18)
        .stroke(Stroke::new(1_f32, p.border))
        .corner_radius(12)
}
pub(super) fn primary(text: &str, p: Palette) -> Button<'static> {
    Button::new(RichText::new(text).strong().color(p.ink))
        .fill(p.accent)
        .corner_radius(7)
        .min_size(Vec2::new(106., 32.))
}
pub(super) fn muted(text: impl Into<String>, p: Palette) -> RichText {
    RichText::new(text).size(13.).color(p.muted)
}
pub(super) fn logo(ui: &mut Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(26.), egui::Sense::hover());
    let point = |x, y| rect.min + Vec2::new(x, y);
    ui.painter().add(egui::Shape::line(
        vec![
            point(2., 15.),
            point(22., 3.),
            point(16., 24.),
            point(11., 16.),
            point(2., 15.),
        ],
        Stroke::new(2_f32, p.accent),
    ));
    ui.painter().line_segment(
        [point(11., 16.), point(22., 3.)],
        Stroke::new(2_f32, p.accent),
    );
}
