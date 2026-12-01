//! Paleta e estilos (mesma família visual do Belfry: ameixa escuro + bronze).

use iced::{
    Background, Border, Color, Shadow, Theme, Vector, border,
    theme::Palette,
    widget::{button, container, scrollable, svg, text_input},
};

const fn rgb(hex: u32) -> Color {
    Color::from_rgb(
        ((hex >> 16) & 0xff) as f32 / 255.0,
        ((hex >> 8) & 0xff) as f32 / 255.0,
        (hex & 0xff) as f32 / 255.0,
    )
}

const fn rgba(hex: u32, a: f32) -> Color {
    let c = rgb(hex);
    Color { a, ..c }
}

pub const RAIL: Color = rgb(0x0b090e);
pub const SIDEBAR: Color = rgb(0x121016);
pub const MAIN: Color = rgb(0x18151c);
pub const CARD: Color = rgb(0x201b26);
pub const CARD2: Color = rgb(0x2a2431);
pub const LINE: Color = rgba(0xffffff, 0.07);
pub const LINE2: Color = rgba(0xffffff, 0.12);
pub const TEXT: Color = rgb(0xeee8f2);
pub const MUTED: Color = rgb(0x9b91a6);
pub const FAINT: Color = rgb(0x6c6476);
pub const ACCENT: Color = rgb(0xf0a84a);
pub const ACCENT2: Color = rgb(0xffcf85);
pub const ACCENT_INK: Color = rgb(0x261505);
pub const GOOD: Color = rgb(0x5fd39a);
pub const WARN: Color = rgb(0xe8c15a);
pub const BAD: Color = rgb(0xff6f6f);

pub fn theme() -> Theme {
    Theme::custom(
        "Carillon".to_string(),
        Palette {
            background: MAIN,
            text: TEXT,
            primary: ACCENT,
            success: GOOD,
            warning: WARN,
            danger: BAD,
        },
    )
}

/// Cor estável derivada de um ID (avatar sem foto).
pub fn id_color(bytes: &[u8]) -> Color {
    const SET: [u32; 8] = [0xf0a84a, 0x7c8cff, 0x5fd39a, 0xff7aa8, 0x4cc3e0, 0xc58cff, 0xe8c15a, 0xff8a5c];
    let i = bytes.iter().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(*b as usize));
    rgb(SET[i % SET.len()])
}

pub fn bg(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { background: Some(c.into()), text_color: Some(TEXT), ..Default::default() }
}

pub fn panel(c: Color, radius: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(c.into()),
        border: Border { radius: radius.into(), width: 1.0, color: LINE },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CARD.into()),
        border: Border { radius: 14.0.into(), width: 1.0, color: LINE },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn modal_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(rgb(0x1c1822).into()),
        border: Border { radius: 18.0.into(), width: 1.0, color: LINE2 },
        shadow: Shadow { color: rgba(0x000000, 0.55), offset: Vector::new(0.0, 18.0), blur_radius: 48.0 },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn backdrop(_: &Theme) -> container::Style {
    container::Style { background: Some(rgba(0x050407, 0.72).into()), ..Default::default() }
}

