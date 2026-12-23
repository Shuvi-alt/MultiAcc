use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions, FontFamily,
    FontId, Frame, Id, Margin, PointerButton, Pos2, Rect, ResizeDirection, Response, Sense, Shape,
    Stroke, TextStyle, TextureHandle, Ui, Vec2, ViewportCommand,
};

use crate::mutex::SingletonStatus;
use crate::roblox::PresenceStatus;
use crate::storage::AppTheme;

const ANIM_TIME: f32 = 0.14;
const PRESS_ANIM_TIME: f32 = 0.08;

const TRAFFIC_RED: Color32 = Color32::from_rgb(255, 95, 87); // #FF5F57
const TRAFFIC_YELLOW: Color32 = Color32::from_rgb(254, 188, 46); // #FEBC2E
const TRAFFIC_GREEN: Color32 = Color32::from_rgb(40, 200, 64); // #28C840

static FONT_INIT: Once = Once::new();

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub bg_window: Color32,
    pub bg_surface: Color32,
    pub bg_surface_hover: Color32,
    pub bg_surface_active: Color32,
    pub bg_input_recessed: Color32,
    pub bg_avatar: Color32,
    pub bg_muted_surface: Color32,
    pub hairline: Color32,
    pub border_hover: Color32,
    pub border_active: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_active: Color32,
    pub accent_disabled_bg: Color32,
    pub accent_disabled_text: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub destructive: Color32,
    pub destructive_hover: Color32,
    pub destructive_active: Color32,
    pub studio: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub text_disabled: Color32,
    pub subtle_fill: Color32,
    pub subtle_fill_hover: Color32,
    pub subtle_fill_active: Color32,
    pub preset_inactive_text: Color32,
}

impl Palette {
    pub fn pill_fill(&self, accent: Color32, alpha_dark: u8, alpha_light: u8) -> Color32 {
        let a = if self.is_dark {
            alpha_dark
        } else {
            alpha_light
        };
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a)
    }

    pub fn pill_text(&self, accent: Color32) -> Color32 {
        if self.is_dark {
            accent
        } else if accent == self.success {
            Color32::from_rgb(20, 143, 43)
        } else if accent == self.warning {
            Color32::from_rgb(184, 102, 0)
        } else if accent == self.destructive {
            Color32::from_rgb(208, 36, 28)
        } else if accent == self.studio {
            Color32::from_rgb(137, 56, 184)
        } else {
            accent
        }
    }
}

pub fn palette(app_theme: AppTheme) -> Palette {
    match app_theme {
        AppTheme::Dark => Palette {
            is_dark: true,
            bg_window: Color32::from_rgb(15, 15, 17),         // #0F0F11
            bg_surface: Color32::from_rgb(28, 28, 30),        // #1C1C1E
            bg_surface_hover: Color32::from_rgb(36, 36, 38),  // #242426
            bg_surface_active: Color32::from_rgb(46, 46, 50), // #2E2E32
            bg_input_recessed: Color32::from_rgb(20, 20, 22), // #141416
            bg_avatar: Color32::from_rgb(44, 44, 48),
            bg_muted_surface: Color32::from_rgb(38, 38, 42),
            hairline: Color32::from_rgba_unmultiplied(255, 255, 255, 20),
            border_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 38),
            border_active: Color32::from_rgba_unmultiplied(255, 255, 255, 52),
            accent: Color32::from_rgb(10, 132, 255), // #0A84FF
            accent_hover: Color32::from_rgb(41, 151, 255),
            accent_active: Color32::from_rgb(0, 113, 227),
            accent_disabled_bg: Color32::from_rgba_unmultiplied(10, 132, 255, 44),
            accent_disabled_text: Color32::from_rgb(138, 166, 200),
            success: Color32::from_rgb(48, 209, 88),      // #30D158
            warning: Color32::from_rgb(255, 159, 10),     // #FF9F0A
            destructive: Color32::from_rgb(255, 69, 58),  // #FF453A
            destructive_hover: Color32::from_rgb(255, 105, 97),
            destructive_active: Color32::from_rgb(215, 58, 48),
            studio: Color32::from_rgb(191, 90, 242),      // #BF5AF2
            text_primary: Color32::from_rgb(245, 245, 247),   // #F5F5F7
            text_secondary: Color32::from_rgb(142, 142, 147), // #8E8E93
            text_muted: Color32::from_rgb(99, 99, 102),
            text_disabled: Color32::from_rgb(90, 90, 95),
            subtle_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 18),
            subtle_fill_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 30),
            subtle_fill_active: Color32::from_rgba_unmultiplied(255, 255, 255, 42),
            preset_inactive_text: Color32::from_rgb(220, 220, 224),
        },
        AppTheme::Light => Palette {
            is_dark: false,
            bg_window: Color32::from_rgb(245, 245, 247),       // #F5F5F7
            bg_surface: Color32::from_rgb(255, 255, 255),      // #FFFFFF
            bg_surface_hover: Color32::from_rgb(242, 242, 247),// #F2F2F7
            bg_surface_active: Color32::from_rgb(229, 229, 234),
            bg_input_recessed: Color32::from_rgb(242, 242, 247),
            bg_avatar: Color32::from_rgb(229, 229, 234),
            bg_muted_surface: Color32::from_rgb(235, 235, 240),
            hairline: Color32::from_rgba_unmultiplied(0, 0, 0, 20), // rgba(0, 0, 0, 0.08)
            border_hover: Color32::from_rgba_unmultiplied(0, 0, 0, 42),
            border_active: Color32::from_rgba_unmultiplied(0, 0, 0, 62),
            accent: Color32::from_rgb(0, 122, 255), // #007AFF
            accent_hover: Color32::from_rgb(0, 102, 214),
            accent_active: Color32::from_rgb(0, 86, 184),
            accent_disabled_bg: Color32::from_rgba_unmultiplied(0, 122, 255, 36),
            accent_disabled_text: Color32::from_rgb(112, 160, 218),
            success: Color32::from_rgb(40, 205, 65),     // #28CD41
            warning: Color32::from_rgb(255, 149, 0),     // #FF9500
            destructive: Color32::from_rgb(255, 59, 48), // #FF3B30
            destructive_hover: Color32::from_rgb(230, 48, 39),
            destructive_active: Color32::from_rgb(198, 38, 30),
            studio: Color32::from_rgb(175, 82, 222),     // #AF52DE
            text_primary: Color32::from_rgb(29, 29, 31),     // #1D1D1F
            text_secondary: Color32::from_rgb(110, 110, 115),// #6E6E73
            text_muted: Color32::from_rgb(142, 142, 147),
            text_disabled: Color32::from_rgb(168, 168, 173),
            subtle_fill: Color32::from_rgba_unmultiplied(0, 0, 0, 13),
            subtle_fill_hover: Color32::from_rgba_unmultiplied(0, 0, 0, 23),
            subtle_fill_active: Color32::from_rgba_unmultiplied(0, 0, 0, 36),
            preset_inactive_text: Color32::from_rgb(58, 58, 62),
        },
    }
}

