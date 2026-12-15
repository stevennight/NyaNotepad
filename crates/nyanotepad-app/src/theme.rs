use iced::widget::{button, container, rule, scrollable, slider, text_editor, text_input, vertical_slider};
use iced::{Background, Border, Color, Shadow, Theme, Vector};
use nyanotepad_core::session::ThemePreference;

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub rail_bg: Color,
    pub tab_bar_bg: Color,
    pub tab_active_bg: Color,
    pub tab_hover_bg: Color,
    pub sidebar_bg: Color,
    pub editor_bg: Color,
    pub gutter_bg: Color,
    pub panel_bg: Color,
    pub input_bg: Color,
    pub status_bar_bg: Color,
    pub border: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub text_primary: Color,
    pub text_muted: Color,
    pub warning_bg: Color,
    pub warning_border: Color,
    pub diff_add_bg: Color,
    pub diff_add_fg: Color,
    pub diff_del_bg: Color,
    pub diff_del_fg: Color,
    pub active_line_bg: Color,
    pub selection_bg: Color,
    pub match_bg: Color,
    pub match_active_bg: Color,
    pub caret: Color,
}

impl Palette {
    pub fn for_pref(pref: ThemePreference) -> Self {
        match pref {
            ThemePreference::Dark => Self {
                rail_bg: Color::from_rgb8(0x13, 0x14, 0x1c),
                tab_bar_bg: Color::from_rgb8(0x16, 0x17, 0x20),
                tab_active_bg: Color::from_rgb8(0x1e, 0x20, 0x2c),
                tab_hover_bg: Color::from_rgb8(0x22, 0x24, 0x33),
                sidebar_bg: Color::from_rgb8(0x18, 0x19, 0x23),
                editor_bg: Color::from_rgb8(0x1e, 0x20, 0x2c),
                gutter_bg: Color::from_rgb8(0x1b, 0x1d, 0x28),
                panel_bg: Color::from_rgb8(0x1a, 0x1b, 0x26),
                input_bg: Color::from_rgb8(0x14, 0x15, 0x1e),
                status_bar_bg: Color::from_rgb8(0x13, 0x14, 0x1c),
                border: Color::from_rgb8(0x28, 0x2a, 0x3a),
                accent: Color::from_rgb8(0x7a, 0xa2, 0xf7),
                accent_soft: Color::from_rgba8(0x7a, 0xa2, 0xf7, 0.16),
                text_primary: Color::from_rgb8(0xd8, 0xde, 0xf8),
                text_muted: Color::from_rgb8(0x72, 0x78, 0x96),
                warning_bg: Color::from_rgb8(0x33, 0x29, 0x1a),
                warning_border: Color::from_rgb8(0xe0, 0xaf, 0x68),
                diff_add_bg: Color::from_rgba8(0x2e, 0x7d, 0x32, 0.22),
                diff_add_fg: Color::from_rgb8(0x9e, 0xce, 0x6a),
                diff_del_bg: Color::from_rgba8(0xc6, 0x28, 0x28, 0.22),
                diff_del_fg: Color::from_rgb8(0xf7, 0x76, 0x8e),
                active_line_bg: Color::from_rgba8(0x2e, 0x33, 0x48, 0.55),
                selection_bg: Color::from_rgba8(0x7a, 0xa2, 0xf7, 0.28),
                match_bg: Color::from_rgba8(0xe0, 0xaf, 0x68, 0.28),
                match_active_bg: Color::from_rgba8(0xff, 0x9e, 0x64, 0.52),
                caret: Color::from_rgb8(0x7a, 0xa2, 0xf7),
            },
            ThemePreference::Light => Self {
                rail_bg: Color::from_rgb8(0xe8, 0xea, 0xf0),
                tab_bar_bg: Color::from_rgb8(0xee, 0xf0, 0xf5),
                tab_active_bg: Color::from_rgb8(0xff, 0xff, 0xff),
                tab_hover_bg: Color::from_rgb8(0xe2, 0xe5, 0xee),
                sidebar_bg: Color::from_rgb8(0xf4, 0xf5, 0xf8),
                editor_bg: Color::from_rgb8(0xff, 0xff, 0xff),
                gutter_bg: Color::from_rgb8(0xf9, 0xfa, 0xfc),
                panel_bg: Color::from_rgb8(0xf7, 0xf8, 0xfb),
                input_bg: Color::from_rgb8(0xff, 0xff, 0xff),
                status_bar_bg: Color::from_rgb8(0xe8, 0xea, 0xf0),
                border: Color::from_rgb8(0xd8, 0xdc, 0xe6),
                accent: Color::from_rgb8(0x25, 0x63, 0xeb),
                accent_soft: Color::from_rgba8(0x25, 0x63, 0xeb, 0.12),
                text_primary: Color::from_rgb8(0x1f, 0x23, 0x28),
                text_muted: Color::from_rgb8(0x6c, 0x73, 0x80),
                warning_bg: Color::from_rgb8(0xff, 0xf8, 0xe6),
                warning_border: Color::from_rgb8(0xd9, 0x77, 0x06),
                diff_add_bg: Color::from_rgba8(0x16, 0xa3, 0x4a, 0.14),
                diff_add_fg: Color::from_rgb8(0x15, 0x80, 0x3d),
                diff_del_bg: Color::from_rgba8(0xdc, 0x26, 0x26, 0.14),
                diff_del_fg: Color::from_rgb8(0xb9, 0x1c, 0x1c),
                active_line_bg: Color::from_rgba8(0x25, 0x63, 0xeb, 0.06),
                selection_bg: Color::from_rgba8(0x25, 0x63, 0xeb, 0.19),
                match_bg: Color::from_rgba8(0xf5, 0x9e, 0x0b, 0.28),
                match_active_bg: Color::from_rgba8(0xea, 0x58, 0x0c, 0.42),
                caret: Color::from_rgb8(0x25, 0x63, 0xeb),
            },
        }
    }
}