pub fn toast(_: &Theme) -> container::Style {
    container::Style {
        background: Some(CARD2.into()),
        border: Border { radius: 12.0.into(), width: 1.0, color: rgba(0xf0a84a, 0.35) },
        shadow: Shadow { color: rgba(0x000000, 0.5), offset: Vector::new(0.0, 8.0), blur_radius: 24.0 },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn update_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(rgba(0xe0a050, 0.10).into()),
        border: Border { radius: 10.0.into(), width: 1.0, color: rgba(0xe0a050, 0.35) },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn toast_danger(_: &Theme) -> container::Style {
    container::Style {
        background: Some(rgb(0x2c1a1f).into()),
        border: Border { radius: 12.0.into(), width: 1.0, color: rgba(0xff6f6f, 0.55) },
        shadow: Shadow { color: rgba(0x000000, 0.5), offset: Vector::new(0.0, 8.0), blur_radius: 24.0 },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn badge(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(c.into()),
        border: border::rounded(999),
        text_color: Some(if c == ACCENT || c == GOOD { ACCENT_INK } else { TEXT }),
        ..Default::default()
    }
}

pub fn chip(c: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(Color { a: 0.13, ..c }.into()),
        border: Border { radius: 999.0.into(), width: 1.0, color: Color { a: 0.28, ..c } },
        text_color: Some(c),
        ..Default::default()
    }
}

pub fn dot(c: Color, ring: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(c.into()),
        border: Border { radius: 999.0.into(), width: 3.0, color: ring },
        ..Default::default()
    }
}

pub fn msg_hover(hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: hovered.then(|| rgba(0xffffff, 0.025).into()),
        ..Default::default()
    }
}

// ---------- botões ----------