pub fn palette_for(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode {
        palette(AppTheme::Dark)
    } else {
        palette(AppTheme::Light)
    }
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| -> u8 {
        ((x as f32) + ((y as f32) - (x as f32)) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

pub fn apply(ctx: &egui::Context, app_theme: AppTheme) {
    FONT_INIT.call_once(|| {
        configure_fonts(ctx);
    });

    let p = palette(app_theme);
    ctx.set_theme(if p.is_dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    });

    let mut visuals = if p.is_dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.panel_fill = p.bg_window;
    visuals.window_fill = p.bg_window;
    visuals.extreme_bg_color = p.bg_surface;
    visuals.faint_bg_color = p.bg_surface;
    visuals.override_text_color = Some(p.text_primary);
    visuals.window_stroke = Stroke::NONE;
    visuals.window_corner_radius = CornerRadius::ZERO;
    visuals.selection.bg_fill = p.accent.gamma_multiply(if p.is_dark { 0.35 } else { 0.22 });
    visuals.selection.stroke = Stroke::new(1.5, p.accent);

    let r8 = CornerRadius::same(8);
    visuals.widgets.noninteractive.bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.weak_bg_fill = p.bg_surface;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.hairline);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text_secondary);
    visuals.widgets.noninteractive.corner_radius = r8;

    visuals.widgets.inactive.bg_fill = p.bg_surface;
    visuals.widgets.inactive.weak_bg_fill = p.bg_surface;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.hairline);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.inactive.corner_radius = r8;

    visuals.widgets.hovered.bg_fill = p.bg_surface_hover;
    visuals.widgets.hovered.weak_bg_fill = p.bg_surface_hover;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.border_hover);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.hovered.corner_radius = r8;
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = p.bg_surface_active;
    visuals.widgets.active.weak_bg_fill = p.bg_surface_active;
    visuals.widgets.active.bg_stroke = Stroke::new(1.5, p.accent);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.text_primary);
    visuals.widgets.active.corner_radius = r8;
    visuals.widgets.active.expansion = 0.0;

    ctx.set_visuals(visuals);

    ctx.global_style_mut(|style| {
        style.spacing.item_spacing = Vec2::new(8.0, 6.0);
        style.spacing.button_padding = Vec2::new(12.0, 5.0);

        let mut scroll = egui::style::ScrollStyle::floating();
        scroll.bar_width = 4.0;
        scroll.floating_width = 4.0;
        scroll.handle_min_length = 24.0;
        scroll.bar_inner_margin = 3.0;
        scroll.bar_outer_margin = 2.0;
        scroll.floating_allocated_width = 0.0;
        scroll.foreground_color = true;
        scroll.dormant_background_opacity = 0.0;
        scroll.active_background_opacity = 0.0;
        scroll.interact_background_opacity = 0.0;
        scroll.dormant_handle_opacity = if p.is_dark { 0.14 } else { 0.16 };
        scroll.active_handle_opacity = if p.is_dark { 0.34 } else { 0.36 };
        scroll.interact_handle_opacity = if p.is_dark { 0.62 } else { 0.64 };
        style.spacing.scroll = scroll;

        style
            .text_styles
            .insert(TextStyle::Heading, FontId::proportional(15.0));
        style
            .text_styles
            .insert(TextStyle::Body, FontId::proportional(13.0));
        style
            .text_styles
            .insert(TextStyle::Button, FontId::proportional(12.5));
        style
            .text_styles
            .insert(TextStyle::Small, FontId::proportional(11.5));
        style
            .text_styles
            .insert(TextStyle::Monospace, FontId::monospace(12.0));
    });
}

fn configure_fonts(ctx: &egui::Context) {
    let Some(bytes) = load_preferred_font() else {
        return;
    };

    let mut fonts = FontDefinitions::default();
    fonts
        .font_data
        .insert("native_sans".to_owned(), Arc::new(FontData::from_owned(bytes)));

    if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
        family.insert(0, "native_sans".to_owned());
    }

    ctx.set_fonts(fonts);
}

fn load_preferred_font() -> Option<Vec<u8>> {
    let mut candidates: Vec<PathBuf> = vec![PathBuf::from("assets/font.ttf")];
    if let Ok(exe_path) = std::env::current_exe()
        && let Some(dir) = exe_path.parent()
    {
        candidates.push(dir.join("assets").join("font.ttf"));
    }
    candidates.push(PathBuf::from(r"C:\Windows\Fonts\SegUIVar.ttf"));
    candidates.push(PathBuf::from(r"C:\Windows\Fonts\segoeui.ttf"));

    for path in candidates {
        if let Ok(bytes) = read_non_empty(&path) {
            return Some(bytes);
        }
    }
    None
}

fn read_non_empty(path: &Path) -> Result<Vec<u8>, std::io::Error> {
    let bytes = fs::read(path)?;
    if bytes.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "empty font file",
        ));
    }
    Ok(bytes)
}

pub fn animated_card_frame(
    ui: &mut Ui,
    p: &Palette,
    anim_t: f32,
    margin: Margin,
    add_contents: impl FnOnce(&mut Ui),
) {
    ui.scope(|ui| {
        ui.multiply_opacity(anim_t.clamp(0.05, 1.0));
        card_frame(p, margin).show(ui, add_contents);
    });
}

