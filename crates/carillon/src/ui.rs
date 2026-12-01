//! Peças reutilizáveis da interface: ícones, avatares, datas, tamanhos.

use std::sync::LazyLock;

use carillon_core::EndpointId;
use iced::{
    Color, Element, Font, Length, alignment,
    font::Weight,
    widget::{Svg, container, image, stack, svg, text},
};

use crate::style;

pub const INTER: Font = Font::with_name("Inter");
pub const MEDIUM: Font = Font { weight: Weight::Medium, ..INTER };
pub const SEMIBOLD: Font = Font { weight: Weight::Semibold, ..INTER };
pub const BOLD: Font = Font { weight: Weight::Bold, ..INTER };

macro_rules! icons {
    ($($name:ident => $file:literal),* $(,)?) => {
        #[allow(dead_code)]
        pub struct Icons { $(pub $name: svg::Handle,)* pub logo: svg::Handle }
        pub static ICONS: LazyLock<Icons> = LazyLock::new(|| Icons {
            $($name: svg::Handle::from_memory(include_bytes!(concat!("../assets/icons/", $file, ".svg")).as_slice()),)*
            logo: svg::Handle::from_memory(include_bytes!("../assets/logo.svg").as_slice()),
        });
    };
}

icons! {
    send => "send", paperclip => "paperclip", settings => "settings", users => "users",
    user_plus => "user-plus", x => "x", check => "check", check_check => "check-check",
    reply => "reply", text_select => "text-select",
    radio_tower => "radio-tower",
    copy => "copy", download => "download", file => "file", hash => "hash", bell => "bell",
    message => "message-circle", plus => "plus", trash => "trash-2", image => "image",
    search => "search", volume => "volume-2", pencil => "pencil",
    chevron_down => "chevron-down", shield => "shield", crown => "crown", user_minus => "user-minus",
    ban => "ban", link => "link", log_in => "log-in", log_out => "log-out", arrow_up => "arrow-up",
    arrow_down => "arrow-down", scroll => "scroll-text", palette => "palette",
    mic => "mic", mic_off => "mic-off", headphones => "headphones", headphone_off => "headphone-off",
    phone => "phone", phone_off => "phone-off", phone_in => "phone-incoming", signal => "signal",
    volume_x => "volume-x", screen_share => "screen-share", screen_off => "screen-share-off",
    maximize => "maximize-2", minimize => "minimize-2", monitor => "monitor", eye => "eye",
    video => "video", video_off => "video-off", volume_low => "volume-1",
    clapperboard => "clapperboard", play => "play", pause => "pause", rotate_ccw => "rotate-ccw", rotate_cw => "rotate-cw",
    smartphone => "smartphone", qr_code => "qr-code", refresh => "refresh-cw",
    music => "music", skip_forward => "skip-forward", list_music => "list-music", sparkles => "sparkles",
    smile => "smile", star => "star",
}

pub fn icon<'a>(h: &svg::Handle, size: f32, color: Color) -> Svg<'a> {
    svg(h.clone()).width(size).height(size).style(style::icon_color(color))
}

pub fn logo<'a>(size: f32) -> Svg<'a> {
    svg(ICONS.logo.clone()).width(size).height(size)
}

/// Avatar redondo: foto ou inicial sobre cor derivada do ID.
pub fn avatar<'a, M: 'a>(
    handle: Option<&image::Handle>,
    nick: &str,
    id: &EndpointId,
    size: f32,
) -> Element<'a, M> {
    match handle {
        Some(h) => image(h.clone())
            .width(size)
            .height(size)
            .border_radius(size / 2.0)
            .into(),
        None => {
            let initial: String = nick.chars().next().unwrap_or('?').to_uppercase().collect();
            let c = style::id_color(id.as_bytes());
            container(text(initial).size(size * 0.42).font(BOLD).color(style::ACCENT_INK))
                .center(size)
                .style(move |_| container::Style {
                    background: Some(c.into()),
                    border: iced::border::rounded(size / 2.0),
                    ..Default::default()
                })
                .into()
        }
    }
}

/// Avatar com bolinha de presença no canto.
pub fn avatar_presence<'a, M: 'a>(
    handle: Option<&image::Handle>,
    nick: &str,
    id: &EndpointId,
    size: f32,
    online: bool,
    ring: Color,
) -> Element<'a, M> {
    let d = (size * 0.36).max(10.0);
    let dot = container(text(""))
        .width(d)
        .height(d)
        .style(style::dot(if online { style::GOOD } else { style::FAINT }, ring));
    stack![
        avatar(handle, nick, id, size),
        container(dot)
            .width(size + 3.0)
            .height(size + 3.0)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Bottom),
    ]
    .width(Length::Fixed(size + 3.0))
    .height(Length::Fixed(size + 3.0))
    .into()
}

pub fn human_size(n: u64) -> String {
    let n = n as f64;
    if n < 1024.0 {
        format!("{n} B")
    } else if n < 1024.0 * 1024.0 {
        format!("{:.1} KB", n / 1024.0)
    } else if n < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", n / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", n / 1024.0 / 1024.0 / 1024.0)
    }
}

pub fn fmt_time(ts_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let today = Local::now().date_naive();
    let d = t.date_naive();
    if d == today {
        format!("hoje às {}", t.format("%H:%M"))
    } else if Some(d) == today.pred_opt() {
        format!("ontem às {}", t.format("%H:%M"))
    } else {
        t.format("%d/%m/%Y %H:%M").to_string()
    }
}

pub fn fmt_clock(ts_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map(|t| t.format("%H:%M").to_string())
        .unwrap_or_default()
}

pub fn fmt_last_seen(ts_ms: i64) -> String {
    if ts_ms == 0 {
        return "offline".into();
    }
    let mins = (chrono::Utc::now().timestamp_millis() - ts_ms) / 60_000;
    match mins {
        i64::MIN..=0 => "visto agora há pouco".into(),
        1..=59 => format!("visto há {mins} min"),
        60..=1439 => format!("visto há {} h", mins / 60),
        _ => format!("visto {}", fmt_time(ts_ms)),
    }
}