pub fn flat_surface(bg: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(bg)),
        ..Default::default()
    }
}

pub fn surface(bg: Color, border_color: Color, border_width: f32) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border_color,
            width: border_width,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn card(bg: Color, border_color: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 8.0.into(),
        },
        shadow: Shadow {
            color: Color::from_rgba8(0, 0, 0, 0.35),
            offset: Vector::new(0.0, 8.0),
            blur_radius: 24.0,
        },
        ..Default::default()
    }
}

pub fn hairline_rule(p: Palette) -> impl Fn(&Theme) -> rule::Style {
    move |_theme| rule::Style {
        color: p.border,
        radius: 0.0.into(),
        fill_mode: rule::FillMode::Full,
        snap: true,
    }
}

pub fn rail_button(p: Palette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let bg = if active {
            Some(Background::Color(p.accent_soft))
        } else if matches!(status, button::Status::Hovered) {
            Some(Background::Color(p.tab_hover_bg))
        } else {
            None
        };
        button::Style {
            background: bg,
            text_color: if active { p.accent } else { p.text_muted },
            border: Border {
                color: if active { p.accent } else { Color::TRANSPARENT },
                width: if active { 1.0 } else { 0.0 },
                radius: 6.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn tab_container(p: Palette, active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(if active {
            p.tab_active_bg
        } else {
            Color::TRANSPARENT
        })),
        border: Border {
            color: if active { p.border } else { Color::TRANSPARENT },
            width: if active { 1.0 } else { 0.0 },
            radius: 6.0.into(),
        },
        ..Default::default()
    }
}

pub fn tab_label_button(p: Palette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let text_color = if active || matches!(status, button::Status::Hovered) {
            p.text_primary
        } else {
            p.text_muted
        };
        button::Style {
            background: None,
            text_color,
            border: Border::default(),
            ..Default::default()
        }
    }
}

pub fn ghost_button(p: Palette) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(Background::Color(p.tab_hover_bg)),
            _ => None,
        };
        button::Style {
            background: bg,
            text_color: p.text_primary,
            border: Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn pill_toggle(p: Palette, active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_theme, status| {
        let bg = if active {
            p.accent_soft
        } else if matches!(status, button::Status::Hovered) {
            p.tab_hover_bg
        } else {
            Color::TRANSPARENT
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: if active { p.accent } else { p.text_muted },
            border: Border {
                color: if active { p.accent } else { p.border },
                width: 1.0,
                radius: 5.0.into(),
            },
            ..Default::default()
        }
    }
}

pub fn custom_input(p: Palette) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
    move |_theme, status| {
        let border_color = match status {
            text_input::Status::Focused { .. } => p.accent,
            text_input::Status::Hovered => p.text_muted,
            _ => p.border,
        };
        text_input::Style {
            background: Background::Color(p.input_bg),
            border: Border {
                color: border_color,
                width: 1.0,
                radius: 6.0.into(),
            },
            icon: p.text_muted,
            placeholder: p.text_muted,
            value: p.text_primary,
            selection: p.accent_soft,
        }
    }
}

pub fn custom_scrollable(p: Palette) -> impl Fn(&Theme, scrollable::Status) -> scrollable::Style {
    move |_theme, status| {
        let is_hovered = matches!(status, scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. });
        let scroller_color = if is_hovered {
            p.text_muted
        } else {
            Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.35)
        };
        let rail = scrollable::Rail {
            background: None,
            border: Border::default(),
            scroller: scrollable::Scroller {
                background: Background::Color(scroller_color),
                border: Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: 4.0.into(),
                },
            },
        };
        scrollable::Style {
            container: container::Style::default(),
            vertical_rail: rail,
            horizontal_rail: rail,
            gap: None,
            auto_scroll: scrollable::AutoScroll {
                background: Background::Color(p.panel_bg),
                border: Border::default(),
                shadow: Shadow::default(),
                icon: p.text_muted,
            },
        }
    }
}

pub fn custom_vertical_scrollbar(
    p: Palette,
) -> impl Fn(&Theme, vertical_slider::Status) -> vertical_slider::Style {
    move |_theme, status| {
        let thumb = match status {
            vertical_slider::Status::Hovered | vertical_slider::Status::Dragged => p.accent,
            _ => Color::from_rgba(p.text_muted.r, p.text_muted.g, p.text_muted.b, 0.55),
        };
        vertical_slider::Style {
            rail: slider::Rail {
                backgrounds: (
                    Background::Color(Color::TRANSPARENT),
                    Background::Color(Color::TRANSPARENT),
                ),
                width: 8.0,
                border: Border::default(),
            },
            handle: slider::Handle {
                shape: slider::HandleShape::Rectangle {
                    width: 8,
                    border_radius: 4.0.into(),
                },
                background: Background::Color(thumb),
                border_width: 0.0,
                border_color: Color::TRANSPARENT,
            },
        }
    }
}

pub fn seamless_editor(p: Palette) -> impl Fn(&Theme, text_editor::Status) -> text_editor::Style {
    move |_theme, _status| text_editor::Style {
        background: Background::Color(p.editor_bg),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 0.0.into(),
        },
        placeholder: p.text_muted,
        value: p.text_primary,
        selection: p.accent_soft,
    }
}

pub fn modal_backdrop() -> impl Fn(&Theme) -> container::Style {
    move |_theme| container::Style {
        background: Some(Background::Color(Color::from_rgba8(0, 0, 0, 0.52))),
        ..Default::default()
    }
}