pub fn card_frame(p: &Palette, margin: Margin) -> Frame {
    Frame::NONE
        .fill(p.bg_surface)
        .stroke(Stroke::new(1.0, p.hairline))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(margin)
}

pub fn input_frame(p: &Palette, fill: Color32, focused: bool, margin: Margin) -> Frame {
    let stroke = if focused {
        Stroke::new(1.5, p.accent)
    } else {
        Stroke::new(1.0, p.hairline)
    };
    Frame::NONE
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(margin)
}

struct ButtonColors {
    bg: Color32,
    bg_hover: Color32,
    bg_active: Color32,
    border: Color32,
    border_hover: Color32,
    fg: Color32,
    fg_hover: Color32,
}

fn animated_button(
    ui: &mut Ui,
    label: &str,
    font_size: f32,
    padding: Vec2,
    rounding: CornerRadius,
    enabled: bool,
    colors: ButtonColors,
) -> Response {
    let is_enabled = enabled && ui.is_enabled();
    let font_id = FontId::proportional(font_size);
    let text_size = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_id.clone(), Color32::PLACEHOLDER)
        .size();
    let desired = Vec2::new(
        (text_size.x + padding.x * 2.0).ceil(),
        (text_size.y + padding.y * 2.0).ceil(),
    );
    let sense = if is_enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    let hover_t = ui.ctx().animate_bool_with_time(
        resp.id.with("hover"),
        is_enabled && resp.hovered(),
        ANIM_TIME,
    );
    let press_t = ui.ctx().animate_bool_with_time(
        resp.id.with("press"),
        is_enabled && resp.is_pointer_button_down_on(),
        PRESS_ANIM_TIME,
    );

    if is_enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let bg = lerp_color(
        lerp_color(colors.bg, colors.bg_hover, hover_t),
        colors.bg_active,
        press_t,
    );
    let border = lerp_color(colors.border, colors.border_hover, hover_t);
    let fg = lerp_color(colors.fg, colors.fg_hover, hover_t);

    if bg.a() > 0 {
        ui.painter().rect_filled(rect, rounding, bg);
    }
    if border.a() > 0 {
        ui.painter().rect_stroke(
            rect,
            rounding,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
    }

    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font_id, fg);

    resp
}

pub fn primary_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let colors = if is_enabled {
        ButtonColors {
            bg: p.accent,
            bg_hover: p.accent_hover,
            bg_active: p.accent_active,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: Color32::WHITE,
            fg_hover: Color32::WHITE,
        }
    } else {
        ButtonColors {
            bg: p.accent_disabled_bg,
            bg_hover: p.accent_disabled_bg,
            bg_active: p.accent_disabled_bg,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.accent_disabled_text,
            fg_hover: p.accent_disabled_text,
        }
    };
    animated_button(
        ui,
        label,
        12.5,
        Vec2::new(12.0, 5.0),
        CornerRadius::same(8),
        enabled,
        colors,
    )
}

pub fn tinted_pill_button(ui: &mut Ui, label: &str, active_accent: bool) -> Response {
    let p = palette_for(ui);
    let id = ui.next_auto_id().with("tinted_pill");
    let active_t = ui
        .ctx()
        .animate_bool_with_time(id, active_accent, ANIM_TIME);

    let bg_off = p.subtle_fill;
    let bg_off_hover = p.subtle_fill_hover;
    let bg_off_active = p.subtle_fill_active;

    let bg_on = p.pill_fill(p.accent, 41, 30);
    let bg_on_hover = p.pill_fill(p.accent, 66, 48);
    let bg_on_active = p.pill_fill(p.accent, 88, 66);

    let fg = lerp_color(p.text_secondary, p.pill_text(p.accent), active_t);
    let fg_hover = lerp_color(p.text_primary, p.pill_text(p.accent), active_t);

    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(10.0, 3.5),
        CornerRadius::same(12),
        true,
        ButtonColors {
            bg: lerp_color(bg_off, bg_on, active_t),
            bg_hover: lerp_color(bg_off_hover, bg_on_hover, active_t),
            bg_active: lerp_color(bg_off_active, bg_on_active, active_t),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg,
            fg_hover,
        },
    )
}

pub fn secondary_pill_button(ui: &mut Ui, label: &str) -> Response {
    let p = palette_for(ui);
    let is_enabled = ui.is_enabled();
    let colors = if is_enabled {
        ButtonColors {
            bg: p.bg_surface,
            bg_hover: p.bg_surface_hover,
            bg_active: p.bg_surface_active,
            border: p.hairline,
            border_hover: p.border_hover,
            fg: p.text_primary,
            fg_hover: p.text_primary,
        }
    } else {
        ButtonColors {
            bg: p.bg_surface,
            bg_hover: p.bg_surface,
            bg_active: p.bg_surface,
            border: p.hairline,
            border_hover: p.hairline,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(10.0, 4.5),
        CornerRadius::same(8),
        true,
        colors,
    )
}

pub fn preset_pill(ui: &mut Ui, name: &str, target_hint: &str, active: bool) -> (bool, bool) {
    let p = palette_for(ui);
    let pill_id = ui.next_auto_id();
    let active_t = ui
        .ctx()
        .animate_bool_with_time(pill_id.with("active"), active, ANIM_TIME);

    let fill_base = lerp_color(p.bg_surface, p.pill_fill(p.accent, 42, 28), active_t);
    let stroke_color = lerp_color(p.hairline, p.pill_fill(p.accent, 115, 90), active_t);
    let text_color = lerp_color(
        p.preset_inactive_text,
        if p.is_dark {
            p.text_primary
        } else {
            p.pill_text(p.accent)
        },
        active_t,
    );

    let mut select_clicked = false;
    let mut remove_clicked = false;

    let bg_slot = ui.painter().add(Shape::Noop);
    let frame_resp = Frame::NONE
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::new(1.0, stroke_color))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(9, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let name_resp = ui
                    .add(
                        egui::Label::new(egui::RichText::new(name).color(text_color).size(11.5))
                            .sense(Sense::click()),
                    )
                    .on_hover_text(target_hint);
                if name_resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                if name_resp.clicked() {
                    select_clicked = true;
                }

                let (x_rect, remove_resp) = ui.allocate_exact_size(Vec2::splat(11.0), Sense::click());
                let x_hover_t = ui.ctx().animate_bool_with_time(
                    remove_resp.id.with("x_hover"),
                    remove_resp.hovered(),
                    ANIM_TIME,
                );
                if remove_resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }
                let x_color = lerp_color(p.text_secondary, p.destructive, x_hover_t);
                let c = x_rect.center();
                let d = 2.6;
                let s = Stroke::new(1.3, x_color);
                ui.painter()
                    .line_segment([c + Vec2::new(-d, -d), c + Vec2::new(d, d)], s);
                ui.painter()
                    .line_segment([c + Vec2::new(-d, d), c + Vec2::new(d, -d)], s);
                if remove_resp.on_hover_text("Remove preset").clicked() {
                    remove_clicked = true;
                }
            });
        })
        .response;

    let hover_t = ui.ctx().animate_bool_with_time(
        pill_id.with("hover"),
        ui.rect_contains_pointer(frame_resp.rect),
        ANIM_TIME,
    );
    let fill_hover = lerp_color(p.bg_surface_hover, p.pill_fill(p.accent, 58, 42), active_t);
    let fill = lerp_color(fill_base, fill_hover, hover_t);
    ui.painter().set(
        bg_slot,
        Shape::rect_filled(frame_resp.rect, CornerRadius::same(12), fill),
    );

    (select_clicked, remove_clicked)
}