pub fn btn_primary(_: &Theme, s: button::Status) -> button::Style {
    let bg = match s {
        button::Status::Hovered => ACCENT2,
        button::Status::Pressed => rgb(0xd8913a),
        button::Status::Disabled => rgba(0xf0a84a, 0.35),
        _ => ACCENT,
    };
    button::Style {
        background: Some(bg.into()),
        text_color: ACCENT_INK,
        border: border::rounded(10),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn btn_good(_: &Theme, s: button::Status) -> button::Style {
    let c = match s {
        button::Status::Hovered => rgb(0x7be3ad),
        button::Status::Pressed => rgb(0x4cc086),
        _ => GOOD,
    };
    button::Style {
        background: Some(c.into()),
        text_color: ACCENT_INK,
        border: Border { radius: 8.0.into(), ..Default::default() },
        ..Default::default()
    }
}

pub fn btn_secondary(_: &Theme, s: button::Status) -> button::Style {
    let bg = match s {
        button::Status::Hovered => rgba(0xffffff, 0.10),
        button::Status::Pressed => rgba(0xffffff, 0.14),
        _ => rgba(0xffffff, 0.06),
    };
    button::Style {
        background: Some(bg.into()),
        text_color: if s == button::Status::Disabled { FAINT } else { TEXT },
        border: Border { radius: 10.0.into(), width: 1.0, color: LINE },
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn btn_danger(_: &Theme, s: button::Status) -> button::Style {
    let a = match s {
        button::Status::Hovered => 0.28,
        button::Status::Pressed => 0.36,
        _ => 0.16,
    };
    button::Style {
        background: Some(rgba(0xff6f6f, a).into()),
        text_color: rgb(0xffb3b3),
        border: border::rounded(10),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Botão "fantasma" (ícones, itens de lista).
pub fn btn_ghost(_: &Theme, s: button::Status) -> button::Style {
    let bg = match s {
        button::Status::Hovered => Some(rgba(0xffffff, 0.06).into()),
        button::Status::Pressed => Some(rgba(0xffffff, 0.10).into()),
        _ => None,
    };
    button::Style {
        background: bg,
        text_color: if s == button::Status::Hovered { TEXT } else { MUTED },
        border: border::rounded(8),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Item de lista (DM, aba) com estado ativo.
pub fn btn_item(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, s| {
        let bg = if active {
            Some(rgba(0xffffff, 0.085).into())
        } else {
            match s {
                button::Status::Hovered => Some(rgba(0xffffff, 0.045).into()),
                button::Status::Pressed => Some(rgba(0xffffff, 0.07).into()),
                _ => None,
            }
        };
        button::Style {
            background: bg,
            text_color: if active || s == button::Status::Hovered { TEXT } else { MUTED },
            border: border::rounded(8),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Ícone da barra de servidores (vira "squircle" quando ativo/hover, como no Discord).
pub fn btn_rail(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, s| {
        let hot = active || matches!(s, button::Status::Hovered | button::Status::Pressed);
        button::Style {
            background: Some(if hot { ACCENT } else { CARD2 }.into()),
            text_color: if hot { ACCENT_INK } else { ACCENT },
            border: border::rounded(if hot { 15 } else { 24 }),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

pub fn btn_tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, s| button::Style {
        background: if active {
            Some(rgba(0xffffff, 0.09).into())
        } else if s == button::Status::Hovered {
            Some(rgba(0xffffff, 0.05).into())
        } else {
            None
        },
        text_color: if active || s == button::Status::Hovered { TEXT } else { MUTED },
        border: border::rounded(8),
        shadow: Shadow::default(),
        snap: true,
    }
}

// ---------- entradas ----------

pub fn input(_: &Theme, s: text_input::Status) -> text_input::Style {
    let focused = matches!(s, text_input::Status::Focused { .. });
    text_input::Style {
        background: Background::Color(rgb(0x100e13)),
        border: Border {
            radius: 10.0.into(),
            width: 1.0,
            color: if focused { rgba(0xf0a84a, 0.55) } else { LINE2 },
        },
        icon: MUTED,
        placeholder: FAINT,
        value: TEXT,
        selection: rgba(0xf0a84a, 0.35),
    }
}

/// Entrada sem moldura (dentro do compositor, que já tem a sua).
pub fn editor_bare(_: &Theme, _: iced::widget::text_editor::Status) -> iced::widget::text_editor::Style {
    iced::widget::text_editor::Style {
        background: Background::Color(Color::TRANSPARENT),
        border: Border::default(),
        placeholder: FAINT,
        value: TEXT,
        selection: rgba(0xf0a84a, 0.35),
    }
}

/// Texto de mensagem em modo de seleção: parece texto, com moldura discreta.
pub fn editor_select(_: &Theme, _: iced::widget::text_editor::Status) -> iced::widget::text_editor::Style {
    iced::widget::text_editor::Style {
        background: Background::Color(rgba(0xf0a84a, 0.05)),
        border: Border { radius: 6.0.into(), width: 1.0, color: rgba(0xf0a84a, 0.35) },
        placeholder: FAINT,
        value: TEXT,
        selection: rgba(0xf0a84a, 0.40),
    }
}

pub fn composer(_: &Theme) -> container::Style {
    container::Style {
        background: Some(rgb(0x221d28).into()),
        border: Border { radius: 14.0.into(), width: 1.0, color: LINE },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn scroll(_: &Theme, s: scrollable::Status) -> scrollable::Style {
    let hovered = matches!(s, scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. });
    let rail = scrollable::Rail {
        background: None,
        border: border::rounded(4),
        scroller: scrollable::Scroller {
            background: if hovered { rgba(0xffffff, 0.18) } else { rgba(0xffffff, 0.08) }.into(),
            border: border::rounded(4),
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: CARD2.into(),
            border: border::rounded(999),
            shadow: Shadow::default(),
            icon: MUTED,
        },
    }
}

pub fn icon_color(c: Color) -> impl Fn(&Theme, svg::Status) -> svg::Style {
    move |_, _| svg::Style { color: Some(c) }
}

pub const USER_PANEL: Color = rgb(0x0f0d12);
pub const CODE_BG: Color = rgb(0x100e13);
pub const FILE_ICON_BG: Color = rgba(0xf0a84a, 0.10);

pub fn header_bar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(MAIN.into()),
        shadow: Shadow { color: rgba(0x000000, 0.28), offset: Vector::new(0.0, 1.0), blur_radius: 0.0 },
        text_color: Some(TEXT),
        ..Default::default()
    }
}

pub fn round_btn(_: &Theme, s: button::Status) -> button::Style {
    let hot = matches!(s, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: Some(if hot { CARD2 } else { CARD }.into()),
        border: border::rounded(18),
        text_color: TEXT,
        shadow: Shadow::default(),
        snap: true,
    }
}