pub fn stepper_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let colors = if is_enabled {
        ButtonColors {
            bg: p.bg_surface,
            bg_hover: p.bg_surface_hover,
            bg_active: p.bg_surface_active,
            border: p.hairline,
            border_hover: p.border_hover,
            fg: p.text_primary,
            fg_hover: p.text_primary,
        }
    } else {
        ButtonColors {
            bg: p.bg_input_recessed,
            bg_hover: p.bg_input_recessed,
            bg_active: p.bg_input_recessed,
            border: p.hairline,
            border_hover: p.hairline,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(6.0, 1.5),
        CornerRadius::same(6),
        enabled,
        colors,
    )
}

pub fn streamer_toggle_pill(ui: &mut Ui, active: bool) -> Response {
    let p = palette_for(ui);
    let active_t = ui
        .ctx()
        .animate_bool_with_time(Id::unique("streamer_toggle_anim"), active, ANIM_TIME);
    let label = if active { "Streamer On" } else { "Streamer" };
    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(8.0, 3.5),
        CornerRadius::same(12),
        true,
        ButtonColors {
            bg: lerp_color(Color32::TRANSPARENT, p.pill_fill(p.studio, 46, 30), active_t),
            bg_hover: lerp_color(p.subtle_fill_hover, p.pill_fill(p.studio, 70, 48), active_t),
            bg_active: lerp_color(p.subtle_fill_active, p.pill_fill(p.studio, 92, 66), active_t),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: lerp_color(p.text_secondary, p.pill_text(p.studio), active_t),
            fg_hover: lerp_color(p.text_primary, p.pill_text(p.studio), active_t),
        },
    )
}

pub fn pin_button(ui: &mut Ui, pinned: bool, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let pin_t = ui
        .ctx()
        .animate_bool_with_time(ui.next_auto_id().with("pin_anim"), pinned, ANIM_TIME);
    let label = if pinned { "Pinned" } else { "Pin" };
    let warn_text = p.pill_text(p.warning);
    let colors = if is_enabled {
        ButtonColors {
            bg: lerp_color(Color32::TRANSPARENT, p.pill_fill(p.warning, 40, 28), pin_t),
            bg_hover: lerp_color(p.subtle_fill, p.pill_fill(p.warning, 64, 46), pin_t),
            bg_active: lerp_color(p.subtle_fill_active, p.pill_fill(p.warning, 84, 64), pin_t),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: lerp_color(p.text_secondary, warn_text, pin_t),
            fg_hover: lerp_color(p.text_primary, warn_text, pin_t),
        }
    } else {
        ButtonColors {
            bg: Color32::TRANSPARENT,
            bg_hover: Color32::TRANSPARENT,
            bg_active: Color32::TRANSPARENT,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(7.0, 4.0),
        CornerRadius::same(7),
        enabled,
        colors,
    )
}

pub fn draw_tiny_badge(ui: &mut Ui, label: &str, color: Color32) -> Response {
    let p = palette_for(ui);
    let fill = p.pill_fill(color, 34, 28);
    let fg = p.pill_text(color);
    Frame::NONE
        .fill(fill)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(6, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(label).color(fg).size(10.5));
        })
        .response
}

pub fn mode_segment_button(ui: &mut Ui, label: &str, selected: bool, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let sel_t = ui
        .ctx()
        .animate_bool_with_time(ui.next_auto_id().with("seg_sel"), selected, ANIM_TIME);

    let bg_sel = if p.is_dark {
        p.bg_surface_hover
    } else {
        p.bg_surface
    };
    let bg_sel_hover = if p.is_dark {
        p.bg_surface_active
    } else {
        p.bg_surface_hover
    };

    let fg = if is_enabled {
        lerp_color(p.text_secondary, p.text_primary, sel_t)
    } else {
        lerp_color(p.text_disabled, p.text_secondary, sel_t)
    };
    let border = lerp_color(Color32::TRANSPARENT, p.border_hover, sel_t);

    animated_button(
        ui,
        label,
        11.0,
        Vec2::new(8.0, 3.0),
        CornerRadius::same(7),
        enabled,
        ButtonColors {
            bg: lerp_color(Color32::TRANSPARENT, bg_sel, sel_t),
            bg_hover: lerp_color(p.subtle_fill, bg_sel_hover, sel_t),
            bg_active: lerp_color(p.subtle_fill_hover, p.bg_surface_active, sel_t),
            border,
            border_hover: lerp_color(Color32::TRANSPARENT, p.border_active, sel_t),
            fg,
            fg_hover: if is_enabled { p.text_primary } else { fg },
        },
    )
}

pub fn rejoin_action_button(ui: &mut Ui, active: bool, enabled: bool) -> Response {
    let p = palette_for(ui);
    let allow = active || enabled;
    let label = if active { "Stop" } else { "Start" };
    let colors = if active {
        let fg = p.pill_text(p.destructive);
        ButtonColors {
            bg: p.pill_fill(p.destructive, 46, 30),
            bg_hover: p.pill_fill(p.destructive, 70, 48),
            bg_active: p.pill_fill(p.destructive, 92, 66),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg,
            fg_hover: fg,
        }
    } else if enabled {
        let fg = p.pill_text(p.success);
        ButtonColors {
            bg: p.pill_fill(p.success, 42, 30),
            bg_hover: p.pill_fill(p.success, 66, 48),
            bg_active: p.pill_fill(p.success, 88, 66),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg,
            fg_hover: fg,
        }
    } else {
        ButtonColors {
            bg: p.subtle_fill,
            bg_hover: p.subtle_fill,
            bg_active: p.subtle_fill,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        11.5,
        Vec2::new(10.0, 3.5),
        CornerRadius::same(12),
        allow,
        colors,
    )
}

pub fn draw_progress_bar(ui: &mut Ui, fraction: f32) {
    let p = palette_for(ui);
    let clamped = fraction.clamp(0.0, 1.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 5.0), Sense::hover());
    let rounding = CornerRadius::same(3);
    ui.painter().rect_filled(rect, rounding, p.subtle_fill);
    if clamped > 0.0 {
        let fill_rect =
            Rect::from_min_size(rect.min, Vec2::new(rect.width() * clamped, rect.height()));
        ui.painter().rect_filled(fill_rect, rounding, p.accent);
    }
}

pub fn ghost_destructive_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let fg_dest = p.pill_text(p.destructive);
    let colors = if is_enabled {
        ButtonColors {
            bg: Color32::TRANSPARENT,
            bg_hover: p.pill_fill(p.destructive, 36, 26),
            bg_active: p.pill_fill(p.destructive, 56, 44),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_secondary,
            fg_hover: fg_dest,
        }
    } else {
        ButtonColors {
            bg: Color32::TRANSPARENT,
            bg_hover: Color32::TRANSPARENT,
            bg_active: Color32::TRANSPARENT,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        12.0,
        Vec2::new(9.0, 5.0),
        CornerRadius::same(7),
        enabled,
        colors,
    )
}

pub fn ghost_neutral_button(ui: &mut Ui, label: &str, padding: Vec2) -> Response {
    let p = palette_for(ui);
    let is_enabled = ui.is_enabled();
    let colors = if is_enabled {
        ButtonColors {
            bg: Color32::TRANSPARENT,
            bg_hover: p.subtle_fill_hover,
            bg_active: p.subtle_fill_active,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_secondary,
            fg_hover: p.text_primary,
        }
    } else {
        ButtonColors {
            bg: Color32::TRANSPARENT,
            bg_hover: Color32::TRANSPARENT,
            bg_active: Color32::TRANSPARENT,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: p.text_disabled,
            fg_hover: p.text_disabled,
        }
    };
    animated_button(
        ui,
        label,
        12.0,
        padding,
        CornerRadius::same(7),
        true,
        colors,
    )
}

pub fn destructive_button(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let colors = if is_enabled {
        ButtonColors {
            bg: p.destructive,
            bg_hover: p.destructive_hover,
            bg_active: p.destructive_active,
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: Color32::WHITE,
            fg_hover: Color32::WHITE,
        }
    } else {
        ButtonColors {
            bg: p.pill_fill(p.destructive, 44, 34),
            bg_hover: p.pill_fill(p.destructive, 44, 34),
            bg_active: p.pill_fill(p.destructive, 44, 34),
            border: Color32::TRANSPARENT,
            border_hover: Color32::TRANSPARENT,
            fg: Color32::from_rgba_unmultiplied(255, 255, 255, 140),
            fg_hover: Color32::from_rgba_unmultiplied(255, 255, 255, 140),
        }
    };
    animated_button(
        ui,
        label,
        12.0,
        Vec2::new(10.0, 5.0),
        CornerRadius::same(7),
        enabled,
        colors,
    )
}

pub fn draw_checkbox(ui: &mut Ui, checked: &mut bool, enabled: bool) -> Response {
    let p = palette_for(ui);
    let is_enabled = enabled && ui.is_enabled();
    let sense = if is_enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(18.0), sense);
    if is_enabled && resp.clicked() {
        *checked = !*checked;
    }
    if is_enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let check_t = ui
        .ctx()
        .animate_bool_with_time(resp.id.with("cb_checked"), *checked, ANIM_TIME);
    let hover_t = ui.ctx().animate_bool_with_time(
        resp.id.with("cb_hover"),
        is_enabled && resp.hovered(),
        ANIM_TIME,
    );
    let press_t = ui.ctx().animate_bool_with_time(
        resp.id.with("cb_press"),
        is_enabled && resp.is_pointer_button_down_on(),
        PRESS_ANIM_TIME,
    );

    let ppp = ui.ctx().pixels_per_point();
    let center = Pos2::new(
        (rect.center().x * ppp).round() / ppp,
        (rect.center().y * ppp).round() / ppp,
    );
    let box_rect = Rect::from_center_size(center, Vec2::splat(18.0));
    let rounding = CornerRadius::same(5);

    let unchecked_fill = lerp_color(p.bg_input_recessed, p.bg_surface_hover, hover_t);
    let unchecked_border = lerp_color(p.hairline, p.border_active, hover_t);

    let checked_fill_base = if !is_enabled {
        p.accent.gamma_multiply(0.45)
    } else {
        lerp_color(lerp_color(p.accent, p.accent_hover, hover_t), p.accent_active, press_t)
    };

    let fill = lerp_color(unchecked_fill, checked_fill_base, check_t);
    let border = lerp_color(unchecked_border, Color32::TRANSPARENT, check_t);

    ui.painter().rect_filled(box_rect, rounding, fill);
    if border.a() > 0 {
        ui.painter().rect_stroke(
            box_rect,
            rounding,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
    }

    if check_t > 0.02 {
        let base_check = if is_enabled {
            Color32::WHITE
        } else {
            Color32::from_rgb(195, 210, 230)
        };
        let check_color = base_check.gamma_multiply(check_t);
        let scale = 0.8 + 0.2 * check_t;
        let stroke = Stroke::new(1.8, check_color);
        let p1 = Pos2::new(center.x - 4.2 * scale, center.y + 0.3 * scale);
        let p2 = Pos2::new(center.x - 1.2 * scale, center.y + 3.4 * scale);
        let p3 = Pos2::new(center.x + 4.5 * scale, center.y - 3.0 * scale);
        ui.painter().line_segment([p1, p2], stroke);
        ui.painter().line_segment([p2, p3], stroke);
    }

    resp
}

pub fn draw_masked_avatar(ui: &mut Ui, display_index: usize) {
    let p = palette_for(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    let ppp = ui.ctx().pixels_per_point();
    let center = Pos2::new(
        (rect.center().x * ppp).round() / ppp,
        (rect.center().y * ppp).round() / ppp,
    );
    let radius = 20.0;

    ui.painter().circle_filled(center, radius, p.bg_muted_surface);
    ui.painter().text(
        center,
        Align2::CENTER_CENTER,
        format!("#{display_index}"),
        FontId::proportional(13.0),
        p.text_secondary,
    );
    ui.painter()
        .circle_stroke(center, radius - 0.5, Stroke::new(1.0, p.hairline));
}

pub fn draw_avatar(ui: &mut Ui, texture: Option<&TextureHandle>, display_name: &str) {
    let p = palette_for(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
    let ppp = ui.ctx().pixels_per_point();
    let center = Pos2::new(
        (rect.center().x * ppp).round() / ppp,
        (rect.center().y * ppp).round() / ppp,
    );
    let draw_rect = Rect::from_center_size(center, Vec2::splat(40.0));
    let radius = 20.0;

    ui.painter().circle_filled(center, radius, p.bg_avatar);

    if let Some(tex) = texture {
        ui.painter().image(
            tex.id(),
            draw_rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    } else {
        let initial = display_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".to_string());
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            initial,
            FontId::proportional(16.0),
            p.text_secondary,
        );
    }

    ui.painter()
        .circle_stroke(center, radius - 0.5, Stroke::new(1.0, p.hairline));
}

pub fn draw_game_icon(
    ui: &mut Ui,
    texture: Option<&TextureHandle>,
    fallback_initial: &str,
    size: f32,
) {
    let p = palette_for(ui);
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let ppp = ui.ctx().pixels_per_point();
    let center = Pos2::new(
        (rect.center().x * ppp).round() / ppp,
        (rect.center().y * ppp).round() / ppp,
    );
    let draw_rect = Rect::from_center_size(center, Vec2::splat(size));
    let rounding = CornerRadius::same(8);

    ui.painter()
        .rect_filled(draw_rect, rounding, p.bg_muted_surface);

    if let Some(tex) = texture {
        let shape = egui::epaint::RectShape::filled(draw_rect, rounding, Color32::WHITE)
            .with_texture(tex.id(), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)));
        ui.painter().add(Shape::Rect(shape));
    } else {
        let initial = fallback_initial
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "G".to_string());
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            initial,
            FontId::proportional((size * 0.42).max(11.0)),
            p.text_secondary,
        );
    }

    ui.painter().rect_stroke(
        draw_rect,
        rounding,
        Stroke::new(1.0, p.hairline),
        egui::StrokeKind::Inside,
    );
}

pub fn draw_presence(ui: &mut Ui, status: Option<PresenceStatus>) {
    let p = palette_for(ui);
    let (dot_color, text_color, label) = match status {
        Some(PresenceStatus::Offline) => (p.text_secondary, p.text_secondary, "Offline"),
        Some(PresenceStatus::Online) => (p.accent, p.pill_text(p.accent), "Online"),
        Some(PresenceStatus::InGame) => (p.success, p.pill_text(p.success), "In game"),
        Some(PresenceStatus::Studio) => (p.studio, p.pill_text(p.studio), "Studio"),
        Some(PresenceStatus::Unknown) | None => (p.text_muted, p.text_muted, "—"),
    };

    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.5;
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
        ui.painter().circle_filled(dot_rect.center(), 3.0, dot_color);
        ui.label(egui::RichText::new(label).color(text_color).size(11.5));
    });
}

pub fn handle_window_resize(ctx: &egui::Context) {
    let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if is_maximized {
        return;
    }

    let rect = ctx.content_rect();
    let pointer = ctx.input(|i| i.pointer.hover_pos());
    let primary_pressed = ctx.input(|i| i.pointer.button_pressed(PointerButton::Primary));

    let Some(pos) = pointer else {
        return;
    };

    const EDGE: f32 = 5.0;
    let left = pos.x <= rect.left() + EDGE;
    let right = pos.x >= rect.right() - EDGE;
    let top = pos.y <= rect.top() + EDGE;
    let bottom = pos.y >= rect.bottom() - EDGE;

    let direction = match (left, right, top, bottom) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe)),
        (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw)),
        (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe)),
        (true, _, _, _) => Some((ResizeDirection::West, CursorIcon::ResizeHorizontal)),
        (_, true, _, _) => Some((ResizeDirection::East, CursorIcon::ResizeHorizontal)),
        (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeVertical)),
        (_, _, _, true) => Some((ResizeDirection::South, CursorIcon::ResizeVertical)),
        _ => None,
    };

    if let Some((dir, icon)) = direction {
        ctx.set_cursor_icon(icon);
        if primary_pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

#[derive(Default)]
pub struct TitleBarAction {
    pub retry_clicked: bool,
    pub toggle_theme: bool,
}

pub fn title_bar(ui: &mut Ui, status: &SingletonStatus, app_theme: AppTheme) -> TitleBarAction {
    let p = palette(app_theme);
    let mut action = TitleBarAction::default();
    let full_rect = ui.max_rect();

    // Single crisp bottom hairline separator.
    ui.painter().line_segment(
        [
            Pos2::new(full_rect.left(), full_rect.bottom() - 0.5),
            Pos2::new(full_rect.right(), full_rect.bottom() - 0.5),
        ],
        Stroke::new(1.0, p.hairline),
    );

    let is_maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    let top_inset = if is_maximized { 0.0 } else { 5.0 };
    let right_reserve = if matches!(status, SingletonStatus::Active) {
        162.0
    } else {
        276.0
    };

    // Background drag & double-click maximize interaction on empty title bar space.
    let drag_rect = Rect::from_min_max(
        Pos2::new(full_rect.left() + 74.0, full_rect.top() + top_inset),
        Pos2::new(
            (full_rect.right() - right_reserve).max(full_rect.left() + 74.0),
            full_rect.bottom(),
        ),
    );
    let drag_resp = ui.interact(
        drag_rect,
        ui.scope_id().with("titlebar_drag"),
        Sense::click_and_drag(),
    );
    if drag_resp.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    if drag_resp.double_clicked() {
        ui.ctx()
            .send_viewport_cmd(ViewportCommand::Maximized(!is_maximized));
    }

    // Centered app title.
    ui.painter().text(
        full_rect.center(),
        Align2::CENTER_CENTER,
        "MultiAcc",
        FontId::proportional(13.0),
        p.text_primary,
    );

    // Left: exact vector macOS traffic lights.
    draw_traffic_lights(ui, full_rect, is_maximized, p.is_dark);

    // Right: lock status pill + sleek Dark/Light theme toggle.
    ui.scope_builder(
        egui::UiBuilder::new().max_rect(Rect::from_min_max(
            Pos2::new(full_rect.left() + 80.0, full_rect.top()),
            Pos2::new(full_rect.right() - 12.0, full_rect.bottom()),
        )),
        |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                action.retry_clicked = draw_lock_pill(ui, status, &p);
                if draw_theme_toggle_pill(ui, app_theme, &p).clicked() {
                    action.toggle_theme = true;
                }
            });
        },
    );

    action
}

fn draw_theme_toggle_pill(ui: &mut Ui, app_theme: AppTheme, p: &Palette) -> Response {
    let label = match app_theme {
        AppTheme::Dark => "Dark",
        AppTheme::Light => "Light",
    };
    let font_id = FontId::proportional(11.0);
    let text_size = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font_id.clone(), Color32::PLACEHOLDER)
        .size();
    let icon_w = 11.0;
    let gap = 4.5;
    let pad = Vec2::new(8.0, 3.0);
    let desired = Vec2::new(
        (pad.x * 2.0 + icon_w + gap + text_size.x).ceil(),
        (text_size.y + pad.y * 2.0).ceil(),
    );
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    let hover_t = ui.ctx().animate_bool_with_time(
        Id::unique("theme_toggle_hover"),
        resp.hovered(),
        ANIM_TIME,
    );
    let press_t = ui.ctx().animate_bool_with_time(
        Id::unique("theme_toggle_press"),
        resp.is_pointer_button_down_on(),
        PRESS_ANIM_TIME,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let bg = lerp_color(
        lerp_color(p.subtle_fill, p.subtle_fill_hover, hover_t),
        p.subtle_fill_active,
        press_t,
    );
    let fg = lerp_color(p.text_secondary, p.text_primary, hover_t);
    let rounding = CornerRadius::same(10);
    ui.painter().rect_filled(rect, rounding, bg);

    let icon_center = Pos2::new(rect.left() + pad.x + icon_w * 0.5, rect.center().y);
    match app_theme {
        AppTheme::Dark => {
            // Crisp vector crescent moon.
            ui.painter().circle_filled(icon_center, 4.1, fg);
            let cutout_bg = if bg.a() > 0 {
                // Blend over window background for crisp moon cutout.
                lerp_color(p.bg_window, bg, bg.a() as f32 / 255.0)
            } else {
                p.bg_window
            };
            ui.painter().circle_filled(
                icon_center + Vec2::new(1.8, -1.3),
                3.4,
                cutout_bg,
            );
        }
        AppTheme::Light => {
            // Crisp vector sun (center circle + 8 short rays).
            ui.painter().circle_filled(icon_center, 2.3, fg);
            let ray_stroke = Stroke::new(1.1, fg);
            for i in 0..8 {
                let angle = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = Vec2::new(angle.cos(), angle.sin());
                ui.painter().line_segment(
                    [icon_center + dir * 3.4, icon_center + dir * 4.8],
                    ray_stroke,
                );
            }
        }
    }

    let text_center = Pos2::new(
        rect.left() + pad.x + icon_w + gap + text_size.x * 0.5,
        rect.center().y,
    );
    ui.painter()
        .text(text_center, Align2::CENTER_CENTER, label, font_id, fg);

    resp.on_hover_text(match app_theme {
        AppTheme::Dark => "Switch to Apple Light Mode",
        AppTheme::Light => "Switch to Apple Dark Mode",
    })
}

fn draw_traffic_lights(ui: &mut Ui, bar_rect: Rect, is_maximized: bool, is_dark: bool) {
    let group_rect = Rect::from_min_max(
        Pos2::new(bar_rect.left() + 12.0, bar_rect.top() + 6.0),
        Pos2::new(bar_rect.left() + 68.0, bar_rect.bottom() - 6.0),
    );
    let group_hovered = ui
        .ctx()
        .input(|i| i.pointer.hover_pos().is_some_and(|p| group_rect.contains(p)));
    let glyph_alpha = ui.ctx().animate_bool_with_time(
        Id::unique("traffic_lights_glyph_alpha"),
        group_hovered,
        ANIM_TIME,
    );

    let ppp = ui.ctx().pixels_per_point();

    let buttons = [
        (
            TRAFFIC_RED,
            Color32::from_rgb(191, 73, 66),
            (77u8, 0u8, 0u8),
        ),
        (
            TRAFFIC_YELLOW,
            Color32::from_rgb(191, 145, 34),
            (122u8, 68u8, 0u8),
        ),
        (
            TRAFFIC_GREEN,
            Color32::from_rgb(29, 151, 47),
            (0u8, 77u8, 16u8),
        ),
    ];

    let layout_rect = Rect::from_min_max(
        Pos2::new(bar_rect.left() + 14.0, bar_rect.top()),
        Pos2::new(bar_rect.left() + 74.0, bar_rect.bottom()),
    );

    ui.scope_builder(egui::UiBuilder::new().max_rect(layout_rect), |ui| {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;

            for (idx, (fill, pressed_fill, (gr, gg, gb))) in buttons.iter().enumerate() {
                let (rect, resp) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::click());
                if resp.hovered() {
                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                }

                let press_t = ui.ctx().animate_bool_with_time(
                    Id::unique(("traffic_press", idx)),
                    resp.is_pointer_button_down_on(),
                    PRESS_ANIM_TIME,
                );

                let center = Pos2::new(
                    (rect.center().x * ppp).round() / ppp,
                    (rect.center().y * ppp).round() / ppp,
                );

                let circle_fill = lerp_color(*fill, *pressed_fill, press_t);
                let rim_color = if is_dark {
                    Color32::from_rgba_unmultiplied(0, 0, 0, 56)
                } else {
                    Color32::from_rgba_unmultiplied(0, 0, 0, 38)
                };

                const SEGMENTS: usize = 32;
                let radius = 6.0_f32;
                let points: Vec<Pos2> = (0..SEGMENTS)
                    .map(|i| {
                        let angle = (i as f32) * std::f32::consts::TAU / (SEGMENTS as f32);
                        Pos2::new(
                            center.x + radius * angle.cos(),
                            center.y + radius * angle.sin(),
                        )
                    })
                    .collect();

                ui.painter().add(Shape::convex_polygon(
                    points,
                    circle_fill,
                    Stroke::new(0.5, rim_color),
                ));

                if glyph_alpha > 0.01 {
                    let a = (205.0 * glyph_alpha).round().clamp(0.0, 255.0) as u8;
                    let glyph_color = Color32::from_rgba_unmultiplied(*gr, *gg, *gb, a);
                    match idx {
                        // Close: exact centered vector ×
                        0 => {
                            let stroke = Stroke::new(1.3, glyph_color);
                            let d = 2.45;
                            ui.painter().line_segment(
                                [center + Vec2::new(-d, -d), center + Vec2::new(d, d)],
                                stroke,
                            );
                            ui.painter().line_segment(
                                [center + Vec2::new(-d, d), center + Vec2::new(d, -d)],
                                stroke,
                            );
                        }
                        // Minimize: exact centered vector −
                        1 => {
                            let stroke = Stroke::new(1.35, glyph_color);
                            ui.painter().line_segment(
                                [center + Vec2::new(-2.85, 0.0), center + Vec2::new(2.85, 0.0)],
                                stroke,
                            );
                        }
                        // Maximize / Restore: exact centered macOS opposing diagonal triangles
                        _ => {
                            if is_maximized {
                                // Restore: two triangles pointing inward toward center
                                let ne = vec![
                                    center + Vec2::new(0.45, -0.45),
                                    center + Vec2::new(2.95, -0.45),
                                    center + Vec2::new(0.45, -2.95),
                                ];
                                let sw = vec![
                                    center + Vec2::new(-0.45, 0.45),
                                    center + Vec2::new(-2.95, 0.45),
                                    center + Vec2::new(-0.45, 2.95),
                                ];
                                ui.painter().add(Shape::convex_polygon(ne, glyph_color, Stroke::NONE));
                                ui.painter().add(Shape::convex_polygon(sw, glyph_color, Stroke::NONE));
                            } else {
                                // Expand: two triangles pointing outward to NE & SW corners
                                let ne = vec![
                                    center + Vec2::new(2.55, -2.55),
                                    center + Vec2::new(-0.25, -2.55),
                                    center + Vec2::new(2.55, 0.25),
                                ];
                                let sw = vec![
                                    center + Vec2::new(-2.55, 2.55),
                                    center + Vec2::new(0.25, 2.55),
                                    center + Vec2::new(-2.55, -0.25),
                                ];
                                ui.painter().add(Shape::convex_polygon(ne, glyph_color, Stroke::NONE));
                                ui.painter().add(Shape::convex_polygon(sw, glyph_color, Stroke::NONE));
                            }
                        }
                    }
                }

                if resp.clicked() {
                    match idx {
                        0 => ui.ctx().send_viewport_cmd(ViewportCommand::Close),
                        1 => ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true)),
                        _ => ui
                            .ctx()
                            .send_viewport_cmd(ViewportCommand::Maximized(!is_maximized)),
                    }
                }
            }
        });
    });
}

fn draw_lock_pill(ui: &mut Ui, status: &SingletonStatus, p: &Palette) -> bool {
    let mut retry_clicked = false;
    let (accent_color, label, tooltip, show_retry) = match status {
        SingletonStatus::Active => (
            p.success,
            "Active",
            Some("Multi-instance lock is active (ROBLOX_singletonMutex + ROBLOX_singletonEvent)."),
            false,
        ),
        SingletonStatus::AlreadyRunning => (
            p.warning,
            "Already Running",
            Some("Close all Roblox instances and click Retry."),
            true,
        ),
        SingletonStatus::Error(err) => (
            p.destructive,
            "Lock Error",
            Some(err.as_str()),
            true,
        ),
    };

    let pill_bg = p.pill_fill(accent_color, 36, 28);
    let text_color = p.pill_text(accent_color);

    if show_retry {
        let clicked = animated_button(
            ui,
            "Retry",
            11.0,
            Vec2::new(8.0, 2.5),
            CornerRadius::same(10),
            true,
            ButtonColors {
                bg: pill_bg,
                bg_hover: p.pill_fill(accent_color, 58, 46),
                bg_active: p.pill_fill(accent_color, 78, 64),
                border: Color32::TRANSPARENT,
                border_hover: Color32::TRANSPARENT,
                fg: text_color,
                fg_hover: text_color,
            },
        )
        .clicked();
        if clicked {
            retry_clicked = true;
        }
    }

    let pill = Frame::NONE
        .fill(pill_bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(6.0), Sense::hover());
                ui.painter().circle_filled(dot_rect.center(), 3.0, accent_color);
                ui.label(egui::RichText::new(label).color(text_color).size(11.0));
            });
        })
        .response;

    if let Some(tip) = tooltip {
        pill.on_hover_text(tip);
    }

    retry_clicked
}
